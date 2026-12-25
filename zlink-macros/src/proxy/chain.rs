use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Error, GenericParam, Generics, TraitItemFn};

use super::{
    types::{ArgInfo, MethodAttrs},
    utils::{parse_return_type, type_contains_lifetime},
};

/// Whether the proxy gets the methods that chain the call of `method`.
///
/// It gets none for a method that returns file descriptors, although the replies of a chain come
/// with theirs, nor for one that upgrades the connection, as the calls pipelined after a confirmed
/// upgrade would go unanswered. The replies of a chain can't borrow from the connection either, so
/// the reply and error types of a method, which a oneway one doesn't have, must be owned.
pub(super) fn can_chain(method: &TraitItemFn, method_attrs: &MethodAttrs) -> Result<bool, Error> {
    if method_attrs.return_fds || method_attrs.is_upgrade {
        return Ok(false);
    }
    if method_attrs.is_oneway {
        return Ok(true);
    }

    let (reply_type, error_type) =
        parse_return_type(&method.sig.output, method_attrs.is_streaming, false)?;

    Ok(!type_contains_lifetime(&reply_type)
        && !error_type.as_ref().is_some_and(type_contains_lifetime))
}

/// The method that starts a chain with the call of `method`: its declaration, for the trait of the
/// proxy, and its implementation.
pub(super) fn generate_chain_method(
    method: &TraitItemFn,
    arg_infos: &[ArgInfo<'_>],
    call_args: &TokenStream,
    crate_path: &TokenStream,
) -> (TokenStream, TokenStream) {
    // The name of a raw identifier, whose `r#` has no place after the `chain_`.
    let chain_method_name = format_ident!(
        "chain_{}",
        crate::naming::unraw(&method.sig.ident),
        span = method.sig.ident.span()
    );
    let generics = &method.sig.generics.params;
    let where_clause = &method.sig.generics.where_clause;
    let args = arg_infos.iter().map(ArgInfo::arg);
    let signature = quote! {
        fn #chain_method_name<'c, #generics>(
            &'c mut self,
            #(#args),*
        ) -> #crate_path::Result<
            #crate_path::connection::chain::Chain<'c, Self::Socket>
        >
        #where_clause
    };

    (
        quote! {
            /// Start a chain with this method call.
            #signature;
        },
        quote! {
            #signature
            {
                self.chain_call(#call_args)
            }
        },
    )
}

/// The method that adds the call of `method` to a chain: its declaration, for the extension trait
/// of the chains, and its implementation.
pub(super) fn generate_chain_extension_method(
    method: &TraitItemFn,
    trait_generics: &Generics,
    arg_infos: &[ArgInfo<'_>],
    call_args: &TokenStream,
    crate_path: &TokenStream,
) -> (TokenStream, TokenStream) {
    let method_name = &method.sig.ident;
    let generics = if arg_infos.is_empty() {
        // Without arguments, nothing would tell the types that the method is generic over.
        Generics::default()
    } else {
        // The arguments can name lifetimes of the proxy's trait, which the extension trait lacks.
        let mut generics = method.sig.generics.clone();
        let lifetimes = trait_generics.lifetimes().cloned();
        generics
            .params
            .extend(lifetimes.map(GenericParam::Lifetime));

        generics
    };
    let where_clause = &generics.where_clause;
    let args = arg_infos.iter().map(ArgInfo::arg);
    let doc = format!(
        "Add a `{}` call to this chain.",
        crate::naming::unraw(method_name)
    );
    let signature = quote! {
        fn #method_name #generics(
            self,
            #(#args,)*
        ) -> #crate_path::Result<
            #crate_path::connection::chain::Chain<'c, S>
        >
        #where_clause
    };

    (
        quote! {
            #[doc = #doc]
            #signature;
        },
        quote! {
            #signature
            {
                self.append(#call_args)
            }
        },
    )
}
