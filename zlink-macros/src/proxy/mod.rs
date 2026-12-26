use proc_macro2::TokenStream;
use quote::quote;
use std::collections::HashMap;
use syn::{Error, FnArg, ItemTrait, Lit, Pat, TraitItem, parse::Parser, parse2};

mod call;
mod chain;
mod method_impl;
mod types;
mod utils;

use call::generate_call_args;
use chain::{can_chain, generate_chain_extension_method, generate_chain_method};
use method_impl::generate_method_impl;
use types::{ArgInfo, MethodAttrs};
use utils::{ParamAttrs, build_combined_where_clause, extract_param_attrs, resolve_method_path};

pub(crate) fn proxy(attr: TokenStream, input: TokenStream) -> TokenStream {
    match proxy_impl(attr, input) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error(),
    }
}

fn proxy_impl(attr: TokenStream, input: TokenStream) -> Result<TokenStream, Error> {
    let mut trait_def = parse2::<ItemTrait>(input)?;

    // Parse the interface name, crate path, chain name, and rename_all from the attribute
    let (interface_name, crate_path, chain_name, rename_all) =
        parse_proxy_attributes(&attr, &trait_def)?;

    // Validate trait definition
    validate_trait(&trait_def)?;

    // Generate implementations for each method
    let mut methods = Vec::new();
    let mut chain_method_traits = Vec::new();
    let mut chain_method_impls = Vec::new();
    let mut chain_extension_methods = Vec::new();
    let mut chain_extension_impls = Vec::new();

    // Process methods first before we need trait_def references
    for item in &mut trait_def.items {
        if let TraitItem::Fn(method) = item {
            // Extract attributes once to avoid multiple mutable borrows
            let method_attrs = MethodAttrs::extract(&mut method.attrs)?;

            // The method's wire name is resolved and checked here, not while extracting the
            // attributes, as it needs the name of the interface, and the ident of a method without
            // a `rename`.
            let method_path = resolve_method_path(
                &interface_name,
                &method.sig.ident,
                method_attrs.rename.as_ref(),
            )?;

            // Extract parameter attributes once for all parameters
            let mut param_attrs_map: HashMap<String, ParamAttrs> = HashMap::new();
            for arg in method.sig.inputs.iter_mut().skip(1) {
                // Skip &mut self
                if let FnArg::Typed(pat_type) = arg
                    && let Pat::Ident(pat_ident) = &*pat_type.pat
                {
                    let param_name = pat_ident.ident.to_string();
                    let attrs = extract_param_attrs(&mut pat_type.attrs)?;
                    param_attrs_map.insert(param_name, attrs);
                }
            }

            // The arguments, which all the methods generated for this one take, and the call that
            // all of them make.
            let arg_infos = ArgInfo::extract(method, &param_attrs_map, rename_all)?;
            validate_method(method, &arg_infos, &method_attrs)?;
            let call_args =
                generate_call_args(method, &arg_infos, &method_path, &method_attrs, &crate_path);

            // Generate regular method implementation
            let method_impl = generate_method_impl(method, &call_args, &method_attrs, &crate_path)?;
            methods.push(method_impl);

            if !can_chain(method, &method_attrs)? {
                continue;
            }

            // Generate chain method
            let (chain_trait, chain_impl) =
                generate_chain_method(method, &arg_infos, &call_args, &crate_path);
            chain_method_traits.push(chain_trait);
            chain_method_impls.push(chain_impl);

            // Generate chain extension method, which streaming methods don't have.
            if !method_attrs.is_streaming {
                let (extension_method, extension_impl) = generate_chain_extension_method(
                    method,
                    &trait_def.generics,
                    &arg_infos,
                    &call_args,
                    &crate_path,
                );
                chain_extension_methods.push(extension_method);
                chain_extension_impls.push(extension_impl);
            }
        }
    }

    // Build the output components
    let trait_output = build_trait_output(&mut trait_def, &chain_method_traits, &crate_path)?;
    let impl_output = build_impl_output(
        &trait_def.ident,
        &trait_def.generics,
        &trait_def.generics.where_clause,
        &methods,
        &chain_method_impls,
        &crate_path,
    );
    let chain_extension_trait_output = build_chain_extension_trait(
        &trait_def.ident,
        &chain_extension_methods,
        &chain_extension_impls,
        &crate_path,
        chain_name,
    );

    Ok(quote! {
        #trait_output
        #impl_output
        #chain_extension_trait_output
    })
}

