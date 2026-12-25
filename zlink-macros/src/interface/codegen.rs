//! Code generation for the `interface` attribute macro.

use std::collections::HashSet;

use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, format_ident, quote};
use syn::{GenericParam, ItemImpl, Type};

use super::{
    attrs::InterfaceAttrs,
    method::{MethodInfo, StreamInfo},
    reply_enum::ReplyEnum,
    types::ParamInfo,
};
use crate::{
    naming,
    utils::{collect_fds, convert_type_lifetimes, ungrouped, without_fds},
};

/// Context for generating the `handle` method body.
struct HandleBodyContext<'a> {
    crate_path: &'a TokenStream,
    method_call_name: &'a Ident,
    replies: &'a ReplyEnum<'a>,
    errors: &'a ReplyEnum<'a>,
    stream_replies: &'a ReplyEnum<'a>,
    stream_errors: &'a ReplyEnum<'a>,
    /// The type of the items of the `ReplyStream`.
    stream_item_ty: &'a TokenStream,
    reply_stream_name: &'a Ident,
    /// Whether streaming methods require boxing (any uses `impl Trait`).
    needs_stream_boxing: bool,
}

/// Extract a simple type name from a Type for generating auxiliary type names.
fn extract_type_name(ty: &Type) -> Option<String> {
    match ungrouped(ty) {
        Type::Path(type_path) => type_path
            .path
            .segments
            .last()
            .map(|seg| seg.ident.to_string()),
        _ => None,
    }
}

