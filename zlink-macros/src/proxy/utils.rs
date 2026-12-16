use super::types::ArgInfo;
use crate::{
    naming::{self, Grammar, NameSource, RenameAll},
    utils::*,
};
use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use std::collections::HashSet;
use syn::{
    Attribute, Error, Expr, GenericArgument, GenericParam, Ident, Lit, LitStr, Meta, PathArguments,
    ReturnType, Type, WherePredicate, punctuated::Punctuated,
};

/// Convert snake_case to PascalCase.
pub(super) fn snake_case_to_pascal_case(input: &str) -> String {
    input
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            let Some(first) = chars.next() else {
                return String::new();
            };
            first.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase()
        })
        .collect()
}

/// Convert any lifetime references to use our single '__proxy_params lifetime.
pub(super) fn convert_to_single_lifetime(ty: &Type) -> Type {
    convert_type_lifetimes(ty, "'__proxy_params")
}

/// Check if a type contains any non-static lifetime references.
/// This recursively checks all nested types.
/// Note: `'static` lifetimes are not considered problematic for chain methods.
pub(super) fn type_contains_lifetime(ty: &Type) -> bool {
    match ty {
        Type::Reference(type_ref) => {
            // Check if it's a 'static reference
            match &type_ref.lifetime {
                Some(lt) if lt.ident == "static" => {
                    // 'static is fine, but check the inner type
                    type_contains_lifetime(&type_ref.elem)
                }
                Some(_) => true, // Non-static lifetime
                None => true,    // Elided lifetime (treated as non-static)
            }
        }
        Type::Path(type_path) => type_path.path.segments.iter().any(|segment| {
            let PathArguments::AngleBracketed(args) = &segment.arguments else {
                return false;
            };
            args.args.iter().any(|arg| match arg {
                GenericArgument::Lifetime(lt) => lt.ident != "static",
                GenericArgument::Type(ty) => type_contains_lifetime(ty),
                _ => false,
            })
        }),
        Type::Slice(type_slice) => type_contains_lifetime(&type_slice.elem),
        Type::Array(type_array) => type_contains_lifetime(&type_array.elem),
        Type::Tuple(type_tuple) => type_tuple.elems.iter().any(type_contains_lifetime),
        Type::Ptr(type_ptr) => type_contains_lifetime(&type_ptr.elem),
        Type::Paren(type_paren) => type_contains_lifetime(&type_paren.elem),
        Type::Group(type_group) => type_contains_lifetime(&type_group.elem),
        _ => false,
    }
}

/// Collect all type parameter names used in a type.
pub(super) fn collect_used_type_params(ty: &Type, used: &mut HashSet<String>) {
    match ty {
        Type::Path(type_path) => {
            for segment in &type_path.path.segments {
                // Check if the segment itself is a type parameter (simple identifier)
                if type_path.path.segments.len() == 1 {
                    used.insert(segment.ident.to_string());
                }

                // Check generic arguments
                let PathArguments::AngleBracketed(args) = &segment.arguments else {
                    continue;
                };
                for arg in &args.args {
                    if let GenericArgument::Type(inner_ty) = arg {
                        collect_used_type_params(inner_ty, used);
                    }
                }
            }
        }
        Type::Reference(type_ref) => collect_used_type_params(&type_ref.elem, used),
        Type::Slice(type_slice) => collect_used_type_params(&type_slice.elem, used),
        Type::Array(type_array) => collect_used_type_params(&type_array.elem, used),
        Type::Tuple(type_tuple) => {
            for elem in &type_tuple.elems {
                collect_used_type_params(elem, used);
            }
        }
        Type::Ptr(type_ptr) => collect_used_type_params(&type_ptr.elem, used),
        Type::Paren(type_paren) => collect_used_type_params(&type_paren.elem, used),
        Type::Group(type_group) => collect_used_type_params(&type_group.elem, used),
        _ => {} // Other types don't contain type parameters we care about
    }
}

/// The names of the lifetimes of `params`, such as `a` for `'a`, that the regular parameters in
/// `arg_infos` don't use.
///
/// The struct that a method serializes its parameters with holds the regular parameters alone, and
/// not the FD one, so it can't have these lifetimes, as Rust rejects lifetime parameters that a
/// struct doesn't use. Nor can it have the bounds that name them.
pub(super) fn removed_lifetimes<'p, P>(params: P, arg_infos: &[ArgInfo<'_>]) -> HashSet<String>
where
    P: IntoIterator<Item = &'p GenericParam>,
{
    let mut used = HashSet::new();
    for info in arg_infos.iter().filter(|info| !info.is_fds) {
        collect_lifetimes(info.ty_for_params.to_token_stream(), &mut used);
    }

    params
        .into_iter()
        .filter_map(|param| match param {
            GenericParam::Lifetime(lifetime_param) => {
                Some(lifetime_param.lifetime.ident.to_string())
            }
            _ => None,
        })
        .filter(|lifetime| !used.contains(lifetime))
        .collect()
}