fn parse_proxy_attributes(
    attr: &TokenStream,
    trait_def: &ItemTrait,
) -> Result<
    (
        String,
        TokenStream,
        Option<syn::Ident>,
        Option<crate::naming::RenameAll>,
    ),
    Error,
> {
    if attr.is_empty() {
        return Err(Error::new_spanned(
            trait_def,
            "proxy macro requires interface name, e.g. #[proxy(\"org.example.Interface\")] \
             or #[proxy(interface = \"org.example.Interface\")]",
        ));
    }

    // Try parsing as a simple string literal first (backward compatibility)
    if let Ok(Lit::Str(lit_str)) = parse2::<Lit>(attr.clone()) {
        crate::naming::validate_interface(&lit_str)?;

        return Ok((lit_str.value(), quote! { ::zlink }, None, None));
    }

    // Parse as name-value pairs
    let mut interface_name = None;
    let mut crate_path = None;
    let mut chain_name = None;
    let mut rename_all = None;

    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("interface") {
            let value: syn::LitStr = meta.value()?.parse()?;
            crate::naming::validate_interface(&value)?;
            interface_name = Some(value.value());
        } else if meta.path.is_ident("crate") {
            let value: syn::LitStr = meta.value()?.parse()?;
            let path_str = value.value();
            crate_path = Some(syn::parse_str(&path_str)?);
        } else if meta.path.is_ident("chain_name") {
            let value: syn::LitStr = meta.value()?.parse()?;
            chain_name = Some(syn::Ident::new(&value.value(), value.span()));
        } else if meta.path.is_ident("rename_all_arguments") {
            let value: syn::LitStr = meta.value()?.parse()?;
            rename_all = Some(crate::naming::RenameAll::parse(&value)?);
        } else {
            return Err(meta.error("unsupported attribute"));
        }
        Ok(())
    });

    parser.parse2(attr.clone())?;

    let interface_name = interface_name.ok_or_else(|| {
        Error::new_spanned(
            trait_def,
            "proxy macro requires 'interface' parameter, \
             e.g. #[proxy(interface = \"org.example.Interface\")]",
        )
    })?;

    let crate_path = crate_path.unwrap_or_else(|| quote! { ::zlink });

    Ok((interface_name, crate_path, chain_name, rename_all))
}

fn validate_trait(trait_def: &ItemTrait) -> Result<(), Error> {
    if !trait_def.items.is_empty()
        && trait_def
            .items
            .iter()
            .any(|item| !matches!(item, TraitItem::Fn(_)))
    {
        return Err(Error::new_spanned(
            trait_def,
            "proxy macro only supports traits with method definitions",
        ));
    }
    Ok(())
}