/// Generate the implementation of the `Interface` trait, and the types that it uses.
///
/// The service that an interface is part of is a struct that derives `Service`.
pub(super) fn generate_trait_impl(
    item_impl: &ItemImpl,
    methods_info: &[MethodInfo],
    interface_attrs: &InterfaceAttrs,
    impl_comments: &[String],
) -> TokenStream {
    let crate_path = &interface_attrs.crate_path;
    let self_ty = &item_impl.self_ty;

    // Extract the type name for generating auxiliary type names.
    // All generated types use `__` prefix to indicate they are internal implementation details.
    let type_name = extract_type_name(self_ty).unwrap_or_else(|| "Interface".to_string());
    let method_call_name = format_ident!("__{}MethodCall", type_name);
    let reply_stream_name = format_ident!("__{}ReplyStream", type_name);
    // Type name case is preserved (not uppercased) so that types differing only in case
    // (e.g. `FooBar` and `Foobar`) don't collide on the same generated constant.
    let description_name = format_ident!("__{}_INTERFACE", type_name);

    // The state that the methods borrow from the service the interface is part of, if any: the `T`
    // of the first `&T` or `&mut T` state parameter. If other methods spell another type, the
    // compiler reports the mismatch when they're passed the state.
    let state_ty = methods_info
        .iter()
        .find_map(|m| m.state_param()?.state_reference())
        .map(|reference| &*reference.elem);

    // Generate the MethodCall enum.
    let method_call_enum = generate_method_call_enum(
        methods_info,
        &method_call_name,
        &interface_attrs.interface,
        crate_path,
    );

    // Generate the enums of what the methods reply with.
    let replies = ReplyEnum::new(
        format_ident!("__{}ReplyParams", type_name),
        methods_info.iter().filter_map(|m| m.return_type.as_ref()),
    );
    let reply_params_name = &replies.name;
    // The lifetime of the enum must be used even if no type does.
    let reply_params_enum = replies.define(quote! {
        __Unused(::core::marker::PhantomData<&'__ser ()>)
    });
    let errors = ReplyEnum::new(
        format_ident!("__{}ReplyError", type_name),
        methods_info.iter().filter_map(|m| m.error_type.as_ref()),
    );
    let reply_error_name = &errors.name;
    // The calls that the interface can't handle are refused with the errors of
    // `org.varlink.service`.
    let reply_error_enum = errors.define(quote! {
        VarlinkService(#crate_path::varlink_service::Error<'__ser>)
    });

    // Generate the constant of the interface description.
    let interface_description = generate_interface_description(
        methods_info,
        interface_attrs,
        &description_name,
        impl_comments,
    );

    // Generate the enums of what the streams of replies yield, if any method returns one. Without
    // errors, their type is `Infallible`, so that the `Err` of an item can't be.
    let streams: Vec<_> = methods_info
        .iter()
        .filter_map(|m| m.stream.as_ref())
        .collect();
    let stream_replies = ReplyEnum::new(
        format_ident!("__{}ReplyStreamParams", type_name),
        streams.iter().map(|s| &s.item_type),
    );
    let stream_errors = ReplyEnum::new(
        format_ident!("__{}ReplyStreamError", type_name),
        streams.iter().filter_map(|s| s.error_type.as_ref()),
    );
    let reply_stream_params_enum = stream_replies.define_for_streams();
    let reply_stream_params_type = match reply_stream_params_enum {
        Some(_) => stream_replies.name.to_token_stream(),
        None => quote! { () },
    };
    let reply_stream_error_enum = stream_errors.define_for_streams();
    let reply_stream_error_type = match reply_stream_error_enum {
        Some(_) => stream_errors.name.to_token_stream(),
        None => quote! { #crate_path::service::Infallible },
    };
    let stream_item_ty = quote! {
        #crate_path::service::ReplyStreamItem<#reply_stream_params_type, #reply_stream_error_type>
    };

    // Generate the `handle` method body.
    let handle_body_ctx = HandleBodyContext {
        crate_path,
        method_call_name: &method_call_name,
        replies: &replies,
        errors: &errors,
        stream_replies: &stream_replies,
        stream_errors: &stream_errors,
        stream_item_ty: &stream_item_ty,
        reply_stream_name: &reply_stream_name,
        needs_stream_boxing: streams.iter().any(|s| s.is_impl_trait()),
    };
    let methods_match = generate_methods_match(methods_info, &handle_body_ctx);

    // Extract socket type parameter: use user-provided first type param, or default to __ZlinkSock.
    let (socket_ty, mut generics, user_where_clause) = item_impl
        .generics
        .params
        .iter()
        .find_map(|p| match p {
            GenericParam::Type(ty) => Some((
                ty.ident.clone(),
                item_impl.generics.clone(),
                item_impl.generics.where_clause.clone(),
            )),
            _ => None,
        })
        .unwrap_or_else(|| {
            let default_ident: Ident = format_ident!("__ZlinkSock");
            let mut generics = syn::Generics::default();
            generics
                .params
                .push(GenericParam::Type(syn::TypeParam::from(
                    default_ident.clone(),
                )));
            (default_ident, generics, None)
        });

    // The state that the upgrade methods return along with their replies. They all return the same
    // type, which the server takes the upgraded connections over with. Without upgrade methods,
    // `handle` refuses all the requests to upgrade a connection, so there's nothing to take over.
    let upgrade_state = methods_info.iter().find_map(|m| m.upgrade_state.as_ref());
    let upgrade_type = match upgrade_state {
        Some(state) => quote! { #state },
        None => quote! { () },
    };
    // The state might take the connections over for some of the sockets only.
    let upgrade_predicate =
        upgrade_state.map(|state| quote! { #state: #crate_path::service::TakeOver<#socket_ty>, });

    // Build the where clause: always add Socket bound, then the one of the state, then user's
    // additional predicates.
    let user_predicates = user_where_clause.map(|w| w.predicates).unwrap_or_default();
    let where_clause = quote! {
        where
            #socket_ty: #crate_path::connection::Socket,
            #upgrade_predicate
            #user_predicates
    };

    // Generate the type of the streams of replies.
    let (reply_stream_type, reply_stream_enum) = if streams.is_empty() {
        let ty = quote! { #crate_path::futures_util::stream::Empty<#stream_item_ty> };

        (ty, None)
    } else if handle_body_ctx.needs_stream_boxing {
        let ty = quote! {
            ::std::boxed::Box<
                dyn #crate_path::futures_util::Stream<Item = #stream_item_ty>
                    + ::core::marker::Unpin
            >
        };

        (ty, None)
    } else {
        let reply_stream_enum = generate_reply_stream_enum(methods_info, &handle_body_ctx);

        (quote! { #reply_stream_name }, Some(reply_stream_enum))
    };

    // Generate the FDs parameter for the handle method (std only).
    #[cfg(feature = "std")]
    let handle_fds_param = quote! { __zlink_fds: ::std::vec::Vec<::std::os::fd::OwnedFd>, };
    #[cfg(not(feature = "std"))]
    let handle_fds_param = quote! {};
    // The calls come with file descriptors only if a method takes them (std only).
    #[cfg(feature = "std")]
    let receives_fds = methods_info
        .iter()
        .any(MethodInfo::has_fds_param)
        .then(|| quote! { const RECEIVES_FDS: bool = true; });
    #[cfg(not(feature = "std"))]
    let receives_fds: Option<TokenStream> = None;

    // Suppress the unused warning of the peer info where no method uses it.
    let peer_info_suppression = if methods_info.iter().any(|m| m.has_peer_info_param()) {
        quote! {}
    } else {
        quote! { let _ = __zlink_peer_info; }
    };

    // An interface that needs no state fits into a service with any state.
    let state_ty = match state_ty {
        Some(state_ty) => quote! { #state_ty },
        None => {
            let state_param = format_ident!("__ZlinkState");
            generics
                .params
                .push(GenericParam::Type(syn::TypeParam::from(
                    state_param.clone(),
                )));
            quote! { #state_param }
        }
    };

    quote! {
        #interface_description

        #method_call_enum

        #reply_params_enum

        #reply_stream_params_enum

        #reply_stream_error_enum

        #reply_stream_enum

        #reply_error_enum

        impl #generics #crate_path::service::Interface<#socket_ty, #state_ty> for #self_ty
        #where_clause
        {
            const DESCRIPTION: &'static #crate_path::idl::Interface<'static> = #description_name;

            type MethodCall<'de> = #method_call_name<'de>;
            type ReplyParams<'ser> = #reply_params_name<'ser>
            where
                Self: 'ser,
                #state_ty: 'ser;
            type ReplyStream = #reply_stream_type;
            type ReplyStreamParams = #reply_stream_params_type;
            type ReplyStreamError = #reply_stream_error_type;
            type ReplyError<'ser> = #reply_error_name<'ser>
            where
                Self: 'ser,
                #state_ty: 'ser;
            type Upgrade = #upgrade_type;

            #receives_fds

            async fn handle<'__zlink_ser>(
                &'__zlink_ser mut self,
                __zlink_state: &'__zlink_ser mut #state_ty,
                __zlink_call: #crate_path::Call<&'__zlink_ser Self::MethodCall<'_>>,
                __zlink_peer_info: #crate_path::connection::PeerInfo<'_, #socket_ty>,
                #handle_fds_param
            ) -> #crate_path::service::HandleResult<
                '__zlink_ser,
                Self::ReplyParams<'__zlink_ser>,
                Self::ReplyStream,
                Self::ReplyError<'__zlink_ser>,
                Self::Upgrade,
            > {
                #peer_info_suppression
                let __method = *__zlink_call.method();
                #methods_match
            }
        }
    }
}

/// Generate the MethodCall enum for deserializing incoming calls.
///
/// The parameters of each method are deserialized into a struct of their own, which the variant of
/// the method wraps in `OptionalParams`. That lets a call leave out its `parameters` if the method
/// has no required parameter, as callers with nothing to pass may do.
fn generate_method_call_enum(
    methods_info: &[MethodInfo],
    enum_name: &Ident,
    interface: &str,
    crate_path: &TokenStream,
) -> TokenStream {
    let (params_structs, variants): (Vec<TokenStream>, Vec<TokenStream>) = methods_info
        .iter()
        .map(|method| {
            let full_path = format!("{interface}.{}", method.varlink_name);
            let variant_name = format_ident!("{}", method.varlink_name);
            let params_name = method_params_name(enum_name, method);

            let params_struct = generate_params_struct(method, &params_name);
            let variant = quote! {
                #[serde(rename = #full_path)]
                #variant_name(#[serde(borrow)] #crate_path::OptionalParams<#params_name<'__de>>)
            };

            (params_struct, variant)
        })
        .unzip();
    let unknown_variant = format_ident!("__{}Unknown", enum_name);

    // Note: #[serde(other)] must be on the last variant.
    quote! {
        #(#params_structs)*

        #[allow(private_interfaces)]
        #[derive(::core::fmt::Debug, ::serde::Deserialize)]
        #[serde(tag = "method", content = "parameters")]
        pub enum #enum_name<'__de> {
            #(#variants,)*
            #[serde(other)]
            #unknown_variant,
        }
    }
}

/// Generate the struct that the parameters of a call to `method` are deserialized into.
///
/// The struct refuses the parameters that the method doesn't have, which the server answers with
/// an `InvalidParameter` error.
fn generate_params_struct(method: &MethodInfo, struct_name: &Ident) -> TokenStream {
    // Only include serialized params (exclude peer info params).
    let params: Vec<_> = method.serialized_params().collect();
    let marker = marker_name(&params);
    let fields = params.iter().map(|param| {
        let field_name = &param.name;
        let converted_ty = convert_type_lifetimes(&param.ty, "'__de");

        // Rename whenever the wire name differs from the Rust name, so that dispatch stays
        // consistent with the introspection data.
        let wire_name = param.wire_name();
        let serde_attr = if *field_name != wire_name {
            quote! { #[serde(rename = #wire_name)] }
        } else {
            quote! {}
        };

        quote! {
            #serde_attr
            #field_name: #converted_ty,
        }
    });

    // The parameters borrow from the input that the call is deserialized from. `serde` only infers
    // that for some types (e.g. `&str`), so state it for all others (e.g. `Vec<&str>`).
    quote! {
        #[derive(::core::fmt::Debug, ::serde::Deserialize)]
        #[serde(deny_unknown_fields, bound(deserialize = "'de: '__de"))]
        struct #struct_name<'__de> {
            #(#fields)*
            // The lifetime must be used even if no parameter does.
            #[serde(skip)]
            #marker: ::core::marker::PhantomData<&'__de ()>,
        }
    }
}

/// The name of the field that keeps the lifetime of a parameters struct in use.
///
/// It must differ from the name of every one of the `params`, which are fields of the same struct.
fn marker_name(params: &[&ParamInfo]) -> Ident {
    let mut name = String::from("__zlink_marker");
    while params
        .iter()
        .any(|param| naming::unraw(&param.name) == name)
    {
        name.push('_');
    }

    format_ident!("{}", name)
}

/// Generate the ReplyStream enum for concrete stream types (using pin-project-lite).
/// This avoids boxing when all streaming methods return concrete types.
fn generate_reply_stream_enum(
    methods_info: &[MethodInfo],
    ctx: &HandleBodyContext<'_>,
) -> TokenStream {
    let HandleBodyContext {
        crate_path,
        reply_stream_name: enum_name,
        stream_item_ty,
        ..
    } = ctx;
    let projection_name = format_ident!("{}Proj", enum_name);

    // Collect streaming methods with their streams.
    let streaming_methods: Vec<_> = methods_info
        .iter()
        .filter_map(|method| Some((method, method.stream.as_ref()?)))
        .collect();

    if streaming_methods.is_empty() {
        return quote! {};
    }

    // Generate enum variants (one per streaming method, using method's varlink name).
    let variants: Vec<TokenStream> = streaming_methods
        .iter()
        .map(|(method, stream)| {
            let variant_name = format_ident!("{}", method.varlink_name);
            let stream_type = &stream.ty;
            quote! {
                #variant_name { #[pin] stream: #stream_type }
            }
        })
        .collect();

    // Generate poll_next match arms. The user method's stream might yield:
    //   * `Reply<T>`                                       — wrap in `Ok(...)`
    //   * `Result<Reply<T>, E>`                             — wrap the error in its variant
    //   * `(Reply<T>, FDs)`                 (return_fds)    — wrap in `Ok(...)` (with FDs)
    //   * `(Result<Reply<T>, E>, FDs)`      (return_fds + error)
    //
    // The trait's stream item shape is built by `map_stream_item`.
    let poll_arms: Vec<TokenStream> = streaming_methods
        .iter()
        .map(|(method, stream)| {
            let variant_name = format_ident!("{}", method.varlink_name);
            let item_map = map_stream_item(method, stream, ctx);
            quote! {
                #projection_name::#variant_name { stream } => {
                    stream.poll_next(cx).map(|__opt| __opt.map(#item_map))
                }
            }
        })
        .collect();

    quote! {
        #crate_path::pin_project_lite::pin_project! {
            #[allow(private_interfaces)]
            #[project = #projection_name]
            pub enum #enum_name {
                #(#variants,)*
            }
        }

        impl #crate_path::futures_util::Stream for #enum_name {
            type Item = #stream_item_ty;

            fn poll_next(
                self: ::core::pin::Pin<&mut Self>,
                cx: &mut ::core::task::Context<'_>,
            ) -> ::core::task::Poll<::core::option::Option<Self::Item>> {
                match self.project() {
                    #(#poll_arms)*
                }
            }
        }
    }
}

/// Generate the closure that makes an item of the `ReplyStream` out of one of the `stream` that
/// `method` returns.
fn map_stream_item(
    method: &MethodInfo,
    stream: &StreamInfo,
    ctx: &HandleBodyContext<'_>,
) -> TokenStream {
    let HandleBodyContext {
        crate_path,
        stream_replies,
        stream_errors,
        stream_item_ty,
        ..
    } = ctx;

    let variant = stream_replies.variant(&stream.item_type);
    let reply = match &stream.error_type {
        Some(ty) => {
            let error_variant = stream_errors.variant(ty);
            quote! { __reply.map(|__reply| __reply.map(#variant)).map_err(#error_variant) }
        }
        None => quote! { ::core::result::Result::Ok(__reply.map(#variant)) },
    };
    let (item, reply) = if method.return_fds {
        let fds = collect_fds(quote! { __fds }, crate_path);

        (quote! { (__reply, __fds) }, quote! { (#reply, #fds) })
    } else {
        (quote! { __reply }, without_fds(reply))
    };

    quote! { |#item| -> #stream_item_ty { #reply } }
}

/// Generate the constant of the interface description, named `const_name`.
fn generate_interface_description(
    methods_info: &[MethodInfo],
    interface_attrs: &InterfaceAttrs,
    const_name: &Ident,
    impl_comments: &[String],
) -> TokenStream {
    let InterfaceAttrs {
        interface,
        crate_path,
        custom_types,
    } = interface_attrs;

    // Generate inner const method definitions.
    // Each method needs its own const to avoid destructor issues.
    let method_consts: Vec<TokenStream> = methods_info
        .iter()
        .enumerate()
        .map(|(idx, method)| {
            let method_const_name = format_ident!("__METHOD_{}", idx);
            let method_name_expr =
                crate::introspect::shared::type_name_expr(&method.varlink_name, crate_path);

            // Input parameters (excluding peer info params).
            let in_params: Vec<TokenStream> = method
                .serialized_params()
                .map(|p| {
                    let param_name_expr =
                        crate::introspect::shared::field_name_expr(&p.wire_name(), crate_path);
                    let ty = convert_type_lifetimes(&p.ty, "'static");
                    quote! {
                        &#crate_path::idl::Parameter::new(
                            #param_name_expr,
                            <#ty as #crate_path::introspect::Type>::TYPE,
                            &[],
                        )
                    }
                })
                .collect();

            // Generate a const for this method's in params slice.
            let in_params_const = if in_params.is_empty() {
                quote! {
                    const __IN_PARAMS: &[&#crate_path::idl::Parameter<'static>] = &[];
                }
            } else {
                quote! {
                    const __IN_PARAMS: &[&#crate_path::idl::Parameter<'static>] =
                        &[#(#in_params),*];
                }
            };

            // TODO: Varlink methods natively express flat named outputs, as in
            // `-> (field: type, …)`, but Rust lacks anonymous named structs. Today, users must
            // wrap their output in a named struct (e.g. `struct Reply { books: Vec<Book> }`),
            // which the macro then "unwraps" by emitting the struct fields as the method's
            // out-params. This causes wrapper structs to appear redundantly as top-level type
            // definitions in the IDL. A future enhancement could let users write
            // `-> (field: type)` directly in the method attribute to sidestep the
            // wrapper-struct requirement.
            let out_params_const = method
                .reply_type()
                .map(|ty| {
                    // The method's lifetimes aren't in scope in the constant.
                    let ty = convert_type_lifetimes(ty, "'static");
                    quote! {
                        const __OUT_PARAMS: &[&#crate_path::idl::Parameter<'static>] =
                            #crate_path::introspect::reply_params(
                                <#ty as #crate_path::introspect::Type>::TYPE,
                            );
                    }
                })
                .unwrap_or_else(|| {
                    quote! {
                        const __OUT_PARAMS: &[&#crate_path::idl::Parameter<'static>] = &[];
                    }
                });

            // Like systemd, mark the flags that the method supports or requires in comments
            // right before it, since the IDL can't express them. Tools rely on these.
            let mut comments = method.comments.clone();
            if method.stream.is_some() {
                // The method gets the call's `more` flag, so it can send a single reply.
                comments.push("[Supports 'more' flag]".to_owned());
            }
            if method.is_upgrade {
                // Calls without the `upgrade` flag get `ExpectedUpgrade`.
                comments.push("[Requires 'upgrade' flag]".to_owned());
            }
            let comment_objects =
                crate::introspect::shared::generate_comment_objects(&comments, crate_path);

            quote! {
                const #method_const_name: &#crate_path::idl::Method<'static> = &{
                    #in_params_const
                    #out_params_const
                    #crate_path::idl::Method::new(
                        #method_name_expr,
                        __IN_PARAMS,
                        __OUT_PARAMS,
                        &[#(#comment_objects),*],
                    )
                };
            }
        })
        .collect();

    // Generate the list of method references.
    let method_refs: Vec<TokenStream> = (0..methods_info.len())
        .map(|idx| {
            let method_const_name = format_ident!("__METHOD_{}", idx);
            quote! { #method_const_name }
        })
        .collect();

    let listed_types = custom_types
        .iter()
        .chain(methods_info.iter().flat_map(|m| &m.custom_types))
        .map(|ty| {
            let ty = convert_type_lifetimes(ty, "'static");
            quote! { <#ty as #crate_path::introspect::CustomType>::CUSTOM_TYPE }
        });
    let used_types = methods_info
        .iter()
        .flat_map(|m| m.serialized_params().map(|p| &p.ty).chain(m.reply_type()))
        .map(|ty| {
            let ty = convert_type_lifetimes(ty, "'static");
            quote! { <#ty as #crate_path::introspect::Type>::TYPE }
        });

    // Collect the errors of each error type, including those raised by streaming method items.
    // Deduplicate the types using string representation.
    let mut seen_error_types = HashSet::new();
    let error_variants: Vec<TokenStream> = methods_info
        .iter()
        .flat_map(|m| {
            let stream_error_type = m.stream.as_ref().and_then(|s| s.error_type.as_ref());

            m.error_type.iter().chain(stream_error_type)
        })
        .filter(|err_ty| {
            let type_str = err_ty.to_token_stream().to_string();
            seen_error_types.insert(type_str)
        })
        .map(|err_ty| {
            let err_ty = convert_type_lifetimes(err_ty, "'static");
            quote! { #crate_path::introspect::errors_of::<#err_ty>(#interface) }
        })
        .collect();

    let interface_comment_objects =
        crate::introspect::shared::generate_comment_objects(impl_comments, crate_path);

    quote! {
        #[doc(hidden)]
        #[allow(non_upper_case_globals)]
        const #const_name: &#crate_path::idl::Interface<'static> = &{
            #(#method_consts)*
            const __ERROR_TYPES: &[&[&#crate_path::idl::Error<'static>]] =
                &[#(#error_variants),*];
            const __ERRORS: &[&#crate_path::idl::Error<'static>] = {
                const __MERGED: (
                    [&#crate_path::idl::Error<'static>; 0 #(+ #error_variants.len())*],
                    usize,
                ) = #crate_path::introspect::merge_errors(__ERROR_TYPES);
                __MERGED.0.split_at(__MERGED.1).0
            };
            const __METHODS: &[&#crate_path::idl::Method<'static>] = &[#(#method_refs),*];
            const __TYPES: #crate_path::introspect::InterfaceTypes =
                #crate_path::introspect::InterfaceTypes::new(
                    &[#(#listed_types),*],
                    &[#(#used_types),*],
                    // Not the merged ones, as errors that are the same can still use different
                    // types of one name.
                    __ERROR_TYPES,
                );
            const _: () = #crate_path::introspect::assert::assert_names_unique(
                &__TYPES, __METHODS, __ERRORS,
            );
            #crate_path::idl::Interface::new(
                #crate_path::names::InterfaceName::from_static_str_unchecked(#interface),
                __METHODS,
                &__TYPES.definitions::<{ __TYPES.num_types() }>(),
                __ERRORS,
                &[#(#interface_comment_objects),*],
            )
        };
    }
}

/// Generate the `match` over the methods that calls the method represented by `__method`.
///
/// It's the body of `Interface::handle`, in whose scope `__method` is a reference to the method
/// call enum, `__zlink_call` the call, `__zlink_peer_info` what is known of the peer,
/// `__zlink_fds` the file descriptors that came with the call and `__zlink_state` the state that
/// the interfaces of the service share.
fn generate_methods_match(methods_info: &[MethodInfo], ctx: &HandleBodyContext<'_>) -> TokenStream {
    let HandleBodyContext {
        crate_path,
        method_call_name,
        ..
    } = ctx;

    let refuse_upgrade = refuse_upgrade(ctx);
    // The calls to the methods that do are refused unless they ask for an upgrade, with the error
    // that systemd also uses when a method requiring the flag is called without it.
    let expect_upgrade = refusal(
        ctx,
        quote! { #crate_path::varlink_service::Error::ExpectedUpgrade },
    );

    let method_arms = methods_info.iter().map(|method| {
        let variant = format_ident!("{}", method.varlink_name);
        let params_name = method_params_name(method_call_name, method);
        let params = method.serialized_params().map(|p| &p.name);
        let result = generate_method_result(method, ctx);
        #[cfg(feature = "std")]
        let result = match method.fds_array_param() {
            Some((param, name)) => check_num_fds(param, &name, result, ctx),
            None => result,
        };
        // An upgrade method has to be called with the upgrade flag, and the upgrade needs a reply
        // to be confirmed. One-way calls don't get any so they're refused too, which only means the
        // method isn't called. Other methods can't be called with the flag.
        let (refused, refusal) = if method.is_upgrade {
            (
                quote! { !__zlink_call.upgrade() || __zlink_call.oneway() },
                &expect_upgrade,
            )
        } else {
            (quote! { __zlink_call.upgrade() }, &refuse_upgrade)
        };

        quote! {
            #method_call_name::#variant(
                #crate_path::OptionalParams(#params_name { #(#params,)* .. })
            ) => {
                if #refused {
                    #refusal
                } else {
                    #result
                }
            }
        }
    });

    let unknown_variant = format_ident!("__{}Unknown", method_call_name);
    let method_not_found = refusal(
        ctx,
        quote! {
            #crate_path::varlink_service::Error::MethodNotFound {
                method: ::std::borrow::Cow::Borrowed("unknown"),
            }
        },
    );

    quote! {
        match __method {
            #(#method_arms)*
            #method_call_name::#unknown_variant => {
                #method_not_found
            }
        }
    }
}

/// Generate the call of `method`, and the `HandleResult` of what it returns.
fn generate_method_result(method: &MethodInfo, ctx: &HandleBodyContext<'_>) -> TokenStream {
    let crate_path = ctx.crate_path;
    let method_call = generate_method_call(method);

    if let Some(stream) = &method.stream {
        let stream = generate_reply_stream(method, stream, ctx);
        let result = without_fds(quote! { #crate_path::service::MethodReply::Multi(#stream) });

        return quote! {
            let __stream = #method_call;
            #result
        };
    }

    // The pattern of what the method returns, and the reply that it makes.
    let (returned, params) = match &method.return_type {
        Some(ty) => {
            let variant = ctx.replies.variant(ty);

            (
                quote! { __params },
                quote! { ::core::option::Option::Some(#variant(__params)) },
            )
        }
        None => (quote! { () }, quote! { ::core::option::Option::None }),
    };
    // An upgrade method returns the state that takes the upgraded connection over along with its
    // reply, which confirms the upgrade.
    let (returned, reply) = if method.is_upgrade {
        (
            quote! { (#returned, __upgrade) },
            quote! { #crate_path::service::MethodReply::Upgrade(#params, __upgrade) },
        )
    } else {
        (
            returned,
            quote! { #crate_path::service::MethodReply::Single(#params) },
        )
    };
    let (returned, reply) = match &method.error_type {
        Some(ty) => {
            let variant = ctx.errors.variant(ty);

            (
                quote! { __result },
                quote! {
                    match __result {
                        ::core::result::Result::Ok(#returned) => #reply,
                        ::core::result::Result::Err(__error) => {
                            #crate_path::service::MethodReply::Error(#variant(__error))
                        }
                    }
                },
            )
        }
        None => (returned, reply),
    };

    if method.return_fds {
        let fds = collect_fds(quote! { __fds }, crate_path);

        quote! {
            let (#returned, __fds) = #method_call;
            (#reply, #fds)
        }
    } else {
        let result = without_fds(reply);

        quote! {
            let #returned = #method_call;
            #result
        }
    }
}

/// Generate the expression that calls `method` and waits for what it returns.
///
/// The type of a parameter for the peer info depends on that of the socket, which only the
/// generated implementation is generic over, so the body of a method that has one is inlined there
/// instead.
fn generate_method_call(method: &MethodInfo) -> TokenStream {
    let args = method.params.iter().map(|param| {
        if param.is_peer_info {
            quote! { __zlink_peer_info }
        } else if param.is_more {
            quote! { __zlink_call.more() }
        } else if param.is_fds {
            quote! { __zlink_fds }
        } else if let Some(state) = param.state_reference() {
            let mutability = &state.mutability;
            quote! { &#mutability *__zlink_state }
        } else {
            let name = &param.name;
            quote! { ::core::clone::Clone::clone(#name) }
        }
    });

    if method.has_peer_info_param() {
        let bindings = method
            .params
            .iter()
            .zip(args)
            .map(|(param, arg)| inlined_binding(param, arg));
        let body = &method.body;

        quote! {
            {
                #(#bindings)*
                async move #body
            }.await
        }
    } else {
        let name = &method.name;

        quote! { self.#name(#(#args),*).await }
    }
}

/// Generate the `ReplyStream` out of `__stream`, the `stream` that `method` returned.
fn generate_reply_stream(
    method: &MethodInfo,
    stream: &StreamInfo,
    ctx: &HandleBodyContext<'_>,
) -> TokenStream {
    let HandleBodyContext {
        crate_path,
        reply_stream_name,
        needs_stream_boxing,
        ..
    } = ctx;

    if !needs_stream_boxing {
        let variant = format_ident!("{}", method.varlink_name);

        return quote! { #reply_stream_name::#variant { stream: __stream } };
    }

    let item_map = map_stream_item(method, stream, ctx);

    quote! {
        {
            let __stream: Self::ReplyStream = ::std::boxed::Box::new(
                #crate_path::futures_util::StreamExt::map(__stream, #item_map),
            );
            __stream
        }
    }
}

/// Generate the check that a call comes with as many file descriptors as `param`, an array of them,
/// holds, around `result`, the `HandleResult` of the call.
///
/// Another number of them is refused with `InvalidParameter`, as the Varlink specification
/// recommends. The file descriptors aren't a parameter on the wire, so the error names the first
/// parameter marked with `#[zlink(fd_index)]`, which references them: `index`.
///
/// The trait takes the array's length from the type of the parameter, which can be an alias of an
/// array, and a type that isn't one, such as a `Vec`, doesn't build.
#[cfg(feature = "std")]
fn check_num_fds(
    param: &ParamInfo,
    index: &str,
    result: TokenStream,
    ctx: &HandleBodyContext<'_>,
) -> TokenStream {
    let crate_path = ctx.crate_path;
    let ty = &param.ty;
    let fds = quote! { ::std::vec::Vec<::std::os::fd::OwnedFd> };
    let invalid = refusal(
        ctx,
        quote! {
            #crate_path::varlink_service::Error::InvalidParameter {
                parameter: ::core::convert::From::from(#index),
            }
        },
    );

    quote! {{
        #[diagnostic::on_unimplemented(
            message = "`{Self}` isn't an array of file descriptors",
            label = "a method that marks a parameter with `#[zlink(fd_index)]` takes \
                     its file descriptors as an array, `[OwnedFd; N]`",
        )]
        trait __ZlinkFdArray: ::core::marker::Sized {
            fn __zlink_from_fds(fds: #fds) -> ::core::result::Result<Self, #fds>;
        }
        impl<const N: usize> __ZlinkFdArray for [::std::os::fd::OwnedFd; N] {
            fn __zlink_from_fds(fds: #fds) -> ::core::result::Result<Self, #fds> {
                ::core::convert::TryFrom::try_from(fds)
            }
        }
        match <#ty as __ZlinkFdArray>::__zlink_from_fds(__zlink_fds) {
            ::core::result::Result::Ok(__zlink_fds) => {
                #result
            }
            ::core::result::Result::Err(_) => #invalid,
        }
    }}
}

/// The binding, in the inlined body of a method, of `param` to `value`, with the type that the
/// parameter declares, so that a parameter of the wrong type doesn't compile.
///
/// The lifetimes of the type are those that the method declares, which aren't in scope in the
/// inlined body, so they're all left for the compiler to infer.
fn inlined_binding(param: &ParamInfo, value: TokenStream) -> TokenStream {
    let ParamInfo {
        name, mutability, ..
    } = param;
    if matches!(param.ty, Type::ImplTrait(_)) {
        return quote! { let #mutability #name = #value; };
    }
    let ty = convert_type_lifetimes(&param.ty, "'_");

    quote! { let #mutability #name: #ty = #value; }
}

/// The reply refusing a call to a method that doesn't support upgrades, which asks for one.
///
/// A successful reply confirms an upgrade (see `Call::upgrade`), so such calls are refused.
fn refuse_upgrade(ctx: &HandleBodyContext<'_>) -> TokenStream {
    let crate_path = ctx.crate_path;

    refusal(
        ctx,
        quote! {
            #crate_path::varlink_service::Error::InvalidParameter {
                parameter: ::core::convert::From::from("upgrade"),
            }
        },
    )
}

/// The reply refusing a call with `error`, an `org.varlink.service` error.
fn refusal(ctx: &HandleBodyContext<'_>, error: TokenStream) -> TokenStream {
    let crate_path = ctx.crate_path;
    let errors = &ctx.errors.name;

    without_fds(quote! {
        #crate_path::service::MethodReply::Error(#errors::VarlinkService(#error))
    })
}

/// The name of the struct that the parameters of a call to `method` are deserialized into.
fn method_params_name(method_call_name: &Ident, method: &MethodInfo) -> Ident {
    format_ident!("{}{}Params", method_call_name, method.varlink_name)
}