/// `params`, without the lifetimes in `removed`, and without the bounds that name them.
pub(super) fn without_removed_lifetimes(
    params: &Punctuated<GenericParam, syn::Token![,]>,
    removed: &HashSet<String>,
) -> Punctuated<GenericParam, syn::Token![,]> {
    params
        .iter()
        .filter_map(|param| {
            let mut param = param.clone();
            match &mut param {
                GenericParam::Lifetime(lifetime_param) => {
                    if removed.contains(&lifetime_param.lifetime.ident.to_string()) {
                        return None;
                    }
                    if names_any(&lifetime_param.bounds, removed) {
                        lifetime_param.bounds =
                            without_bounds_naming(&lifetime_param.bounds, removed);
                        if lifetime_param.bounds.is_empty() {
                            lifetime_param.colon_token = None;
                        }
                    }
                }
                GenericParam::Type(type_param) => {
                    if names_any(&type_param.bounds, removed) {
                        type_param.bounds = without_bounds_naming(&type_param.bounds, removed);
                        if type_param.bounds.is_empty() {
                            type_param.colon_token = None;
                        }
                    }
                }
                GenericParam::Const(_) => {}
            }

            Some(param)
        })
        .collect()
}

/// `predicate`, without its bounds that name a lifetime in `removed`, or nothing if what it bounds
/// names one, or no bound is left.
///
/// The lifetimes that a predicate declares itself, such as `'de` in `for<'de> Deserialize<'de>`,
/// are never in `removed`, as they can't have the name of a lifetime of the method.
pub(super) fn predicate_without_removed_lifetimes(
    predicate: &WherePredicate,
    removed: &HashSet<String>,
) -> Option<WherePredicate> {
    if !names_any(predicate, removed) {
        return Some(predicate.clone());
    }

    let predicate = match predicate {
        WherePredicate::Lifetime(lifetime_predicate) => {
            if removed.contains(&lifetime_predicate.lifetime.ident.to_string()) {
                return None;
            }
            let mut lifetime_predicate = lifetime_predicate.clone();
            lifetime_predicate.bounds = without_bounds_naming(&lifetime_predicate.bounds, removed);
            if lifetime_predicate.bounds.is_empty() {
                return None;
            }

            WherePredicate::Lifetime(lifetime_predicate)
        }
        WherePredicate::Type(type_predicate) => {
            if names_any(&type_predicate.bounded_ty, removed) {
                return None;
            }
            let mut type_predicate = type_predicate.clone();
            type_predicate.bounds = without_bounds_naming(&type_predicate.bounds, removed);
            if type_predicate.bounds.is_empty() {
                return None;
            }

            WherePredicate::Type(type_predicate)
        }
        // A kind of predicate that syn may add, which names a removed lifetime, as checked above.
        _ => return None,
    };

    Some(predicate)
}

/// `bounds`, without those that name a lifetime in `removed`.
fn without_bounds_naming<T, P>(
    bounds: &Punctuated<T, P>,
    removed: &HashSet<String>,
) -> Punctuated<T, P>
where
    T: ToTokens + Clone,
    P: Default,
{
    bounds
        .iter()
        .filter(|bound| !names_any(*bound, removed))
        .cloned()
        .collect()
}

/// Whether `tokens` name any of `lifetimes`.
fn names_any<T>(tokens: &T, lifetimes: &HashSet<String>) -> bool
where
    T: ToTokens + ?Sized,
{
    let mut named = HashSet::new();
    collect_lifetimes(tokens.to_token_stream(), &mut named);

    !named.is_disjoint(lifetimes)
}

/// Collect the names of the lifetimes in `tokens`.
fn collect_lifetimes(tokens: TokenStream, lifetimes: &mut HashSet<String>) {
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == '\'' => {
                if let Some(TokenTree::Ident(ident)) = tokens.peek() {
                    lifetimes.insert(ident.to_string());
                }
            }
            TokenTree::Group(group) => collect_lifetimes(group.stream(), lifetimes),
            _ => {}
        }
    }
}

