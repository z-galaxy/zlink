//! The enums that are generated for what the methods of an interface reply with.

use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, format_ident, quote};
use syn::Type;

use crate::utils::convert_type_lifetimes;

/// One of the enums that are generated for what the methods reply with. Each of its variants holds
/// one of the types that they reply with.
pub(super) struct ReplyEnum<'a> {
    pub name: Ident,
    /// The types, each once, and their tokens, by which they are told apart.
    types: Vec<(String, &'a Type)>,
}

impl<'a> ReplyEnum<'a> {
    pub(super) fn new<Types>(name: Ident, types: Types) -> Self
    where
        Types: Iterator<Item = &'a Type>,
    {
        let mut unique = Vec::<(String, &Type)>::new();
        for ty in types {
            let tokens = ty.to_token_stream().to_string();
            if unique.iter().all(|(other, _)| *other != tokens) {
                unique.push((tokens, ty));
            }
        }

        Self {
            name,
            types: unique,
        }
    }

    /// The path of the variant that holds `ty`, one of the types of the enum.
    pub(super) fn variant(&self, ty: &Type) -> TokenStream {
        let name = &self.name;
        let tokens = ty.to_token_stream().to_string();
        let index = self.types.iter().position(|(other, _)| *other == tokens);
        let variant = variant_name(index.expect("the enum holds the type"));

        quote! { #name::#variant }
    }

    /// Define the enum for the replies to calls, which can borrow from the service.
    ///
    /// It has one more variant, `variant`, which uses the `'__ser` lifetime, as the types might
    /// not.
    pub(super) fn define(&self, variant: TokenStream) -> TokenStream {
        let name = &self.name;
        let variants = self.types.iter().enumerate().map(|(index, (_, ty))| {
            let variant = variant_name(index);
            let ty = convert_type_lifetimes(ty, "'__ser");
            quote! { #variant(#ty) }
        });

        quote! {
            #[allow(private_interfaces)]
            #[derive(::core::fmt::Debug, ::serde::Serialize)]
            #[serde(untagged)]
            pub enum #name<'__ser> {
                #variant,
                #(#variants,)*
            }
        }
    }

    /// Define the enum for the items of streams, if there are any, which can't borrow from the
    /// service, as a stream outlives the call that it replies to.
    pub(super) fn define_for_streams(&self) -> Option<TokenStream> {
        if self.types.is_empty() {
            return None;
        }

        let name = &self.name;
        let variants = self.types.iter().enumerate().map(|(index, (_, ty))| {
            let variant = variant_name(index);
            quote! { #variant(#ty) }
        });

        Some(quote! {
            #[allow(private_interfaces)]
            #[derive(::core::fmt::Debug, ::serde::Serialize)]
            #[serde(untagged)]
            pub enum #name {
                #(#variants,)*
            }
        })
    }
}

/// The name of the variant of a [`ReplyEnum`] that holds the type at `index`.
fn variant_name(index: usize) -> Ident {
    format_ident!("Variant{}", index)
}
