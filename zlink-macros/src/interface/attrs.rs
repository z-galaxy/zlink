//! Parsing of the arguments of the `interface` attribute macro.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{
    Error, ItemImpl, LitStr, Token,
    parse::{Parse, ParseStream, Parser},
};

/// Arguments parsed from the `#[interface(...)]` macro invocation.
pub(super) struct InterfaceAttrs {
    /// The name of the interface.
    pub interface: String,
    /// The crate path to use (defaults to `::zlink`).
    pub crate_path: TokenStream,
    /// Custom types for introspection.
    pub custom_types: Vec<syn::Type>,
}

impl InterfaceAttrs {
    /// Parse attributes from the macro attribute token stream.
    pub(super) fn parse(attr: &TokenStream, item_impl: &ItemImpl) -> Result<Self, Error> {
        let mut interface = None;
        let mut crate_path = None;
        let mut custom_types = Vec::new();

        if !attr.is_empty() {
            let metas = |input: ParseStream<'_>| -> syn::Result<()> {
                // The interface can be the first argument on its own: `#[interface("org.name")]`.
                if input.peek(LitStr) {
                    let value: LitStr = input.parse()?;
                    crate::naming::validate_interface(&value)?;
                    interface = Some(value.value());
                    if input.is_empty() {
                        return Ok(());
                    }
                    input.parse::<Token![,]>()?;
                }

                let rest: TokenStream = input.parse()?;
                syn::meta::parser(|meta| {
                    if meta.path.is_ident("crate") {
                        let value: LitStr = meta.value()?.parse()?;
                        let path_str = value.value();
                        crate_path = Some(syn::parse_str(&path_str)?);
                    } else if meta.path.is_ident("types") {
                        // Parse types = [Type1, Type2, ...]
                        meta.input.parse::<Token![=]>()?;
                        let content;
                        syn::bracketed!(content in meta.input);
                        let types = content.parse_terminated(syn::Type::parse, Token![,])?;
                        custom_types = types.into_iter().collect();
                    } else if meta.path.is_ident("interface") {
                        let value: LitStr = meta.value()?.parse()?;
                        crate::naming::validate_interface(&value)?;
                        interface = Some(value.value());
                    } else if ["vendor", "product", "version", "url"]
                        .iter()
                        .any(|name| meta.path.is_ident(name))
                    {
                        return Err(meta.error(
                            "the metadata of a service goes on the struct that derives `Service`, \
                             as `#[zlink(...)]`",
                        ));
                    } else {
                        return Err(meta.error("unsupported interface attribute"));
                    }
                    Ok(())
                })
                .parse2(rest)
            };

            metas.parse2(attr.clone()).map_err(|e| {
                Error::new_spanned(
                    item_impl,
                    format!(
                        "failed to parse interface attributes: {e}. Expected: \
                         #[interface(\"org.example.name\")], \
                         #[interface(interface = \"...\", types = [T1, T2], crate = \"path\")]"
                    ),
                )
            })?;
        }

        let Some(interface) = interface else {
            return Err(Error::new_spanned(
                item_impl,
                "the interface must be specified: #[zlink::interface(\"org.example.name\")]",
            ));
        };

        Ok(Self {
            interface,
            crate_path: crate_path.unwrap_or_else(|| quote! { ::zlink }),
            custom_types,
        })
    }
}