/// Extract and process zlink attributes from a list of attributes.
/// Returns the processed value and removes the attributes from the list.
pub(super) fn extract_zlink_attrs<T, F>(attrs: &mut Vec<Attribute>, processor: F) -> Option<T>
where
    F: FnOnce(Punctuated<Meta, syn::Token![,]>) -> Result<T, Error>,
{
    let mut zlink_attr_indices = Vec::new();
    let mut meta_items_to_process = None;

    for (i, attr) in attrs.iter().enumerate() {
        if !attr.path().is_ident("zlink") {
            continue;
        }

        let Meta::List(list) = &attr.meta else {
            continue;
        };

        if list.tokens.is_empty() {
            continue;
        }

        // Parse all meta items in this zlink attribute
        if meta_items_to_process.is_none()
            && let Ok(meta_items) =
                list.parse_args_with(Punctuated::<Meta, syn::Token![,]>::parse_terminated)
        {
            meta_items_to_process = Some(meta_items);
            zlink_attr_indices.push(i);
        }
    }

    // Process the found meta items if any
    let result = if let Some(meta_items) = meta_items_to_process {
        processor(meta_items).ok()
    } else {
        None
    };

    // Remove the zlink attributes we processed (in reverse order to preserve indices)
    for &index in zlink_attr_indices.iter().rev() {
        attrs.remove(index);
    }

    result
}

/// Parse a rename value from an expression.
///
/// The literal is kept, not just its value, so a bad name can be reported against the span the
/// user wrote it at.
///
/// A `macro_rules` macro passes a literal on in an invisible group, which stays around the value
/// where more follows it in the attribute, as in `#[zlink(rename = $name, oneway)]`, so the value
/// is taken out of its groups first.
pub(super) fn parse_rename_value(expr: &Expr) -> Result<Option<LitStr>, Error> {
    let mut value = expr;
    while let Expr::Group(group) = value {
        value = &group.expr;
    }

    match value {
        Expr::Lit(syn::ExprLit {
            lit: Lit::Str(lit_str),
            ..
        }) => Ok(Some(lit_str.clone())),
        _ => Err(Error::new_spanned(
            expr,
            "rename value must be a string literal",
        )),
    }
}

/// Parameter attributes extracted from #[zlink(...)] on parameters.
#[derive(Default)]
pub(super) struct ParamAttrs {
    pub rename: Option<LitStr>,
    pub is_fds: bool,
}

/// The name a parameter should carry on the wire, when it differs from its Rust ident.
///
/// An explicit `#[zlink(rename = "...")]` wins over the trait-level `rename_all_arguments`. A
/// `rename_all_arguments` convention is applied to the unraw'd ident -- `r#` is Rust syntax,
/// never part of the name. Whichever name ends up on the wire, including the unraw'd ident itself
/// when there is neither a rename nor a convention, is checked against the Varlink field grammar,
/// which Rust idents like `_foo` and conventions like `kebab-case` cannot always satisfy.
pub(super) fn resolve_serialized_name(
    ident: &Ident,
    param_attrs: Option<&ParamAttrs>,
    rename_all: Option<RenameAll>,
) -> Result<Option<String>, Error> {
    // File descriptors travel out of band: their parameter's name never reaches the wire.
    if param_attrs.is_some_and(|attrs| attrs.is_fds) {
        return Ok(None);
    }

    if let Some(lit) = param_attrs.and_then(|attrs| attrs.rename.as_ref()) {
        let name = lit.value();
        naming::validate(
            &name,
            Grammar::Field,
            "parameter name",
            NameSource::Rename(lit),
        )?;

        return Ok(Some(name));
    }

    let Some(rule) = rename_all else {
        // Without a rename, serde puts the unraw'd ident itself on the wire.
        naming::validate(
            &naming::unraw(ident),
            Grammar::Field,
            "parameter name",
            NameSource::Ident(ident),
        )?;

        return Ok(None);
    };

    let name = rule.apply_to_field(&naming::unraw(ident));
    naming::validate(
        &name,
        Grammar::Field,
        "parameter name",
        NameSource::Ident(ident),
    )?;

    Ok(Some(name))
}

/// The method's full wire name, `<interface>.<Method>`.
///
/// An explicit `#[zlink(rename = "...")]` is taken verbatim; otherwise the unraw'd ident is
/// converted to PascalCase. Either way, it has to be a name Varlink can express.
pub(super) fn resolve_method_path(
    interface: &str,
    ident: &Ident,
    rename: Option<&LitStr>,
) -> Result<String, Error> {
    let (name, source) = match rename {
        Some(lit) => (lit.value(), NameSource::Rename(lit)),
        None => (
            snake_case_to_pascal_case(&naming::unraw(ident)),
            NameSource::Ident(ident),
        ),
    };
    naming::validate(&name, Grammar::Type, "method name", source)?;

    Ok(format!("{interface}.{name}"))
}