/// Check that the attributes of `method` and those of its parameters go together.
fn validate_method(
    method: &syn::TraitItemFn,
    arg_infos: &[ArgInfo<'_>],
    method_attrs: &MethodAttrs,
) -> Result<(), Error> {
    // Check for incompatible attributes
    if method_attrs.is_streaming && method_attrs.is_oneway {
        return Err(Error::new_spanned(
            &method.sig,
            "method cannot be both streaming (`more`) and oneway (`oneway`)",
        ));
    }
    if method_attrs.is_oneway && method_attrs.return_fds {
        return Err(Error::new_spanned(
            &method.sig,
            "method cannot be both oneway (`oneway`) and return file descriptors (`return_fds`)",
        ));
    }
    if method_attrs.is_upgrade && method_attrs.is_streaming {
        return Err(Error::new_spanned(
            &method.sig,
            "method cannot be both upgrade (`upgrade`) and streaming (`more`)",
        ));
    }
    if method_attrs.is_upgrade && method_attrs.is_oneway {
        return Err(Error::new_spanned(
            &method.sig,
            "method cannot be both upgrade (`upgrade`) and oneway (`oneway`)",
        ));
    }

    // Validate FD parameters
    let num_fds_params = arg_infos.iter().filter(|info| info.is_fds).count();
    if num_fds_params > 1 {
        return Err(Error::new_spanned(
            &method.sig,
            "method can have at most one parameter marked with #[zlink(fds)]",
        ));
    }

    // Validate that FD attributes require the `std` feature
    #[cfg(not(feature = "std"))]
    {
        if num_fds_params > 0 || method_attrs.return_fds {
            return Err(Error::new_spanned(
                &method.sig,
                "FD-related attributes (`#[zlink(fds)]` and `#[zlink(return_fds)]`) require the `std` feature to be enabled.",
            ));
        }
    }

    Ok(())
}

fn build_trait_output(
    trait_def: &mut ItemTrait,
    chain_method_traits: &[TokenStream],
    crate_path: &TokenStream,
) -> Result<TokenStream, Error> {
    // Add the Socket associated type to the trait
    trait_def.items.push(syn::parse2(quote! {
        /// The socket type used for the connection.
        type Socket: #crate_path::connection::socket::Socket;
    })?);

    // Add chain method signatures to the trait definition
    for chain_trait in chain_method_traits {
        trait_def.items.push(syn::parse2(chain_trait.clone())?);
    }

    Ok(quote! {
        #[allow(async_fn_in_trait)]
        #trait_def
    })
}

fn build_impl_output(
    trait_name: &syn::Ident,
    generics: &syn::Generics,
    where_clause: &Option<syn::WhereClause>,
    methods: &[TokenStream],
    chain_method_impls: &[TokenStream],
    crate_path: &TokenStream,
) -> TokenStream {
    // Build impl generics combining trait generics with socket generic
    let mut impl_generics = generics.clone();
    impl_generics.params.push(syn::parse_quote!(S));

    // Create trait generics without bounds for impl line
    let mut trait_generics_no_bounds = generics.clone();
    for param in &mut trait_generics_no_bounds.params {
        if let syn::GenericParam::Type(type_param) = param {
            type_param.bounds.clear();
        }
    }

    // Build where clause combining existing constraints with socket constraint and trait bounds
    let combined_where_clause = Some(build_combined_where_clause(
        where_clause.clone(),
        syn::parse_quote!(S: #crate_path::connection::socket::Socket),
        generics,
    ));

    quote! {
        impl #impl_generics #trait_name #trait_generics_no_bounds for #crate_path::Connection<S>
        #combined_where_clause
        {
            type Socket = S;

            #(#methods)*
            #(#chain_method_impls)*
        }
    }
}

fn build_chain_extension_trait(
    trait_name: &syn::Ident,
    chain_extension_methods: &[TokenStream],
    chain_extension_impls: &[TokenStream],
    crate_path: &TokenStream,
    custom_chain_name: Option<syn::Ident>,
) -> TokenStream {
    // Skip generating chain trait if there are no methods and no custom name.
    // When a custom name is specified, always generate the trait for API consistency.
    if chain_extension_methods.is_empty() && custom_chain_name.is_none() {
        return quote! {};
    }

    let chain_trait_name = custom_chain_name
        .unwrap_or_else(|| syn::Ident::new(&format!("{trait_name}Chain"), trait_name.span()));

    quote! {
        /// Extension trait for adding proxy calls to any chain.
        ///
        /// This trait provides methods to add proxy calls to a chain of method calls.
        pub trait #chain_trait_name<'c, S>
        where
            S: #crate_path::connection::socket::Socket,
        {
            #(#chain_extension_methods)*
        }

        impl<'c, S> #chain_trait_name<'c, S>
            for #crate_path::connection::chain::Chain<'c, S>
        where
            S: #crate_path::connection::socket::Socket,
        {
            #(#chain_extension_impls)*
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    #[test]
    fn upgrade_cannot_be_combined_with_more_or_oneway() {
        for (attrs, conflict) in [
            (
                "upgrade, more",
                "upgrade (`upgrade`) and streaming (`more`)",
            ),
            (
                "upgrade, oneway",
                "upgrade (`upgrade`) and oneway (`oneway`)",
            ),
        ] {
            let attrs: TokenStream = attrs.parse().unwrap();
            let err = expand(quote! {
                trait Probe {
                    #[zlink(#attrs)]
                    async fn probe(&mut self) -> zlink::Result<Result<(), Error>>;
                }
            })
            .unwrap_err()
            .to_string();

            assert!(err.contains(conflict), "unexpected error: {err}");
        }
    }

    #[test]
    fn upgrade_methods_have_no_chain_variants() {
        let regular = expand(quote! {
            trait Probe {
                async fn probe(&mut self) -> zlink::Result<Result<(), Error>>;
            }
        })
        .unwrap()
        .to_string();
        assert!(regular.contains("chain_probe") && regular.contains("ProbeChain"));

        let upgrade = expand(quote! {
            trait Probe {
                #[zlink(upgrade)]
                async fn probe(&mut self) -> zlink::Result<Result<(), Error>>;
            }
        })
        .unwrap()
        .to_string();
        assert!(!upgrade.to_lowercase().contains("chain"));
    }

    #[test]
    fn methods_that_cannot_fail_return_their_reply_type_alone() {
        let output = expand(quote! {
            trait Probe {
                async fn probe(&mut self) -> zlink::Result<Reply>;
            }
        })
        .unwrap()
        .to_string();
        assert!(output.contains("Infallible"), "unexpected output: {output}");

        for (attrs, output, error) in [
            // The inner `Result` of a method that can fail, missing its outer one.
            (
                quote!(),
                quote!(Result<Reply, Error>),
                "Result<ReplyType> for a method that cannot fail",
            ),
            // An alias with an error type of its own.
            (
                quote!(),
                quote!(zlink::Result<std::io::Result<Reply>>),
                "expected inner Result<ReplyType, ErrorType>",
            ),
            // The reply and the FDs of a method that returns FDs, without the attribute.
            (
                quote!(),
                quote!(zlink::Result<(Reply, Vec<OwnedFd>)>),
                "`#[zlink(return_fds)]`",
            ),
            (
                quote!(),
                quote!(zlink::Result<(Result<Reply, Error>, Vec<OwnedFd>)>),
                "`#[zlink(return_fds)]`",
            ),
            // The reply and the FDs as the reply type of a method that can fail, in the invisible
            // group that a `macro_rules` macro puts around a type that it passes on.
            (
                quote!(),
                {
                    let reply = grouped(quote!((Reply, Vec<OwnedFd>)));
                    quote!(zlink::Result<Result<#reply, Error>>)
                },
                "`#[zlink(return_fds)]`",
            ),
            // The same with the FDs, or their type, in such a group.
            (
                quote!(),
                {
                    let fds = grouped(quote!(Vec<OwnedFd>));
                    quote!(zlink::Result<(Reply, #fds)>)
                },
                "`#[zlink(return_fds)]`",
            ),
            (
                quote!(),
                {
                    let fd = grouped(quote!(OwnedFd));
                    quote!(zlink::Result<(Reply, Vec<#fd>)>)
                },
                "`#[zlink(return_fds)]`",
            ),
            // The error type of a method that returns FDs, on the `Result` around its reply and
            // FDs.
            (
                quote!(#[zlink(return_fds)]),
                quote!(Result<(Reply, Vec<OwnedFd>), Error>),
                "Result<(ReplyType, Vec<OwnedFd>)> for a method that cannot fail",
            ),
            (
                quote!(#[zlink(more, return_fds)]),
                quote!(zlink::Result<impl Stream<Item = Result<(Reply, Vec<OwnedFd>), Error>>>),
                "Result<(ReplyType, Vec<OwnedFd>)> for a method that cannot fail",
            ),
            // The stream of the replies of a method that streams them, without the attribute.
            (
                quote!(),
                quote!(zlink::Result<impl Stream<Item = zlink::Result<Reply>>>),
                "`#[zlink(more)]`",
            ),
            (
                quote!(),
                quote!(zlink::Result<impl Stream<Item = zlink::Result<Result<Reply, Error>>>>),
                "`#[zlink(more)]`",
            ),
            // Any other `impl Trait` type as a reply type.
            (
                quote!(#[zlink(more)]),
                quote!(zlink::Result<impl Stream<Item = zlink::Result<impl Iterator<Item = u8>>>>),
                "a reply type can't be an `impl Trait` type",
            ),
            (
                quote!(),
                quote!(zlink::Result<Result<impl Iterator<Item = u8>, Error>>),
                "a reply type can't be an `impl Trait` type",
            ),
        ] {
            let err = expand(quote! {
                trait Probe {
                    #attrs
                    async fn probe(&mut self) -> #output;
                }
            })
            .unwrap_err()
            .to_string();

            assert!(err.contains(error), "unexpected error: {err}");
        }
    }

    #[test]
    fn attribute_errors_are_reported() {
        for (method, error) in [
            // A mistake in one key mustn't drop the others, such as `oneway`.
            (
                quote! {
                    #[zlink(oneway, name = "Refresh")]
                    async fn refresh(&mut self) -> zlink::Result<()>;
                },
                "unknown zlink attribute",
            ),
            (
                quote! {
                    #[zlink(rename = "Refresh", unknown)]
                    async fn refresh(&mut self) -> zlink::Result<Result<(), Error>>;
                },
                "unknown zlink attribute",
            ),
            (
                quote! {
                    #[zlink(oneway, oneway)]
                    async fn refresh(&mut self) -> zlink::Result<()>;
                },
                "duplicate `oneway` attribute",
            ),
            (
                quote! {
                    #[zlink(rename = "Refresh", rename = "Reload")]
                    async fn refresh(&mut self) -> zlink::Result<Result<(), Error>>;
                },
                "duplicate `rename` attribute",
            ),
            // The arguments of several attributes are taken together.
            (
                quote! {
                    #[zlink(oneway)]
                    #[zlink(rename = "Refresh", oneway)]
                    async fn refresh(&mut self) -> zlink::Result<()>;
                },
                "duplicate `oneway` attribute",
            ),
            (
                quote! {
                    #[zlink = "Refresh"]
                    async fn refresh(&mut self) -> zlink::Result<Result<(), Error>>;
                },
                "expected `#[zlink(...)]`",
            ),
            (
                quote! {
                    #[zlink(oneway, "Refresh")]
                    async fn refresh(&mut self) -> zlink::Result<()>;
                },
                "expected identifier",
            ),
            (
                quote! {
                    async fn refresh(
                        &mut self,
                        #[zlink(rename = "id", unknown)] id: u32,
                    ) -> zlink::Result<Result<(), Error>>;
                },
                "unknown zlink attribute on parameter",
            ),
        ] {
            let err = expand(quote! {
                trait Probe {
                    #method
                }
            })
            .unwrap_err()
            .to_string();

            assert!(err.contains(error), "unexpected error: {err}");
        }
    }

    #[test]
    fn several_attributes_are_taken_together() {
        let output = expand(quote! {
            trait Probe {
                #[zlink(rename = "Reload")]
                #[zlink()]
                #[zlink(oneway)]
                async fn refresh(
                    &mut self,
                    #[zlink(rename = "objectId")]
                    #[zlink()]
                    id: u32,
                ) -> zlink::Result<()>;
            }
        })
        .unwrap()
        .to_string();

        for expected in [
            r#""org.example.probe.Reload""#,
            "set_oneway (true)",
            r#"rename = "objectId""#,
        ] {
            assert!(
                output.contains(expected),
                "no `{expected}` in output: {output}"
            );
        }
        assert!(
            !output.contains("# [zlink"),
            "a `zlink` attribute is left in output: {output}"
        );
    }

    #[test]
    fn renames_from_a_macro_are_taken() {
        // A `macro_rules` macro passes a literal on in an invisible group, which stays around the
        // value of a `rename` where more follows it in the attribute.
        let method = grouped(quote!("Reload"));
        let param = grouped(quote!("objectId"));
        let output = expand(quote! {
            trait Probe {
                #[zlink(rename = #method, oneway)]
                async fn refresh(
                    &mut self,
                    #[zlink(rename = #param,)] id: u32,
                ) -> zlink::Result<()>;
            }
        })
        .unwrap()
        .to_string();

        for expected in [
            r#""org.example.probe.Reload""#,
            "set_oneway (true)",
            r#"rename = "objectId""#,
        ] {
            assert!(
                output.contains(expected),
                "no `{expected}` in output: {output}"
            );
        }
    }

    #[test]
    fn return_types_from_a_macro_are_taken() {
        // A `macro_rules` macro passes a type on in an invisible group, and can pass on the whole
        // of a return type or any part of it.
        for (return_fds, inner, fallible) in [
            (false, quote!(Result<Reply, Error>), true),
            (true, quote!((Result<Reply, Error>, Vec<OwnedFd>)), true),
            // Those of methods that cannot fail.
            (false, quote!(Reply), false),
            (true, quote!((Reply, Vec<OwnedFd>)), false),
        ] {
            let result = quote!(zlink::Result<#inner>);
            let stream = quote!(impl Stream<Item = #result>);
            let streaming_result = quote!(zlink::Result<#stream>);
            let grouped_inner = grouped(inner.clone());
            let grouped_result = grouped(result.clone());
            let grouped_future = grouped(quote!(impl Future<Output = #result>));
            let grouped_stream = grouped(stream);
            let grouped_streaming_result = grouped(streaming_result);
            for (is_streaming, output) in [
                (false, quote!(#grouped_result)),
                (false, quote!(zlink::Result<#grouped_inner>)),
                (false, quote!(impl Future<Output = #grouped_result>)),
                (false, quote!(#grouped_future)),
                (true, quote!(#grouped_streaming_result)),
                (true, quote!(zlink::Result<#grouped_stream>)),
                (
                    true,
                    quote!(zlink::Result<impl Stream<Item = #grouped_result>>),
                ),
                (
                    true,
                    quote!(zlink::Result<impl Stream<Item = zlink::Result<#grouped_inner>>>),
                ),
                (
                    true,
                    quote!(impl Future<Output = #grouped_streaming_result>),
                ),
            ] {
                let (reply, error) =
                    utils::parse_return_type(&parse_quote!(-> #output), is_streaming, return_fds)
                        .unwrap();

                assert_eq!(reply, parse_quote!(Reply), "return type: {output}");
                let expected_error = fallible.then(|| parse_quote!(Error));
                assert_eq!(error, expected_error, "return type: {output}");
            }
        }
    }

    fn expand(input: TokenStream) -> Result<TokenStream, Error> {
        proxy_impl(quote!("org.example.probe"), input)
    }

    /// `tokens` in the invisible group that a `macro_rules` macro puts around a fragment that it
    /// passes on, such as a type or a literal.
    fn grouped(tokens: TokenStream) -> proc_macro2::Group {
        proc_macro2::Group::new(proc_macro2::Delimiter::None, tokens)
    }
}
