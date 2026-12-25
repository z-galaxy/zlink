use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::TraitItemFn;

use super::{
    types::{ArgInfo, MethodAttrs},
    utils::error_span,
};
#[cfg(feature = "std")]
use crate::utils::convert_fds;

/// The arguments with which each method generated for a method of the trait hands its call to a
/// connection or to a chain: a reference to the call and, with the `std` feature, the file
/// descriptors to send along with it.
///
/// The parameters of the call go in a struct that is generic over the types of its fields, so it
/// doesn't depend on the generic parameters of the method, nor on their bounds. Only the expression
/// of the call has its types in scope, so the method can use any types of the same names.
pub(super) fn generate_call_args(
    method: &TraitItemFn,
    arg_infos: &[ArgInfo<'_>],
    method_path: &str,
    method_attrs: &MethodAttrs,
    crate_path: &TokenStream,
) -> TokenStream {
    // The file descriptors go along with the call rather than in it.
    let params: Vec<_> = arg_infos.iter().filter(|info| !info.is_fds).collect();
    let (params_struct, params) = if params.is_empty() {
        (quote! {}, quote! { None::<()> })
    } else {
        let types: Vec<_> = (0..params.len()).map(|i| format_ident!("T{i}")).collect();
        let fields = params.iter().zip(&types).map(|(info, ty)| info.field(ty));
        let names = params.iter().map(|info| info.name);

        (
            quote! {
                #[derive(::serde::Serialize, ::core::fmt::Debug)]
                struct Params<#(#types),*> {
                    #(#fields,)*
                }
            },
            quote! { Some(Params { #(#names),* }) },
        )
    };
    let flags = method_attrs.call_flags();
    let span = error_span(method);
    let call = quote_spanned! {span=>
        &{
            #params_struct

            #[derive(::serde::Serialize, ::core::fmt::Debug)]
            struct MethodCall<P> {
                method: &'static str,
                #[serde(skip_serializing_if = "Option::is_none")]
                parameters: Option<P>,
            }

            #crate_path::Call::new(MethodCall {
                method: #method_path,
                parameters: #params,
            })
            #flags
        }
    };

    #[cfg(feature = "std")]
    {
        let fds = match arg_infos.iter().find(|info| info.is_fds) {
            Some(ArgInfo { name, .. }) => convert_fds(quote! { #name }, crate_path),
            None => quote! { ::std::vec::Vec::new() },
        };

        quote! { #call, #fds }
    }
    #[cfg(not(feature = "std"))]
    call
}