/// Extract parameter attributes from zlink attributes and remove processed attributes.
pub(super) fn extract_param_attrs(attrs: &mut Vec<Attribute>) -> Result<ParamAttrs, Error> {
    let attrs_result = extract_zlink_attrs(attrs, |meta_items| {
        let mut param_attrs = ParamAttrs::default();

        for meta in meta_items {
            match &meta {
                Meta::NameValue(nv) if nv.path.is_ident("rename") => {
                    if param_attrs.rename.is_some() {
                        return Err(Error::new_spanned(
                            &meta,
                            "duplicate `rename` attribute on parameter",
                        ));
                    }
                    param_attrs.rename = parse_rename_value(&nv.value)?;
                }
                Meta::Path(path) if path.is_ident("fds") => {
                    if param_attrs.is_fds {
                        return Err(Error::new_spanned(
                            &meta,
                            "duplicate `fds` attribute on parameter",
                        ));
                    }
                    param_attrs.is_fds = true;
                }
                _ => {
                    return Err(Error::new_spanned(
                        &meta,
                        "unknown zlink attribute on parameter",
                    ));
                }
            }
        }

        Ok(param_attrs)
    });
    Ok(attrs_result.unwrap_or_default())
}

/// Build a combined where clause from existing constraints, new constraint, and generic bounds.
pub(super) fn build_combined_where_clause(
    existing: Option<syn::WhereClause>,
    new_constraint: syn::WherePredicate,
    generics: &syn::Generics,
) -> syn::WhereClause {
    let mut where_clause = existing.unwrap_or_else(|| syn::parse_quote!(where));

    // Add new constraint
    where_clause.predicates.push(new_constraint);

    // Add generic bounds to where clause
    for param in &generics.params {
        if let syn::GenericParam::Type(type_param) = param
            && !type_param.bounds.is_empty()
        {
            let type_name = &type_param.ident;
            let bounds = &type_param.bounds;
            where_clause
                .predicates
                .push(syn::parse_quote!(#type_name: #bounds));
        }
    }

    where_clause
}

/// Parse the return type of a proxy method.
pub(super) fn parse_return_type(
    output: &ReturnType,
    is_streaming: bool,
    return_fds: bool,
) -> Result<(Type, Type), Error> {
    match output {
        ReturnType::Default => Err(Error::new_spanned(
            output,
            "proxy methods must have a return type",
        )),
        ReturnType::Type(_, ty) => {
            if is_streaming && return_fds {
                // For streaming methods with FDs, expect Result<impl Stream<Item =
                // Result<(Result<T, E>, Vec<OwnedFd>)>>>
                extract_streaming_with_fds_result_types(ty)
            } else if is_streaming {
                // For streaming methods, expect Result<impl Stream<Item = Result<Result<T, E>>>>
                extract_streaming_result_types(ty)
            } else if return_fds {
                // For FD-returning methods, expect Result<(Result<T, E>, Vec<OwnedFd>)>
                extract_fds_result_types(ty)
            } else {
                // Extract Result<Result<T, E>> or impl Future<Output = Result<Result<T, E>>>
                extract_nested_result_types(ty)
            }
        }
    }
}

fn extract_nested_result_types(ty: &Type) -> Result<(Type, Type), Error> {
    const ERROR_MSG: &str = "expected Result<Result<ReplyType, ErrorType>> or \
                             impl Future<Output = Result<Result<ReplyType, ErrorType>>>";

    match ty {
        Type::Path(type_path) => extract_result_from_path(type_path, ERROR_MSG),
        Type::ImplTrait(impl_trait) => extract_from_future_output(impl_trait, ERROR_MSG),
        _ => Err(Error::new_spanned(ty, ERROR_MSG)),
    }
}

fn extract_fds_result_types(ty: &Type) -> Result<(Type, Type), Error> {
    const ERROR_MSG: &str = "expected Result<(Result<ReplyType, ErrorType>, Vec<OwnedFd>)> or \
                             impl Future<Output = Result<(Result<ReplyType, ErrorType>, \
                             Vec<OwnedFd>)>>";

    match ty {
        Type::Path(type_path) => extract_fds_result_from_path(type_path, ERROR_MSG),
        Type::ImplTrait(impl_trait) => extract_fds_from_future_output(impl_trait, ERROR_MSG),
        _ => Err(Error::new_spanned(ty, ERROR_MSG)),
    }
}

fn extract_result_from_path(
    type_path: &syn::TypePath,
    error_msg: &str,
) -> Result<(Type, Type), Error> {
    let segment = type_path
        .path
        .segments
        .last()
        .ok_or_else(|| Error::new_spanned(type_path, error_msg))?;

    if segment.ident != "Result" {
        return Err(Error::new_spanned(type_path, error_msg));
    }

    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Err(Error::new_spanned(type_path, error_msg));
    };

    let GenericArgument::Type(inner_ty) = args
        .args
        .first()
        .ok_or_else(|| Error::new_spanned(type_path, error_msg))?
    else {
        return Err(Error::new_spanned(type_path, error_msg));
    };

    extract_inner_result_types(inner_ty)
}

fn extract_from_future_output(
    impl_trait: &syn::TypeImplTrait,
    error_msg: &str,
) -> Result<(Type, Type), Error> {
    impl_trait
        .bounds
        .iter()
        .find_map(|bound| {
            let syn::TypeParamBound::Trait(trait_bound) = bound else {
                return None;
            };
            let segment = trait_bound.path.segments.last()?;
            if segment.ident != "Future" {
                return None;
            }
            let PathArguments::AngleBracketed(args) = &segment.arguments else {
                return None;
            };
            args.args.iter().find_map(|arg| match arg {
                GenericArgument::AssocType(assoc) if assoc.ident == "Output" => {
                    Some(extract_nested_result_types(&assoc.ty))
                }
                _ => None,
            })
        })
        .unwrap_or_else(|| Err(Error::new_spanned(impl_trait, error_msg)))
}

fn extract_inner_result_types(ty: &Type) -> Result<(Type, Type), Error> {
    let Type::Path(type_path) = ty else {
        return Err(Error::new_spanned(
            ty,
            "expected inner Result<ReplyType, ErrorType>",
        ));
    };

    let segment = match type_path.path.segments.last() {
        Some(segment) if segment.ident == "Result" => segment,
        _ => {
            return Err(Error::new_spanned(
                ty,
                "expected inner Result<ReplyType, ErrorType>",
            ));
        }
    };

    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Err(Error::new_spanned(
            ty,
            "expected inner Result<ReplyType, ErrorType>",
        ));
    };

    match (args.args.get(0), args.args.get(1)) {
        (Some(GenericArgument::Type(reply_ty)), Some(GenericArgument::Type(error_ty)))
            if args.args.len() == 2 =>
        {
            // The checks of the shape of the reply type, such as whether it's `()`, would miss one
            // in a group.
            Ok((ungrouped(reply_ty).clone(), error_ty.clone()))
        }
        _ => Err(Error::new_spanned(
            ty,
            "expected inner Result<ReplyType, ErrorType>",
        )),
    }
}

