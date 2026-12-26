use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::{Error, Type};

use super::{
    types::MethodAttrs,
    utils::{error_span, parse_return_type, type_contains_lifetime},
};

pub(super) fn generate_method_impl(
    method: &syn::TraitItemFn,
    call_args: &TokenStream,
    method_attrs: &MethodAttrs,
    crate_path: &TokenStream,
) -> Result<TokenStream, Error> {
    // Parse return type
    let (reply_type, error_type) = if method_attrs.is_oneway {
        // For oneway methods, we don't parse the return type - just use dummy values
        // since we don't use them in the generated code
        (syn::parse_quote!(()), None)
    } else {
        parse_return_type(
            &method.sig.output,
            method_attrs.is_streaming,
            method_attrs.return_fds,
        )?
    };

    // Streaming methods require owned return types (DeserializeOwned) because the internal buffer
    // may be reused between stream iterations.
    if method_attrs.is_streaming
        && (type_contains_lifetime(&reply_type)
            || error_type.as_ref().is_some_and(type_contains_lifetime))
    {
        return Err(Error::new_spanned(
            &method.sig.output,
            "streaming methods (`more`) require owned return types (no non-static lifetimes) \
             because the internal buffer may be reused between stream iterations",
        ));
    }

    // The parameters of the reply, in an inner `Result` for a method that can fail.
    let method_ok = |params| match error_type {
        Some(_) => quote!(Ok(#params)),
        None => params,
    };
    let out_params_extract = match &reply_type {
        Type::Tuple(tuple) if tuple.elems.is_empty() => {
            // Unit type ()
            let params = method_ok(quote!(()));
            quote!(Ok(#params))
        }
        _ => {
            let params = method_ok(quote!(params));
            quote!(match reply.into_parameters() {
                Some(params) => Ok(#params),
                None => Err(#crate_path::Error::MissingParameters),
            })
        }
    };

    // Generate return type and implementation based on method attributes
    let (return_type, implementation) = if method_attrs.is_oneway {
        generate_oneway_method(method, call_args, crate_path)
    } else if method_attrs.is_streaming {
        generate_streaming_method(
            call_args,
            &reply_type,
            error_type.as_ref(),
            out_params_extract,
            method_attrs.return_fds,
            crate_path,
        )
    } else {
        generate_regular_method(
            method,
            call_args,
            &reply_type,
            error_type.as_ref(),
            out_params_extract,
            method_attrs.return_fds,
            crate_path,
        )
    };

    // Generate the method implementation using the original signature but with new return type and
    // body
    let mut method_sig = method.sig.clone();
    method_sig.output = syn::parse2(quote! { -> #return_type })?;
    // The stream of a `more` method implements `Debug` even where the trait doesn't declare it,
    // which callers on a `Connection` can rely on, so the method refines the trait's on purpose.
    let allow_refining = method_attrs
        .is_streaming
        .then(|| quote! { #[allow(refining_impl_trait)] });

    Ok(quote! {
        #allow_refining
        #method_sig
        {
            #implementation
        }
    })
}

fn generate_oneway_method(
    method: &syn::TraitItemFn,
    call_args: &TokenStream,
    crate_path: &TokenStream,
) -> (TokenStream, TokenStream) {
    let return_type = quote! {
        #crate_path::Result<()>
    };
    let span = error_span(method);
    let implementation = quote_spanned! {span=>
        self.send_call(#call_args).await?;
        Ok(())
    };

    (return_type, implementation)
}

fn generate_streaming_method(
    call_args: &TokenStream,
    reply_type: &Type,
    error_type: Option<&Type>,
    out_params_extract: TokenStream,
    return_fds: bool,
    crate_path: &TokenStream,
) -> (TokenStream, TokenStream) {
    let (method_result, reply_error) = result_types(reply_type, error_type, crate_path);
    let reply_params = reply_params_type(reply_type, crate_path);
    let return_type = if return_fds {
        quote! {
            #crate_path::Result<
                impl #crate_path::futures_util::stream::Stream<
                    Item = #crate_path::Result<(
                        #method_result,
                        ::std::vec::Vec<::std::os::fd::OwnedFd>,
                    )>
                > + ::core::fmt::Debug
            >
        }
    } else {
        quote! {
            #crate_path::Result<
                impl #crate_path::futures_util::stream::Stream<
                    Item = #crate_path::Result<#method_result>
                > + ::core::fmt::Debug
            >
        }
    };

    // The call is sent as a chain of one, so that its replies come in the stream that
    // `Chain::send` returns.
    let send_and_receive = quote! {
        let stream = self
            .chain_call(#call_args)?
            .send::<#reply_params, #reply_error>()
            .await?;
    };

    // The arm of an error reply. A method that cannot fail has none: its replies are received with
    // `Infallible` as the error type, which is uninhabited.
    #[cfg(feature = "std")]
    let err_arm = match error_type {
        Some(_) if return_fds => quote! { Ok((Err(error), fds)) => Ok((Err(error), fds)), },
        Some(_) => quote! { Ok((Err(error), _fds)) => Ok(Err(error)), },
        None => quote! {},
    };
    #[cfg(not(feature = "std"))]
    let err_arm = match error_type {
        Some(_) => quote! { Ok(Err(error)) => Ok(Err(error)), },
        None => quote! {},
    };

    #[cfg(feature = "std")]
    let map_stream = if return_fds {
        quote! {
            stream.map(|result| {
                match result {
                    Ok((Ok(reply), fds)) => {
                        #out_params_extract.map(|r| (r, fds))
                    }
                    #err_arm
                    Err(err) => Err(err),
                }
            })
        }
    } else {
        quote! {
            stream.map(|result| {
                match result {
                    Ok((Ok(reply), _fds)) => #out_params_extract,
                    #err_arm
                    Err(err) => Err(err),
                }
            })
        }
    };

    #[cfg(not(feature = "std"))]
    let map_stream = quote! {
        stream.map(|result| {
            match result {
                Ok(Ok(reply)) => #out_params_extract,
                #err_arm
                Err(err) => Err(err),
            }
        })
    };

    let implementation = quote! {
        #send_and_receive

        use #crate_path::futures_util::stream::{Stream, StreamExt};
        Ok(#map_stream)
    };
    (return_type, implementation)
}

fn generate_regular_method(
    method: &syn::TraitItemFn,
    call_args: &TokenStream,
    reply_type: &Type,
    error_type: Option<&Type>,
    out_params_extract: TokenStream,
    return_fds: bool,
    crate_path: &TokenStream,
) -> (TokenStream, TokenStream) {
    let (method_result, reply_error) = result_types(reply_type, error_type, crate_path);
    let reply_params = reply_params_type(reply_type, crate_path);
    // Generate return type - use FD types only if method returns FDs
    let return_type = if return_fds {
        quote! {
            #crate_path::Result<(#method_result, ::std::vec::Vec<::std::os::fd::OwnedFd>)>
        }
    } else {
        quote! {
            #crate_path::Result<#method_result>
        }
    };

    #[cfg(feature = "std")]
    let (receive_result, ok_arm, err_result) = if return_fds {
        // Method returns FDs - must receive FDs from API
        (
            quote! { let (result, fds) = },
            quote! { #out_params_extract.map(|r| (r, fds)) },
            quote! { Ok((Err(error), fds)) },
        )
    } else {
        // Method doesn't return FDs - ignore any returned FDs
        (
            quote! { let (result, _fds) = },
            quote! { #out_params_extract },
            quote! { Ok(Err(error)) },
        )
    };

    #[cfg(not(feature = "std"))]
    let (receive_result, ok_arm, err_result) = (
        quote! { let result = },
        quote! { #out_params_extract },
        quote! { Ok(Err(error)) },
    );

    // The arm of an error reply. A method that cannot fail has none: its reply is received with
    // `Infallible` as the error type, which is uninhabited.
    let err_arm = error_type.map(|_| quote! { Err(error) => #err_result, });

    let span = error_span(method);
    let call_method = quote_spanned! {span=>
        self.call_method::<_, #reply_params, #reply_error>(#call_args)
    };

    let implementation = quote! {
        #receive_result #call_method.await?;
        match result {
            Ok(reply) => #ok_arm,
            #err_arm
        }
    };

    (return_type, implementation)
}

/// The type of the result of a call as the method returns it, and the error type to receive the
/// reply with: `Infallible` for a method that cannot fail, whose result is its reply type alone, so
/// that any error reply to it is returned as the outer error.
fn result_types(
    reply_type: &Type,
    error_type: Option<&Type>,
    crate_path: &TokenStream,
) -> (TokenStream, TokenStream) {
    match error_type {
        Some(error_type) => (
            quote! { ::core::result::Result<#reply_type, #error_type> },
            quote! { #error_type },
        ),
        None => (
            quote! { #reply_type },
            quote! { #crate_path::reply::Infallible },
        ),
    }
}

/// The type to receive the parameters of a reply as: the reply type, but for `()`, which can't be
/// deserialized from the empty object that services can send as the parameters of a reply that has
/// none, and so is received as `NoParameters`.
fn reply_params_type(reply_type: &Type, crate_path: &TokenStream) -> TokenStream {
    match reply_type {
        Type::Tuple(tuple) if tuple.elems.is_empty() => quote! { #crate_path::reply::NoParameters },
        _ => quote! { #reply_type },
    }
}
