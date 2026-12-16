use proc_macro2::TokenStream;
use quote::quote;
use syn::{Error, FnArg, Pat};

use super::{
    types::{ArgInfo, MethodAttrs},
    utils::{
        ParamAttrs, convert_to_single_lifetime, parse_return_type,
        predicate_without_removed_lifetimes, removed_lifetimes, resolve_serialized_name,
        snake_case_to_pascal_case, type_contains_lifetime, without_removed_lifetimes,
    },
};
#[cfg(feature = "std")]
use crate::utils::convert_fds;

pub(super) fn generate_chain_extension_method(
    method: &mut syn::TraitItemFn,
    method_path: &str,
    _trait_generics: &syn::Generics,
    method_attrs: &MethodAttrs,
    crate_path: &TokenStream,
    param_attrs_map: &std::collections::HashMap<String, ParamAttrs>,
    rename_all: Option<crate::naming::RenameAll>,
) -> Result<(TokenStream, TokenStream), Error> {
    // `method_ident` stays raw so the generated fn still matches the trait it implements.
    let method_ident = method.sig.ident.clone();

    // Check for explicit lifetimes early
    let has_explicit_lifetimes = method.sig.generics.lifetimes().next().is_some();

    // Skip chain extension methods for streaming, return_fds and upgrade methods.
    if method_attrs.is_streaming || method_attrs.return_fds || method_attrs.is_upgrade {
        return Ok((quote! {}, quote! {}));
    }

    // For non-oneway methods, skip if return types have borrowed types.
    // Chain API requires DeserializeOwned for reply and error types.
    // Oneway methods don't have return types so this check doesn't apply to them.
    if !method_attrs.is_oneway {
        let (reply_type, error_type) = parse_return_type(&method.sig.output, false, false)?;
        if type_contains_lifetime(&reply_type)
            || error_type.as_ref().is_some_and(type_contains_lifetime)
        {
            return Ok((quote! {}, quote! {}));
        }
    }

    // Extract data we need before mutable borrow
    let method_generic_params = method.sig.generics.params.clone();
    let method_where_clause = method.sig.generics.where_clause.clone();

    // Parse method arguments (skip &mut self)
    let arg_infos =
        parse_method_arguments(method, has_explicit_lifetimes, param_attrs_map, rename_all)?;
    let has_any_lifetime = arg_infos.iter().any(|info| info.has_lifetime);

    // Validate FD parameters
    let fds_params: Vec<_> = arg_infos.iter().filter(|info| info.is_fds).collect();
    if fds_params.len() > 1 {
        return Err(Error::new_spanned(
            &method.sig,
            "method can have at most one parameter marked with #[zlink(fds)]",
        ));
    }

    // Separate FD parameters from regular parameters
    let regular_params: Vec<_> = arg_infos.iter().filter(|info| !info.is_fds).collect();
    let arg_names: Vec<_> = regular_params.iter().map(|info| info.name).collect();

    // Generate FD initialization
    #[cfg(feature = "std")]
    let fds_init = if let Some(fd_param) = fds_params.first() {
        let fd_name = fd_param.name;
        convert_fds(quote! { #fd_name }, crate_path)
    } else {
        quote! { ::std::vec::Vec::new() }
    };

    // Generate method signature with all method generics
    let generics = build_method_generics(
        &method_generic_params,
        has_any_lifetime,
        has_explicit_lifetimes,
    );
    // The struct of the regular parameters, which the FD parameter isn't part of, has only the
    // lifetimes that they use.
    let removed_lifetimes = removed_lifetimes(&method_generic_params, &arg_infos);
    let struct_generic_params =
        without_removed_lifetimes(&method_generic_params, &removed_lifetimes);
    let struct_has_lifetime = regular_params.iter().any(|info| info.has_lifetime);
    let struct_generics = build_method_generics(
        &struct_generic_params,
        struct_has_lifetime,
        has_explicit_lifetimes,
    );

    // Generate where clause combining lifetime bound with method's where clause
    let combined_where_clause = build_combined_where_clause(&method_where_clause);

    // Generate parameter list for the chain extension method (includes ALL params, including FDs)
    let all_param_fields: Vec<_> = arg_infos
        .iter()
        .map(|info| {
            let name = info.name;
            let ty = &info.ty_for_params;
            quote! { #name: #ty }
        })
        .collect();

    // Generate regular parameter fields (excluding FDs) for the params struct
    let regular_param_fields: Vec<_> = regular_params
        .iter()
        .map(|info| {
            let name = info.name;
            let ty = &info.ty_for_params;
            let serde_attrs = if let Some(ref renamed) = info.serialized_name {
                quote! { #[serde(rename = #renamed)] }
            } else {
                quote! {}
            };
            quote! {
                #serde_attrs
                #name: #ty
            }
        })
        .collect();

    if arg_infos.is_empty() {
        generate_no_params_method(
            &method_ident,
            method_path,
            method_attrs.is_oneway,
            #[cfg(feature = "std")]
            fds_init,
            crate_path,
        )
    } else {
        generate_with_params_method(
            &method_ident,
            method_path,
            generics,
            combined_where_clause,
            all_param_fields,
            regular_param_fields,
            arg_names,
            StructGenerics {
                generics: struct_generics,
                params: &struct_generic_params,
                has_lifetime: struct_has_lifetime,
                removed_lifetimes: &removed_lifetimes,
            },
            &method_where_clause,
            has_explicit_lifetimes,
            method_attrs.is_oneway,
            #[cfg(feature = "std")]
            fds_init,
            crate_path,
        )
    }
}

fn parse_method_arguments<'a>(
    method: &'a mut syn::TraitItemFn,
    has_explicit_lifetimes: bool,
    param_attrs_map: &std::collections::HashMap<String, ParamAttrs>,
    rename_all: Option<crate::naming::RenameAll>,
) -> Result<Vec<ArgInfo<'a>>, Error> {
    method
        .sig
        .inputs
        .iter_mut()
        .skip(1)
        .filter_map(|arg| {
            let FnArg::Typed(pat_type) = arg else {
                return None;
            };
            let Pat::Ident(pat_ident) = &*pat_type.pat else {
                return None;
            };

            let name = &pat_ident.ident;
            let ty = &pat_type.ty;

            // Get pre-extracted parameter attributes
            let param_attrs = param_attrs_map.get(&name.to_string());
            let serialized_name = match resolve_serialized_name(name, param_attrs, rename_all) {
                Ok(serialized_name) => serialized_name,
                Err(err) => return Some(Err(err)),
            };
            let is_fds = param_attrs.map(|attrs| attrs.is_fds).unwrap_or(false);

            // Only convert to single lifetime if there are no explicit lifetimes
            let ty_for_params = if has_explicit_lifetimes {
                (**ty).clone()
            } else {
                convert_to_single_lifetime(ty)
            };

            // Check if this argument has lifetimes
            let has_lifetime = type_contains_lifetime(&ty_for_params);

            Some(Ok(ArgInfo {
                name,
                ty_for_params,
                has_lifetime,
                is_optional: false,
                serialized_name,
                is_fds,
            }))
        })
        .collect()
}

fn build_method_generics(
    method_generic_params: &syn::punctuated::Punctuated<syn::GenericParam, syn::Token![,]>,
    has_any_lifetime: bool,
    has_explicit_lifetimes: bool,
) -> TokenStream {
    if !method_generic_params.is_empty() {
        if has_any_lifetime && !has_explicit_lifetimes {
            quote! { <'__proxy_params, #method_generic_params> }
        } else {
            quote! { <#method_generic_params> }
        }
    } else if has_any_lifetime && !has_explicit_lifetimes {
        quote! { <'__proxy_params> }
    } else {
        quote! {}
    }
}

fn build_combined_where_clause(method_where_clause: &Option<syn::WhereClause>) -> TokenStream {
    let mut combined_where_predicates =
        syn::punctuated::Punctuated::<syn::WherePredicate, syn::Token![,]>::new();
    if let Some(method_where) = method_where_clause {
        for predicate in &method_where.predicates {
            combined_where_predicates.push(predicate.clone());
        }
    }

    if !combined_where_predicates.is_empty() {
        quote! { where #combined_where_predicates }
    } else {
        quote! {}
    }
}

fn generate_no_params_method(
    method_name: &syn::Ident,
    method_path: &str,
    is_oneway: bool,
    #[cfg(feature = "std")] fds_init: TokenStream,
    crate_path: &TokenStream,
) -> Result<(TokenStream, TokenStream), Error> {
    let trait_method = quote! {
        /// Add a #method_name call to this chain.
        fn #method_name(
            self,
        ) -> #crate_path::Result<
            #crate_path::connection::chain::Chain<'c, S>
        >;
    };

    #[cfg(feature = "std")]
    let append_args = quote! { &call, #fds_init };
    #[cfg(not(feature = "std"))]
    let append_args = quote! { &call };

    let oneway = if is_oneway {
        quote! { .set_oneway(true) }
    } else {
        quote! {}
    };

    let call_creation = quote! {
        let call = #crate_path::Call::new({
            #[derive(::serde::Serialize, ::core::fmt::Debug)]
            #[serde(tag = "method")]
            enum MethodWrapper {
                #[serde(rename = #method_path)]
                Method,
            }
            MethodWrapper::Method
        }) #oneway;
    };

    let impl_method = quote! {
        fn #method_name(
            self,
        ) -> #crate_path::Result<
            #crate_path::connection::chain::Chain<'c, S>
        > {
            #call_creation
            self.append(#append_args)
        }
    };

    Ok((trait_method, impl_method))
}

#[allow(clippy::too_many_arguments)]
fn generate_with_params_method(
    method_name: &syn::Ident,
    method_path: &str,
    generics: TokenStream,
    combined_where_clause: TokenStream,
    all_param_fields: Vec<TokenStream>,
    regular_param_fields: Vec<TokenStream>,
    arg_names: Vec<&syn::Ident>,
    struct_generics: StructGenerics<'_>,
    method_where_clause: &Option<syn::WhereClause>,
    has_explicit_lifetimes: bool,
    is_oneway: bool,
    #[cfg(feature = "std")] fds_init: TokenStream,
    crate_path: &TokenStream,
) -> Result<(TokenStream, TokenStream), Error> {
    let trait_method = quote! {
        /// Add a #method_name call to this chain.
        fn #method_name #generics(
            self,
            #(#all_param_fields,)*
        ) -> #crate_path::Result<
            #crate_path::connection::chain::Chain<'c, S>
        >
        #combined_where_clause;
    };

    // Generate unique struct names for this method to avoid conflicts
    let params_struct_name = syn::Ident::new(
        &format!(
            "{}Params",
            snake_case_to_pascal_case(&crate::naming::unraw(method_name))
        ),
        method_name.span(),
    );
    let wrapper_enum_name = syn::Ident::new(
        &format!(
            "{}Wrapper",
            snake_case_to_pascal_case(&crate::naming::unraw(method_name))
        ),
        method_name.span(),
    );

    // Build generics without bounds for usage in type paths
    let struct_generics_without_bounds = build_struct_generics_without_bounds(
        struct_generics.params,
        struct_generics.has_lifetime,
        has_explicit_lifetimes,
    );

    // Build struct where clause adding Serialize and Debug bounds for generic parameters
    let struct_where = build_struct_where_clause(
        struct_generics.params,
        method_where_clause,
        struct_generics.removed_lifetimes,
    );
    let params_struct_generics = struct_generics.generics;

    #[cfg(feature = "std")]
    let append_args = quote! { &call, #fds_init };
    #[cfg(not(feature = "std"))]
    let append_args = quote! { &call };

    let method_call_expr = quote! {
        {
            #[derive(::serde::Serialize, ::core::fmt::Debug)]
            struct #params_struct_name #params_struct_generics
            #struct_where
            {
                #(#regular_param_fields,)*
            }

            #[derive(::serde::Serialize, ::core::fmt::Debug)]
            #[serde(tag = "method", content = "parameters")]
            enum #wrapper_enum_name #struct_generics_without_bounds
            #struct_where
            {
                #[serde(rename = #method_path)]
                Method(#params_struct_name #struct_generics_without_bounds),
            }

            #wrapper_enum_name::Method(#params_struct_name {
                #(#arg_names,)*
            })
        }
    };

    let call_creation = if is_oneway {
        quote! { let call = #crate_path::Call::new(#method_call_expr).set_oneway(true); }
    } else {
        quote! { let call = #crate_path::Call::new(#method_call_expr); }
    };

    let impl_method = quote! {
        fn #method_name #generics(
            self,
            #(#all_param_fields,)*
        ) -> #crate_path::Result<
            #crate_path::connection::chain::Chain<'c, S>
        >
        #combined_where_clause
        {
            #call_creation
            self.append(#append_args)
        }
    };

    Ok((trait_method, impl_method))
}

fn build_struct_generics_without_bounds(
    method_generic_params: &syn::punctuated::Punctuated<syn::GenericParam, syn::Token![,]>,
    has_any_lifetime: bool,
    has_explicit_lifetimes: bool,
) -> TokenStream {
    if !method_generic_params.is_empty() {
        let generic_names: Vec<_> = method_generic_params
            .iter()
            .map(|param| match param {
                syn::GenericParam::Type(type_param) => {
                    let name = &type_param.ident;
                    quote! { #name }
                }
                syn::GenericParam::Lifetime(lifetime_param) => {
                    let lifetime = &lifetime_param.lifetime;
                    quote! { #lifetime }
                }
                syn::GenericParam::Const(const_param) => {
                    let name = &const_param.ident;
                    quote! { #name }
                }
            })
            .collect();

        if has_any_lifetime && !has_explicit_lifetimes {
            quote! { <'__proxy_params, #(#generic_names),*> }
        } else {
            quote! { <#(#generic_names),*> }
        }
    } else if has_any_lifetime && !has_explicit_lifetimes {
        quote! { <'__proxy_params> }
    } else {
        quote! {}
    }
}

fn build_struct_where_clause(
    method_generic_params: &syn::punctuated::Punctuated<syn::GenericParam, syn::Token![,]>,
    method_where_clause: &Option<syn::WhereClause>,
    removed_lifetimes: &std::collections::HashSet<String>,
) -> Option<syn::WhereClause> {
    let mut predicates = syn::punctuated::Punctuated::<syn::WherePredicate, syn::Token![,]>::new();

    // Add Serialize and Debug bounds for all type parameters
    for param in method_generic_params {
        if let syn::GenericParam::Type(type_param) = param {
            let ident = &type_param.ident;
            predicates.push(syn::parse_quote!(#ident: ::serde::Serialize));
            predicates.push(syn::parse_quote!(#ident: ::core::fmt::Debug));
        }
    }

    // Add existing method where clause predicates, without what names lifetimes that the struct
    // doesn't have.
    if let Some(method_where) = method_where_clause {
        for predicate in &method_where.predicates {
            if let Some(predicate) =
                predicate_without_removed_lifetimes(predicate, removed_lifetimes)
            {
                predicates.push(predicate);
            }
        }
    }

    if predicates.is_empty() {
        None
    } else {
        Some(syn::WhereClause {
            where_token: syn::token::Where::default(),
            predicates,
        })
    }
}

/// The generics of the struct that holds the regular parameters of a method.
struct StructGenerics<'a> {
    /// The generics to declare the struct with.
    generics: TokenStream,
    /// The generic parameters of the method that the struct has.
    params: &'a syn::punctuated::Punctuated<syn::GenericParam, syn::Token![,]>,
    /// Whether the regular parameters have lifetimes.
    has_lifetime: bool,
    /// The names of the lifetimes of the method that the struct doesn't have.
    removed_lifetimes: &'a std::collections::HashSet<String>,
}