fn extract_fds_result_from_path(
    type_path: &syn::TypePath,
    error_msg: &str,
) -> Result<(Type, Type), Error> {
    let segment = type_path
        .path
        .segments
        .last()
        .ok_or_else(|| Error::new_spanned(type_path, error_msg))?;

    if segment.ident != "Result" {
        return Err(Error::new_spanned(type_path, error_msg));
    }

    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Err(Error::new_spanned(type_path, error_msg));
    };

    let GenericArgument::Type(tuple_ty) = args
        .args
        .first()
        .ok_or_else(|| Error::new_spanned(type_path, error_msg))?
    else {
        return Err(Error::new_spanned(type_path, error_msg));
    };

    extract_tuple_result_and_fds(tuple_ty, error_msg)
}

fn extract_fds_from_future_output(
    impl_trait: &syn::TypeImplTrait,
    error_msg: &str,
) -> Result<(Type, Type), Error> {
    impl_trait
        .bounds
        .iter()
        .find_map(|bound| {
            let syn::TypeParamBound::Trait(trait_bound) = bound else {
                return None;
            };
            let segment = trait_bound.path.segments.last()?;
            if segment.ident != "Future" {
                return None;
            }
            let PathArguments::AngleBracketed(args) = &segment.arguments else {
                return None;
            };
            args.args.iter().find_map(|arg| match arg {
                GenericArgument::AssocType(assoc) if assoc.ident == "Output" => {
                    Some(extract_fds_result_types(&assoc.ty))
                }
                _ => None,
            })
        })
        .unwrap_or_else(|| Err(Error::new_spanned(impl_trait, error_msg)))
}

fn extract_tuple_result_and_fds(ty: &Type, error_msg: &str) -> Result<(Type, Type), Error> {
    let Type::Tuple(tuple) = ty else {
        return Err(Error::new_spanned(ty, error_msg));
    };

    if tuple.elems.len() != 2 {
        return Err(Error::new_spanned(ty, error_msg));
    }

    // Extract Result<T, E> from first element
    extract_inner_result_types(&tuple.elems[0])
}

fn extract_streaming_result_types(ty: &Type) -> Result<(Type, Type), Error> {
    const ERROR_MSG: &str =
        "expected Result<impl Stream<Item = Result<Result<ReplyType, ErrorType>>>>";

    match ty {
        Type::Path(type_path) => {
            // Direct Result<impl Stream<...>>
            let segment = type_path
                .path
                .segments
                .last()
                .ok_or_else(|| Error::new_spanned(type_path, ERROR_MSG))?;

            if segment.ident != "Result" {
                return Err(Error::new_spanned(type_path, ERROR_MSG));
            }

            let PathArguments::AngleBracketed(args) = &segment.arguments else {
                return Err(Error::new_spanned(type_path, ERROR_MSG));
            };

            let GenericArgument::Type(stream_ty) = args
                .args
                .first()
                .ok_or_else(|| Error::new_spanned(type_path, ERROR_MSG))?
            else {
                return Err(Error::new_spanned(type_path, ERROR_MSG));
            };

            extract_stream_item_types(stream_ty)
        }
        Type::ImplTrait(impl_trait) => {
            // impl Future<Output = Result<impl Stream<...>>>
            impl_trait
                .bounds
                .iter()
                .find_map(|bound| {
                    let syn::TypeParamBound::Trait(trait_bound) = bound else {
                        return None;
                    };
                    let segment = trait_bound.path.segments.last()?;
                    if segment.ident != "Future" {
                        return None;
                    }
                    let PathArguments::AngleBracketed(args) = &segment.arguments else {
                        return None;
                    };
                    args.args.iter().find_map(|arg| match arg {
                        GenericArgument::AssocType(assoc) if assoc.ident == "Output" => {
                            Some(extract_streaming_result_types(&assoc.ty))
                        }
                        _ => None,
                    })
                })
                .unwrap_or_else(|| Err(Error::new_spanned(impl_trait, ERROR_MSG)))
        }
        _ => Err(Error::new_spanned(ty, ERROR_MSG)),
    }
}

fn extract_stream_item_types(ty: &Type) -> Result<(Type, Type), Error> {
    match ty {
        Type::ImplTrait(impl_trait) => {
            // impl Stream<Item = Result<Result<T, E>>>
            impl_trait
                .bounds
                .iter()
                .find_map(|bound| {
                    let syn::TypeParamBound::Trait(trait_bound) = bound else {
                        return None;
                    };
                    let segment = trait_bound.path.segments.last()?;
                    if segment.ident != "Stream" {
                        return None;
                    }
                    let PathArguments::AngleBracketed(args) = &segment.arguments else {
                        return None;
                    };
                    args.args.iter().find_map(|arg| match arg {
                        GenericArgument::AssocType(assoc) if assoc.ident == "Item" => {
                            Some(extract_nested_result_types(&assoc.ty))
                        }
                        _ => None,
                    })
                })
                .unwrap_or_else(|| {
                    Err(Error::new_spanned(
                        ty,
                        "expected impl Stream<Item = Result<Result<ReplyType, ErrorType>>>",
                    ))
                })
        }
        _ => Err(Error::new_spanned(
            ty,
            "expected impl Stream<Item = Result<Result<ReplyType, ErrorType>>>",
        )),
    }
}

fn extract_streaming_with_fds_result_types(ty: &Type) -> Result<(Type, Type), Error> {
    const ERROR_MSG: &str =
        "expected Result<impl Stream<Item = Result<(Result<ReplyType, ErrorType>, Vec<OwnedFd>)>>>";

    match ty {
        Type::Path(type_path) => {
            // Direct Result<impl Stream<...>>
            let segment = type_path
                .path
                .segments
                .last()
                .ok_or_else(|| Error::new_spanned(type_path, ERROR_MSG))?;

            if segment.ident != "Result" {
                return Err(Error::new_spanned(type_path, ERROR_MSG));
            }

            let PathArguments::AngleBracketed(args) = &segment.arguments else {
                return Err(Error::new_spanned(type_path, ERROR_MSG));
            };

            let GenericArgument::Type(stream_ty) = args
                .args
                .first()
                .ok_or_else(|| Error::new_spanned(type_path, ERROR_MSG))?
            else {
                return Err(Error::new_spanned(type_path, ERROR_MSG));
            };

            extract_stream_item_fds_types(stream_ty)
        }
        Type::ImplTrait(impl_trait) => {
            // impl Future<Output = Result<impl Stream<...>>>
            impl_trait
                .bounds
                .iter()
                .find_map(|bound| {
                    let syn::TypeParamBound::Trait(trait_bound) = bound else {
                        return None;
                    };
                    let segment = trait_bound.path.segments.last()?;
                    if segment.ident != "Future" {
                        return None;
                    }
                    let PathArguments::AngleBracketed(args) = &segment.arguments else {
                        return None;
                    };
                    args.args.iter().find_map(|arg| match arg {
                        GenericArgument::AssocType(assoc) if assoc.ident == "Output" => {
                            Some(extract_streaming_with_fds_result_types(&assoc.ty))
                        }
                        _ => None,
                    })
                })
                .unwrap_or_else(|| Err(Error::new_spanned(impl_trait, ERROR_MSG)))
        }
        _ => Err(Error::new_spanned(ty, ERROR_MSG)),
    }
}

fn extract_stream_item_fds_types(ty: &Type) -> Result<(Type, Type), Error> {
    match ty {
        Type::ImplTrait(impl_trait) => {
            // impl Stream<Item = Result<(Result<T, E>, Vec<OwnedFd>)>>
            impl_trait
                .bounds
                .iter()
                .find_map(|bound| {
                    let syn::TypeParamBound::Trait(trait_bound) = bound else {
                        return None;
                    };
                    let segment = trait_bound.path.segments.last()?;
                    if segment.ident != "Stream" {
                        return None;
                    }
                    let PathArguments::AngleBracketed(args) = &segment.arguments else {
                        return None;
                    };
                    args.args.iter().find_map(|arg| match arg {
                        GenericArgument::AssocType(assoc) if assoc.ident == "Item" => {
                            Some(extract_fds_result_types(&assoc.ty))
                        }
                        _ => None,
                    })
                })
                .unwrap_or_else(|| {
                    Err(Error::new_spanned(
                        ty,
                        "expected impl Stream<Item = Result<(Result<ReplyType, ErrorType>, Vec<OwnedFd>)>>",
                    ))
                })
        }
        _ => Err(Error::new_spanned(
            ty,
            "expected impl Stream<Item = Result<(Result<ReplyType, ErrorType>, Vec<OwnedFd>)>>",
        )),
    }
}

/// `ty` out of the invisible group that a `macro_rules` macro puts around a type that it passes on,
/// and out of parentheses.
fn ungrouped(ty: &Type) -> &Type {
    match ty {
        Type::Group(syn::TypeGroup { elem, .. }) | Type::Paren(syn::TypeParen { elem, .. }) => {
            ungrouped(elem)
        }
        _ => ty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    /// `rename_all` must see `type`, not `r#type`: the prefix is Rust syntax, not the name.
    #[test]
    fn rename_all_applies_to_the_unrawed_ident() {
        let ident: Ident = parse_quote!(r#type);
        let name = resolve_serialized_name(&ident, None, Some(RenameAll::Pascal)).unwrap();

        assert_eq!(name.as_deref(), Some("Type"));
    }

    #[test]
    fn explicit_rename_beats_rename_all() {
        let ident: Ident = parse_quote!(dry_run);
        let attrs = ParamAttrs {
            rename: Some(parse_quote!("customName")),
            is_fds: false,
        };
        let name = resolve_serialized_name(&ident, Some(&attrs), Some(RenameAll::Pascal)).unwrap();

        assert_eq!(name.as_deref(), Some("customName"));
    }

    #[test]
    fn no_attrs_leave_the_ident_alone() {
        let ident: Ident = parse_quote!(dry_run);

        assert_eq!(resolve_serialized_name(&ident, None, None).unwrap(), None);
    }

    /// A produced name the Varlink field grammar cannot express is a compile error, not a wire
    /// name the peer rejects.
    #[test]
    fn invalid_produced_name_is_rejected() {
        let ident: Ident = parse_quote!(dry_run);
        let err = resolve_serialized_name(&ident, None, Some(RenameAll::Kebab))
            .unwrap_err()
            .to_string();

        assert!(err.contains("`dry-run`"), "must name the bad name: {err}");
    }

    #[test]
    fn method_path_is_the_pascal_cased_ident() {
        let ident: Ident = parse_quote!(get_data);

        assert_eq!(
            resolve_method_path("org.example.Foo", &ident, None).unwrap(),
            "org.example.Foo.GetData"
        );
    }

    /// The `r#` of a raw ident is Rust syntax, not part of the name.
    #[test]
    fn method_path_uses_the_unrawed_ident() {
        let ident: Ident = parse_quote!(r#type);

        assert_eq!(
            resolve_method_path("org.example.Foo", &ident, None).unwrap(),
            "org.example.Foo.Type"
        );
    }

    #[test]
    fn explicit_method_rename_is_taken_verbatim() {
        let ident: Ident = parse_quote!(get_data);
        let rename: LitStr = parse_quote!("fetchData");

        // Not a Varlink type name, so verbatim means rejected rather than PascalCased.
        resolve_method_path("org.example.Foo", &ident, Some(&rename)).unwrap_err();

        let rename: LitStr = parse_quote!("FetchData");
        assert_eq!(
            resolve_method_path("org.example.Foo", &ident, Some(&rename)).unwrap(),
            "org.example.Foo.FetchData"
        );
    }

    /// A rename is the user's own word, so rejecting it must not suggest they write one.
    #[test]
    fn invalid_method_rename_is_rejected_against_the_literal() {
        let ident: Ident = parse_quote!(get_data);
        let rename: LitStr = parse_quote!("get-data");
        let err = resolve_method_path("org.example.Foo", &ident, Some(&rename))
            .unwrap_err()
            .to_string();

        assert!(err.contains("`get-data`"), "must quote the bad name: {err}");
        assert!(
            err.contains("method name"),
            "must say what the name is for: {err}"
        );
        assert!(!err.contains("rename"), "must not suggest a rename: {err}");
    }

    /// A derived name that Varlink can't express can only be fixed with a rename, so say so.
    #[test]
    fn invalid_derived_method_name_suggests_a_rename() {
        let ident: Ident = parse_quote!(größe);
        let err = resolve_method_path("org.example.Foo", &ident, None)
            .unwrap_err()
            .to_string();

        assert!(
            err.contains("`Größe`"),
            "must quote the derived name: {err}"
        );
        assert!(err.contains("rename"), "must suggest a rename: {err}");
    }

    /// Rust accepts idents that the Varlink field grammar doesn't, and without a rename the ident
    /// is the name on the wire.
    #[test]
    fn unrenamed_idents_must_fit_the_field_grammar() {
        for name in ["_foo", "foo_", "foo__bar"] {
            let ident = Ident::new(name, proc_macro2::Span::call_site());
            let err = resolve_serialized_name(&ident, None, None)
                .unwrap_err()
                .to_string();

            assert!(
                err.contains(&format!("`{name}`")),
                "must name the ident: {err}"
            );
            assert!(err.contains("rename"), "must suggest a rename: {err}");
        }
    }

    /// A rename is the user's own word, so rejecting it must not suggest they write one.
    #[test]
    fn invalid_parameter_rename_is_rejected_against_the_literal() {
        let ident: Ident = parse_quote!(dry_run);
        let attrs = ParamAttrs {
            rename: Some(parse_quote!("dry-run")),
            is_fds: false,
        };
        let err = resolve_serialized_name(&ident, Some(&attrs), None)
            .unwrap_err()
            .to_string();

        assert!(err.contains("`dry-run`"), "must quote the bad name: {err}");
        assert!(!err.contains("rename"), "must not suggest a rename: {err}");
    }

    /// File descriptors travel out of band, so their parameter's name never reaches the wire.
    #[test]
    fn fds_parameter_name_is_not_checked() {
        let ident: Ident = parse_quote!(_fds);
        let attrs = ParamAttrs {
            rename: None,
            is_fds: true,
        };

        assert_eq!(
            resolve_serialized_name(&ident, Some(&attrs), Some(RenameAll::Kebab)).unwrap(),
            None
        );
    }

    /// A removed lifetime goes, along with the bounds that name it, and nothing else does.
    #[test]
    fn removed_lifetimes_go_with_the_bounds_that_name_them() {
        let generics: syn::Generics =
            parse_quote!(<'a: 'b + 'c, 'b: 'a, 'c, T: Clone + 'b, U: 'b, const N: usize>);
        let removed = HashSet::from([String::from("b")]);

        let params = without_removed_lifetimes(&generics.params, &removed);

        assert_eq!(
            params.to_token_stream().to_string(),
            quote::quote!('a: 'c, 'c, T: Clone, U, const N: usize).to_string()
        );
    }

    /// A predicate keeps what names no removed lifetime, such as the lifetimes that it declares
    /// itself, and loses the rest, or goes whole if what it bounds names one or no bound is left.
    #[test]
    fn predicates_lose_what_names_removed_lifetimes() {
        let removed = HashSet::from([String::from("b")]);
        let cases: [(WherePredicate, Option<WherePredicate>); 8] = [
            (
                parse_quote!(T: Clone + for<'de> Deserialize<'de> + 'static),
                Some(parse_quote!(T: Clone + for<'de> Deserialize<'de> + 'static)),
            ),
            (
                parse_quote!(for<'x> T: Trait<'x>),
                Some(parse_quote!(for<'x> T: Trait<'x>)),
            ),
            (
                parse_quote!(T: Clone + Trait<'b> + 'b),
                Some(parse_quote!(T: Clone)),
            ),
            (parse_quote!(T: 'b), None),
            (parse_quote!(&'b T: Debug), None),
            (parse_quote!('a: 'b + 'c), Some(parse_quote!('a: 'c))),
            (parse_quote!('a: 'b), None),
            (parse_quote!('b: 'a), None),
        ];

        for (predicate, expected) in cases {
            assert_eq!(
                predicate_without_removed_lifetimes(&predicate, &removed)
                    .map(|predicate| predicate.to_token_stream().to_string()),
                expected.map(|predicate| predicate.to_token_stream().to_string()),
                "{}",
                predicate.to_token_stream(),
            );
        }
    }
}
