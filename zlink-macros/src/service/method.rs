//! Method information extraction for the `interface` and `service` attribute macros.

use proc_macro2::TokenStream;
use syn::{
    Attribute, Error, GenericArgument, Ident, ImplItemFn, LitStr, Meta, PathArguments, ReturnType,
    Type, parse::Parse,
};

use crate::{
    naming::{self, Grammar, NameSource},
    utils::{extract_zlink_attrs, parse_rename_value},
};

use super::types::ParamInfo;

/// Information extracted from a service method.
pub(super) struct MethodInfo {
    /// The original method name (snake_case).
    pub name: Ident,
    /// The Varlink method name (PascalCase or renamed).
    pub varlink_name: String,
    /// The interface name for this method.
    pub interface: Option<String>,
    /// Custom types scoped to this method's interface (from `#[zlink(types = [...])]`).
    pub custom_types: Vec<Type>,
    /// Parameters for this method (excluding self).
    pub params: Vec<ParamInfo>,
    /// The return type for serialization (the `T` in `Result<T, E>`, or the type itself).
    pub return_type: Option<Type>,
    /// Whether the method returns `Result<T, E>` (true) or just `T` (false).
    pub returns_result: bool,
    /// The error type if the method returns `Result<T, E>` (the `E`).
    pub error_type: Option<Type>,
    /// The method body tokens (for inlining methods with peer info params).
    pub body: TokenStream,
    /// Whether this method returns a stream of replies (has `#[zlink(more)]`).
    pub is_streaming: bool,
    /// The item type of the stream (the `T` in `Stream<Item = Reply<T>>` or
    /// `Stream<Item = Result<Reply<T>, E>>`).
    pub stream_item_type: Option<Type>,
    /// The error type for streams that yield `Result<Reply<T>, E>` (the `E`).
    pub stream_error_type: Option<Type>,
    /// The full return type for streaming methods (for generating enum variants).
    pub stream_return_type: Option<Type>,
    /// Whether the streaming method returns `impl Trait` (requires boxing).
    pub stream_uses_impl_trait: bool,
    /// Whether this method returns file descriptors (`#[zlink(return_fds)]`).
    pub return_fds: bool,
    /// Whether this method upgrades its connection to another protocol (`#[zlink(upgrade)]`).
    pub is_upgrade: bool,
    /// The type of the state that takes the upgraded connection over, for an upgrade method.
    ///
    /// The method returns the state along with its reply (the `S` in `(T, S)` or
    /// `Result<(T, S), E>`), so it isn't part of `return_type`.
    pub upgrade_state: Option<Type>,
    /// Doc-comments on this method, for introspection.
    pub comments: Vec<String>,
}

impl MethodInfo {
    /// Extract method information from an impl method, updating current_interface if a new
    /// interface attribute is found.
    pub(super) fn extract(
        method: &mut ImplItemFn,
        current_interface: &mut Option<String>,
    ) -> Result<Self, Error> {
        let name = method.sig.ident.clone();

        // Extract doc comments before any attribute processing.
        let comments = crate::utils::extract_doc_comments(&method.attrs);

        // Extract method attributes.
        let method_attrs = MethodAttrs::extract(&mut method.attrs)?;

        // Update current interface if this method specifies one.
        if let Some(ref iface) = method_attrs.interface {
            *current_interface = Some(iface.clone());
        }

        // Determine the Varlink method name. The ident is unraw'd first: `r#` is Rust syntax, not
        // part of the name, and it would otherwise reach `format_ident!` as `R#type`.
        let (varlink_name, name_source) = match &method_attrs.rename {
            Some(lit) => (lit.value(), NameSource::Rename(lit)),
            None => (
                snake_case_to_pascal_case(&naming::unraw(&name)),
                NameSource::Ident(&name),
            ),
        };
        // A method is named like a type, so it must be expressible as one.
        naming::validate(&varlink_name, Grammar::Type, "method name", name_source)?;

        // Check if this is a streaming method.
        let is_streaming = method_attrs.is_streaming;

        // Check if this is an upgrade method. A single reply confirms an upgrade so it can't be a
        // stream. It can't send file descriptors with the reply either since the write half can
        // still be holding on to them when the connection is taken over, which is when they're
        // closed.
        let is_upgrade = method_attrs.is_upgrade;
        if is_upgrade && is_streaming {
            return Err(Error::new_spanned(
                &method.sig,
                "method cannot be both upgrade (`upgrade`) and streaming (`more`)",
            ));
        }
        if is_upgrade && method_attrs.return_fds {
            return Err(Error::new_spanned(
                &method.sig,
                "method cannot be both upgrade (`upgrade`) and return file descriptors \
                 (`return_fds`): send them over the upgraded connection instead",
            ));
        }

        // Extract parameters (skip self).
        let mut params = Vec::new();
        for (idx, arg) in method.sig.inputs.iter_mut().skip(1).enumerate() {
            // Extract the zlink attributes of the parameter.
            let param_attrs = match arg {
                syn::FnArg::Typed(pat_type) => ParamAttrs::extract(&mut pat_type.attrs)?,
                syn::FnArg::Receiver(_) => ParamAttrs::default(),
            };
            if param_attrs.is_connection {
                return Err(Error::new_spanned(
                    arg,
                    "`#[zlink(connection)]` was replaced by `#[zlink(peer_info)]`, whose \
                     parameter is a `zlink::connection::PeerInfo<'_, Sock>`: a method doesn't get \
                     the connection itself, as the server reads and writes its messages",
                ));
            }
            let Some(mut param_info) = ParamInfo::from_fn_arg(arg) else {
                if param_attrs.is_any() {
                    return Err(Error::new_spanned(
                        arg,
                        "a parameter with `#[zlink(...)]` attributes must be named by an identifier",
                    ));
                }
                continue;
            };
            if param_attrs.is_peer_info && param_attrs.is_fds {
                return Err(Error::new_spanned(
                    arg,
                    "a parameter can't be both `#[zlink(peer_info)]` and `#[zlink(fds)]`",
                ));
            }
            param_info.serialized_name = param_attrs.rename;
            param_info.is_peer_info = param_attrs.is_peer_info;
            param_info.is_fds = param_attrs.is_fds;
            param_info.is_fd_index = param_attrs.is_fd_index;
            param_info.is_state = param_attrs.is_state;
            // For streaming methods, the first param must be `more: bool`.
            if is_streaming && idx == 0 {
                param_info.is_more = true;
            }
            if param_info.is_state {
                validate_state_param(&param_info, arg)?;
            }
            params.push(param_info);
        }
        if let Some(second) = params.iter().filter(|p| p.is_state).nth(1) {
            return Err(Error::new_spanned(
                &second.name,
                "at most one `#[zlink(state)]` parameter is allowed per method",
            ));
        }
        if let Some(second) = params.iter().filter(|p| p.is_peer_info).nth(1) {
            return Err(Error::new_spanned(
                &second.name,
                "at most one `#[zlink(peer_info)]` parameter is allowed per method",
            ));
        }

        // For streaming methods, validate the `more` parameter.
        if is_streaming {
            let first_param = params.first().ok_or_else(|| {
                Error::new_spanned(
                    &method.sig,
                    "streaming methods must have `more: bool` as the first parameter after `self`",
                )
            })?;
            if !is_bool_type(&first_param.ty) {
                return Err(Error::new_spanned(
                    &method.sig.inputs,
                    "streaming methods must have `more: bool` as the first parameter after `self`",
                ));
            }
        }

        // Serialized parameters (the ones that end up on the wire and in the IDL) must carry a
        // name Varlink can express. The `_`-prefixed case falls out of this: `_foo` fails the
        // field grammar at its first character.
        for param in params.iter().filter(|p| p.is_serialized()) {
            let (wire_name, source) = match &param.serialized_name {
                Some(lit) => (lit.value(), NameSource::Rename(lit)),
                None => (naming::unraw(&param.name), NameSource::Ident(&param.name)),
            };
            naming::validate(&wire_name, Grammar::Field, "parameter name", source)?;
        }

        // Validate FD attributes.
        let return_fds = method_attrs.return_fds;
        let fds_params: Vec<_> = params.iter().filter(|p| p.is_fds).collect();
        if fds_params.len() > 1 {
            return Err(Error::new_spanned(
                &method.sig,
                "at most one `#[zlink(fds)]` parameter is allowed per method",
            ));
        }
        #[cfg(not(feature = "std"))]
        if !fds_params.is_empty() || return_fds {
            return Err(Error::new_spanned(
                &method.sig,
                "FD-related attributes (`#[zlink(fds)]` and `#[zlink(return_fds)]`) \
                 require the `std` feature to be enabled",
            ));
        }
        validate_fd_index(&params)?;

        // Extract return type and check if it's a Result or Stream.
        let (
            return_type,
            returns_result,
            error_type,
            stream_item_type,
            stream_error_type,
            stream_return_type,
            stream_uses_impl_trait,
        ) = if is_streaming && return_fds {
            // For streaming methods with FD passing, the stream yields:
            //   `(Reply<T>, FDs)`              — no error path
            //   `(Result<Reply<T>, E>, FDs)`   — with error path
            match &method.sig.output {
                ReturnType::Default => {
                    return Err(Error::new_spanned(&method.sig, STREAMING_RETURN_FDS_TYPES));
                }
                ReturnType::Type(_, ty) => {
                    let stream_item = extract_stream_item_type(ty).ok_or_else(|| {
                        Error::new_spanned(
                            ty,
                            format!(
                                "{STREAMING_RETURN_FDS_TYPES} (could not extract Stream's Item \
                                 type)"
                            ),
                        )
                    })?;
                    // Extract first element from (X, FDs).
                    let first = extract_first_tuple_element(&stream_item).ok_or_else(|| {
                        Error::new_spanned(
                            ty,
                            format!("{STREAMING_RETURN_FDS_TYPES} (stream item must be a tuple)"),
                        )
                    })?;
                    let (inner_type, err_type) =
                        extract_reply_or_result_reply(&first).ok_or_else(|| {
                            Error::new_spanned(
                                ty,
                                format!(
                                    "{STREAMING_RETURN_FDS_TYPES} (first tuple element must be \
                                     Reply<T> or Result<Reply<T>, E>)"
                                ),
                            )
                        })?;
                    // Check if return type uses `impl Trait`.
                    let uses_impl_trait = matches!(**ty, Type::ImplTrait(_));
                    (
                        None,
                        false,
                        None,
                        Some(inner_type),
                        err_type,
                        Some((**ty).clone()),
                        uses_impl_trait,
                    )
                }
            }
        } else if is_streaming {
            // For streaming methods, extract the Stream's Item type. Streaming methods can yield:
            // - `Reply<T>`                — no error path
            // - `Result<Reply<T>, E>`     — with error path
            // The macro accepts both `impl Stream<Item = ...>` and concrete stream types.
            match &method.sig.output {
                ReturnType::Default => {
                    return Err(Error::new_spanned(
                        &method.sig,
                        "streaming methods must return a Stream<Item = Reply<T>> or \
                         Stream<Item = Result<Reply<T>, E>>",
                    ));
                }
                ReturnType::Type(_, ty) => {
                    let stream_item = extract_stream_item_type(ty).ok_or_else(|| {
                        Error::new_spanned(
                            ty,
                            "streaming methods must return a Stream<Item = Reply<T>> or \
                             Stream<Item = Result<Reply<T>, E>> (could not extract Stream's Item \
                             type)",
                        )
                    })?;
                    let (inner_type, err_type) = extract_reply_or_result_reply(&stream_item)
                        .ok_or_else(|| {
                            Error::new_spanned(
                                ty,
                                "streaming methods must return a Stream<Item = Reply<T>> or \
                                 Stream<Item = Result<Reply<T>, E>> (stream item must be \
                                 Reply<T> or Result<Reply<T>, E>)",
                            )
                        })?;
                    // Check if return type uses `impl Trait`.
                    let uses_impl_trait = matches!(**ty, Type::ImplTrait(_));
                    (
                        None,
                        false,
                        None,
                        Some(inner_type),
                        err_type,
                        Some((**ty).clone()),
                        uses_impl_trait,
                    )
                }
            }
        } else if return_fds {
            // For return_fds methods, the return type is a tuple whose second element
            // is the FDs. The first element is either:
            // - `Result<T, E>` → `(Result<T, E>, FDs)` — extract T and E
            // - `T` → `(T, FDs)` — extract T, no error type
            match &method.sig.output {
                ReturnType::Default => {
                    return Err(Error::new_spanned(
                        &method.sig,
                        "`return_fds` methods must have a return type",
                    ));
                }
                ReturnType::Type(_, ty) => {
                    // Extract the first element of the tuple.
                    let first = extract_first_tuple_element(ty).ok_or_else(|| {
                        Error::new_spanned(
                            ty,
                            "`return_fds` methods must return `(T, FDs)` or \
                             `(Result<T, E>, FDs)`, where `FDs` is a collection of file \
                             descriptors, such as `Vec<OwnedFd>`",
                        )
                    })?;

                    if let Some((inner_ty, err_ty)) = extract_result_types(&first) {
                        // (Result<T, E>, FDs).
                        (inner_ty, true, Some(err_ty), None, None, None, false)
                    } else {
                        // (T, FDs).
                        let data_ty = if is_unit_type(&first) {
                            None
                        } else {
                            Some(first)
                        };
                        (data_ty, false, None, None, None, None, false)
                    }
                }
            }
        } else {
            // For non-streaming methods, extract Result types as before.
            match &method.sig.output {
                ReturnType::Default => (None, false, None, None, None, None, false),
                ReturnType::Type(_, ty) => {
                    if let Some((inner_ty, err_ty)) = extract_result_types(ty) {
                        (inner_ty, true, Some(err_ty), None, None, None, false)
                    } else {
                        (Some((**ty).clone()), false, None, None, None, None, false)
                    }
                }
            }
        };

        // An upgrade method returns the state that takes the upgraded connection over along with
        // its reply, which can be `()`. Only one level of tuple is split, so the state can be a
        // tuple too.
        let (return_type, upgrade_state) = match return_type {
            Some(Type::Tuple(tuple)) if is_upgrade && tuple.elems.len() == 2 => {
                let mut elems = tuple.elems.into_iter();
                let reply = elems.next().filter(|reply| !is_unit_type(reply));

                (reply, elems.next())
            }
            return_type => (return_type, None),
        };
        if is_upgrade && upgrade_state.is_none() {
            let message = "`#[zlink(upgrade)]` methods must return their reply along with the \
                           state that takes the upgraded connection over: `(Reply, State)` or \
                           `Result<(Reply, State), Error>`, where `State` implements `TakeOver`";

            return Err(match &method.sig.output {
                ReturnType::Type(_, ty) => Error::new_spanned(ty, message),
                ReturnType::Default => Error::new_spanned(&method.sig, message),
            });
        }

        // Capture the method body.
        let block = &method.block;
        let body = quote::quote! { #block };

        Ok(Self {
            name,
            varlink_name,
            interface: current_interface.clone(),
            custom_types: method_attrs.custom_types,
            params,
            return_type,
            returns_result,
            error_type,
            body,
            is_streaming,
            stream_item_type,
            stream_error_type,
            stream_return_type,
            stream_uses_impl_trait,
            return_fds,
            is_upgrade,
            upgrade_state,
            comments,
        })
    }

    /// Get the full Varlink method path (interface.MethodName).
    pub(super) fn full_method_path(&self) -> Option<String> {
        self.interface
            .as_ref()
            .map(|iface| format!("{}.{}", iface, self.varlink_name))
    }

    /// Whether this method has a `#[zlink(peer_info)]` parameter.
    pub(super) fn has_peer_info_param(&self) -> bool {
        self.params.iter().any(|p| p.is_peer_info)
    }

    /// Whether this method has a `#[zlink(fds)]` parameter.
    #[cfg(feature = "std")]
    pub(super) fn has_fds_param(&self) -> bool {
        self.params.iter().any(|p| p.is_fds)
    }

    /// The `#[zlink(fds)]` parameter of this method, if it marks a parameter with
    /// `#[zlink(fd_index)]`, and the wire name of the first that it marks.
    ///
    /// Such a method takes an array of file descriptors, and so exactly as many as the array holds,
    /// and the error to a call with another number of them names that parameter.
    #[cfg(feature = "std")]
    pub(super) fn fds_array_param(&self) -> Option<(&ParamInfo, String)> {
        let index = self.params.iter().find(|p| p.is_fd_index)?;
        let fds = self.params.iter().find(|p| p.is_fds)?;

        Some((fds, index.wire_name()))
    }

    /// Get parameters that are serialized (excludes peer info, more, fds and state parameters).
    pub(super) fn serialized_params(&self) -> impl Iterator<Item = &ParamInfo> {
        self.params.iter().filter(|p| p.is_serialized())
    }

    /// The type whose fields are the parameters of the replies of this method, if any.
    pub(super) fn reply_type(&self) -> Option<&Type> {
        if self.is_streaming {
            self.stream_item_type.as_ref()
        } else {
            self.return_type.as_ref()
        }
    }

    /// The `#[zlink(state)]` parameter of this method, if any.
    pub(super) fn state_param(&self) -> Option<&ParamInfo> {
        self.params.iter().find(|p| p.is_state)
    }
}

/// The error message about the return type of a streaming method with `return_fds`.
const STREAMING_RETURN_FDS_TYPES: &str = "streaming methods with return_fds must return a \
    Stream<Item = (Reply<T>, FDs)> or Stream<Item = (Result<Reply<T>, E>, FDs)>, where FDs is a \
    collection of file descriptors, such as Vec<OwnedFd>";

/// Attributes extracted from method-level `#[zlink(...)]`.
#[derive(Default)]
struct MethodAttrs {
    /// The interface name for this method.
    interface: Option<String>,
    /// Custom types scoped to this method's interface.
    custom_types: Vec<Type>,
    /// Custom method name.
    rename: Option<LitStr>,
    /// Whether this method returns a stream of replies.
    is_streaming: bool,
    /// Whether this method returns file descriptors.
    return_fds: bool,
    /// Whether this method upgrades its connection to another protocol.
    is_upgrade: bool,
}

impl MethodAttrs {
    /// Extract method attributes from a method's attribute list, removing processed attributes.
    fn extract(attrs: &mut Vec<Attribute>) -> Result<Self, Error> {
        let mut result = Self::default();
        let mut indices_to_remove = Vec::new();

        for (i, attr) in attrs.iter().enumerate() {
            if !attr.path().is_ident("zlink") {
                continue;
            }

            indices_to_remove.push(i);

            let Meta::List(list) = &attr.meta else {
                return Err(Error::new_spanned(attr, "expected `#[zlink(...)]`"));
            };

            if list.tokens.is_empty() {
                continue;
            }

            // Use syn::meta::parser to handle both standard Meta items and custom
            // `types = [...]` syntax.
            let parser = syn::meta::parser(|meta| {
                if meta.path.is_ident("interface") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    naming::validate_interface(&value)?;
                    result.interface = Some(value.value());
                } else if meta.path.is_ident("rename") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    result.rename = Some(value);
                } else if meta.path.is_ident("types") {
                    meta.input.parse::<syn::Token![=]>()?;
                    let content;
                    syn::bracketed!(content in meta.input);
                    let types = content.parse_terminated(Type::parse, syn::Token![,])?;
                    result.custom_types = types.into_iter().collect();
                } else if meta.path.is_ident("more") {
                    if result.is_streaming {
                        return Err(meta.error("duplicate `more` attribute"));
                    }
                    result.is_streaming = true;
                } else if meta.path.is_ident("return_fds") {
                    if result.return_fds {
                        return Err(meta.error("duplicate `return_fds` attribute"));
                    }
                    result.return_fds = true;
                } else if meta.path.is_ident("upgrade") {
                    if result.is_upgrade {
                        return Err(meta.error("duplicate `upgrade` attribute"));
                    }
                    result.is_upgrade = true;
                } else {
                    return Err(meta.error("unknown zlink attribute"));
                }
                Ok(())
            });

            syn::parse::Parser::parse2(parser, list.tokens.clone())?;
        }

        // Remove zlink attributes in reverse order to preserve indices.
        for &index in indices_to_remove.iter().rev() {
            attrs.remove(index);
        }

        Ok(result)
    }
}

/// Attributes extracted from parameter-level `#[zlink(...)]`.
#[derive(Default)]
struct ParamAttrs {
    /// Custom serialized name for the parameter.
    rename: Option<LitStr>,
    /// Whether this parameter receives what the method knows of the peer, its `PeerInfo`.
    is_peer_info: bool,
    /// Whether this parameter is marked with `#[zlink(connection)]`, which `#[zlink(peer_info)]`
    /// replaced.
    is_connection: bool,
    /// Whether this parameter receives file descriptors.
    is_fds: bool,
    /// Whether this parameter references the file descriptors of the call by their index.
    is_fd_index: bool,
    /// Whether this parameter receives the state that the interfaces of a service share.
    is_state: bool,
}

impl ParamAttrs {
    /// Extract parameter attributes from a parameter's attribute list, removing processed
    /// attributes.
    fn extract(attrs: &mut Vec<Attribute>) -> Result<Self, Error> {
        let mut result = Self::default();

        for meta in extract_zlink_attrs(attrs)? {
            match &meta {
                Meta::NameValue(nv) if nv.path.is_ident("rename") => {
                    result.rename = parse_rename_value(&nv.value)?;
                }
                Meta::Path(path) if path.is_ident("peer_info") => {
                    result.is_peer_info = true;
                }
                Meta::Path(path) if path.is_ident("connection") => {
                    result.is_connection = true;
                }
                Meta::Path(path) if path.is_ident("fds") => {
                    result.is_fds = true;
                }
                _ if meta.path().is_ident("fd_index") => {
                    let Meta::Path(_) = &meta else {
                        return Err(Error::new_spanned(
                            &meta,
                            "`fd_index` takes no value: `#[zlink(fd_index)]` marks a parameter \
                             that references the file descriptors of the call by their index",
                        ));
                    };
                    result.is_fd_index = true;
                }
                Meta::Path(path) if path.is_ident("state") => {
                    result.is_state = true;
                }
                _ => {
                    return Err(Error::new_spanned(
                        &meta,
                        "unknown zlink attribute on parameter",
                    ));
                }
            }
        }

        Ok(result)
    }

    /// Whether the parameter has any of the attributes.
    fn is_any(&self) -> bool {
        self.rename.is_some()
            || self.is_peer_info
            || self.is_connection
            || self.is_fds
            || self.is_fd_index
            || self.is_state
    }
}

/// Check that a `#[zlink(state)]` parameter is a reference and receives nothing else.
///
/// The state is lent to the method by the service that the interface is part of, so the parameter
/// can only borrow it, mutably or not.
fn validate_state_param(param: &ParamInfo, arg: &syn::FnArg) -> Result<(), Error> {
    if param.is_more {
        return Err(Error::new_spanned(
            arg,
            "the first parameter of a streaming method receives the `more` flag of the call, so it \
             can't be a `#[zlink(state)]` parameter",
        ));
    }
    if param.is_peer_info || param.is_fds {
        let other = if param.is_peer_info {
            "peer_info"
        } else {
            "fds"
        };
        return Err(Error::new_spanned(
            arg,
            format!("a `#[zlink(state)]` parameter can't also be `#[zlink({other})]`"),
        ));
    }
    if !matches!(param.ty, Type::Reference(_)) {
        return Err(Error::new_spanned(
            &param.ty,
            "a `#[zlink(state)]` parameter must be a reference to the state, `&T` or `&mut T`",
        ));
    }

    Ok(())
}

/// Check that the parameters marked with `#[zlink(fd_index)]` are on the wire, and that a method
/// that marks some takes file descriptors, and one that takes an array of them marks some.
///
/// A method that marks some takes an array of file descriptors, and a call that comes with another
/// number of them than the array holds gets the `org.varlink.service.InvalidParameter` error, which
/// names a parameter on the wire. The file descriptors aren't one, so it names the first of the
/// parameters that reference them by their index, as the Varlink specification has the parameters
/// of a call do. The type of the file descriptors can be an alias of an array, which the macro
/// can't tell from an alias of a `Vec`, so it's the compiler that sees that it's an array.
fn validate_fd_index(params: &[ParamInfo]) -> Result<(), Error> {
    let mut indexes = params.iter().filter(|p| p.is_fd_index);
    if let Some(param) = indexes.clone().find(|p| !p.is_serialized()) {
        return Err(Error::new_spanned(
            &param.name,
            "`#[zlink(fd_index)]` is for a parameter of the call, on the wire, that references \
             the file descriptors by their index",
        ));
    }
    let fds = params.iter().find(|p| p.is_fds);
    match (indexes.next(), fds) {
        (Some(index), None) => Err(Error::new_spanned(
            &index.name,
            "`#[zlink(fd_index)]` is for a method whose `#[zlink(fds)]` parameter takes an array \
             of file descriptors",
        )),
        (None, Some(array)) if matches!(array.ty, Type::Array(_)) => Err(Error::new_spanned(
            &array.name,
            "a `#[zlink(fds)]` parameter that takes an array of file descriptors needs a \
             parameter marked with `#[zlink(fd_index)]`, one that references them by their index, \
             which the `InvalidParameter` error names when a call comes with another number of \
             them",
        )),
        _ => Ok(()),
    }
}

/// Convert snake_case to PascalCase.
fn snake_case_to_pascal_case(input: &str) -> String {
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

/// Extract `T` and `E` types from `Result<T, E>`. Returns `None` if the type is not a `Result`.
/// Returns `Some((None, E))` if the Result's Ok type is `()`.
fn extract_result_types(ty: &Type) -> Option<(Option<Type>, Type)> {
    let Type::Path(type_path) = ty else {
        return None;
    };

    let last_segment = type_path.path.segments.last()?;
    if last_segment.ident != "Result" {
        return None;
    }

    let PathArguments::AngleBracketed(args) = &last_segment.arguments else {
        return None;
    };

    // Get the first generic argument (the Ok type).
    let first_arg = args.args.first()?;
    let GenericArgument::Type(ok_type) = first_arg else {
        return None;
    };

    // Get the second generic argument (the Err type).
    let second_arg = args.args.iter().nth(1)?;
    let GenericArgument::Type(err_type) = second_arg else {
        return None;
    };

    // Check if the Ok type is `()`.
    let ok_type = if let Type::Tuple(tuple) = ok_type {
        if tuple.elems.is_empty() {
            None
        } else {
            Some(ok_type.clone())
        }
    } else {
        Some(ok_type.clone())
    };

    Some((ok_type, err_type.clone()))
}

/// Extract the `Item` type from `impl Stream<Item = T>` or similar stream types.
/// Returns `None` if the type is not a recognizable stream type.
///
/// For `impl Stream<Item = Reply<T>>`, returns `Reply<T>`.
/// For concrete types like `SomeStream<T>`, returns `Reply<T>` (assuming the generic param is T).
pub(super) fn extract_stream_item_type(ty: &Type) -> Option<Type> {
    match ty {
        // Handle `impl Stream<Item = T> + ...` (impl trait syntax).
        Type::ImplTrait(impl_trait) => {
            for bound in &impl_trait.bounds {
                if let syn::TypeParamBound::Trait(trait_bound) = bound
                    && let Some(item_type) = extract_stream_item_from_trait_bound(trait_bound)
                {
                    return Some(item_type);
                }
            }
            None
        }
        // Handle dyn trait syntax (e.g., `Box<dyn Stream<Item = T>>`).
        Type::TraitObject(trait_object) => {
            for bound in &trait_object.bounds {
                if let syn::TypeParamBound::Trait(trait_bound) = bound
                    && let Some(item_type) = extract_stream_item_from_trait_bound(trait_bound)
                {
                    return Some(item_type);
                }
            }
            None
        }
        // Handle concrete path types like `notified::Stream<T>` or `SomeStream<T>`.
        // For these, we assume the first generic parameter is the stream item type T,
        // and the stream yields `Reply<T>`.
        Type::Path(type_path) => {
            let last_segment = type_path.path.segments.last()?;
            let PathArguments::AngleBracketed(args) = &last_segment.arguments else {
                return None;
            };
            // Get the first generic argument as the item type.
            let first_arg = args.args.first()?;
            let GenericArgument::Type(item_type) = first_arg else {
                return None;
            };
            // Wrap it in Reply<T> since concrete stream types yield Reply<T>.
            Some(syn::parse_quote!(Reply<#item_type>))
        }
        _ => None,
    }
}

/// Extract the `Item` type from a trait bound like `Stream<Item = T>`.
fn extract_stream_item_from_trait_bound(trait_bound: &syn::TraitBound) -> Option<Type> {
    // Check if this is a Stream trait.
    let last_segment = trait_bound.path.segments.last()?;
    if last_segment.ident != "Stream" {
        return None;
    }

    // Get the angle-bracketed arguments.
    let PathArguments::AngleBracketed(args) = &last_segment.arguments else {
        return None;
    };

    // Find the `Item = T` binding.
    for arg in &args.args {
        if let GenericArgument::AssocType(assoc_type) = arg
            && assoc_type.ident == "Item"
        {
            return Some(assoc_type.ty.clone());
        }
    }

    None
}

/// Extract the success and (optional) error types from `Reply<T>` or `Result<Reply<T>, E>`.
///
/// Returns `Some((T, None))` for `Reply<T>`, `Some((T, Some(E)))` for `Result<Reply<T>, E>`,
/// and `None` if the type matches neither shape.
pub(super) fn extract_reply_or_result_reply(ty: &Type) -> Option<(Type, Option<Type>)> {
    if let Some(inner) = extract_reply_inner_type(ty) {
        return Some((inner, None));
    }
    let (ok_ty, err_ty) = extract_result_types(ty)?;
    let ok_ty = ok_ty?;
    let inner = extract_reply_inner_type(&ok_ty)?;
    Some((inner, Some(err_ty)))
}

/// Extract the inner type `T` from `Reply<T>`.
/// Returns `None` if the type is not a `Reply<T>`.
fn extract_reply_inner_type(ty: &Type) -> Option<Type> {
    let Type::Path(type_path) = ty else {
        return None;
    };

    let last_segment = type_path.path.segments.last()?;
    if last_segment.ident != "Reply" {
        return None;
    }

    let PathArguments::AngleBracketed(args) = &last_segment.arguments else {
        return None;
    };

    // Get the first generic argument (the inner type).
    let first_arg = args.args.first()?;
    let GenericArgument::Type(inner_type) = first_arg else {
        return None;
    };

    Some(inner_type.clone())
}

/// Check if a type is `bool`.
fn is_bool_type(ty: &Type) -> bool {
    let Type::Path(type_path) = ty else {
        return false;
    };
    type_path.path.is_ident("bool")
}

/// Check if a type is the unit type `()`.
fn is_unit_type(ty: &Type) -> bool {
    let Type::Tuple(tuple) = ty else {
        return false;
    };
    tuple.elems.is_empty()
}

/// Extract the first element type from a tuple type `(T, ...)`.
/// Returns `None` if the type is not a tuple with at least one element.
pub(super) fn extract_first_tuple_element(ty: &Type) -> Option<Type> {
    let Type::Tuple(tuple) = ty else {
        return None;
    };
    tuple.elems.first().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proc_macro2::{Delimiter, Group};
    use quote::{ToTokens, quote};
    use syn::{FnArg, parse_quote};

    #[test]
    fn params_with_attributes_must_be_named_by_an_identifier() {
        for params in [
            quote! { #[zlink(fds)] _: Vec<OwnedFd> },
            quote! { #[zlink(rename = "pair")] (a, b): (u32, u32) },
        ] {
            let mut method: ImplItemFn = parse_quote! {
                async fn probe(&self, #params) {}
            };
            let mut interface = Some("org.example.probe".to_owned());

            let Err(err) = MethodInfo::extract(&mut method, &mut interface) else {
                panic!("`{params}` must be rejected");
            };
            assert!(
                err.to_string().contains("must be named by an identifier"),
                "{err}"
            );
        }
    }

    #[test]
    fn param_attributes_that_dont_parse_are_refused() {
        for params in [
            quote! { #[zlink(rename: "fileIndex")] file: u32 },
            quote! { #[zlink(fds rename = "files")] fds: Vec<OwnedFd> },
        ] {
            let mut method: ImplItemFn = parse_quote! {
                async fn probe(&self, #params) {}
            };
            let mut interface = Some("org.example.probe".to_owned());

            let Err(err) = MethodInfo::extract(&mut method, &mut interface) else {
                panic!("`{params}` must be rejected");
            };
            assert!(err.to_string().contains("expected `,`"), "{err}");
        }
    }

    #[test]
    fn param_attributes_that_are_unknown_are_refused() {
        for (params, message) in [
            (
                quote! { #[zlink(renamed = "fileIndex")] file: u32 },
                "unknown zlink attribute on parameter",
            ),
            (
                quote! { #[zlink(rename = "fileIndex", index)] file: u32 },
                "unknown zlink attribute on parameter",
            ),
            (
                quote! { #[zlink(fds = 2)] fds: Vec<OwnedFd> },
                "unknown zlink attribute on parameter",
            ),
            (
                quote! { #[zlink(rename = fileIndex)] file: u32 },
                "rename value must be a string literal",
            ),
            (quote! { #[zlink] file: u32 }, "expected `#[zlink(...)]`"),
            (
                quote! { #[zlink = "fileIndex"] file: u32 },
                "expected `#[zlink(...)]`",
            ),
        ] {
            let mut method: ImplItemFn = parse_quote! {
                async fn probe(&self, #params) {}
            };
            let mut interface = Some("org.example.probe".to_owned());

            let Err(err) = MethodInfo::extract(&mut method, &mut interface) else {
                panic!("`{params}` must be rejected");
            };
            assert!(err.to_string().contains(message), "{err}");
        }
    }

    #[test]
    fn param_rename_from_a_macro_is_taken() {
        // A `macro_rules` macro passes a literal on in an invisible group, which stays around the
        // value of a `rename` where more follows it in the attribute.
        let name = Group::new(Delimiter::None, quote! { "fileIndex" });
        let mut method: ImplItemFn = parse_quote! {
            async fn probe(&self, #[zlink(rename = #name,)] file: u32) {}
        };
        let mut interface = Some("org.example.probe".to_owned());

        let method = MethodInfo::extract(&mut method, &mut interface).unwrap();
        assert_eq!(method.params[0].wire_name(), "fileIndex");
    }

    #[test]
    fn method_attributes_without_arguments_are_refused() {
        for attr in [quote! { #[zlink] }, quote! { #[zlink = "Probe"] }] {
            let mut method: ImplItemFn = parse_quote! {
                #attr
                async fn probe(&self) {}
            };
            let mut interface = Some("org.example.probe".to_owned());

            let Err(err) = MethodInfo::extract(&mut method, &mut interface) else {
                panic!("`{attr}` must be rejected");
            };
            assert!(
                err.to_string().contains("expected `#[zlink(...)]`"),
                "{err}"
            );
        }
    }

    #[test]
    fn fd_index_is_checked() {
        for (params, message) in [
            (
                quote! { #[zlink(fd_index = 0)] file: u32, #[zlink(fds)] fds: [OwnedFd; 1] },
                "`fd_index` takes no value",
            ),
            (
                quote! { #[zlink(fd_index(file))] file: u32, #[zlink(fds)] fds: [OwnedFd; 1] },
                "`fd_index` takes no value",
            ),
            (
                quote! { file: u32, #[zlink(fds)] fds: [OwnedFd; 1] },
                "needs a parameter marked with `#[zlink(fd_index)]`",
            ),
            (
                quote! { #[zlink(fd_index)] file: u32 },
                "is for a method whose `#[zlink(fds)]` parameter takes an array",
            ),
            (
                quote! { #[zlink(fd_index)] file: u32, #[zlink(fds, fd_index)] fds: [OwnedFd; 1] },
                "is for a parameter of the call, on the wire",
            ),
            (
                quote! {
                    #[zlink(state, fd_index)] state: &State,
                    #[zlink(fd_index)] file: u32,
                    #[zlink(fds)] fds: [OwnedFd; 1]
                },
                "is for a parameter of the call, on the wire",
            ),
        ] {
            let mut method: ImplItemFn = parse_quote! {
                async fn probe(&self, #params) {}
            };
            let mut interface = Some("org.example.probe".to_owned());

            let Err(err) = MethodInfo::extract(&mut method, &mut interface) else {
                panic!("`{params}` must be rejected");
            };
            assert!(err.to_string().contains(message), "{err}");
        }
    }

    #[cfg(feature = "std")]
    #[test]
    fn fd_index_names_the_error() {
        for (params, name) in [
            (
                quote! {
                    #[zlink(fd_index)] input: u32,
                    #[zlink(fd_index)] output: u32,
                    #[zlink(fds)] fds: [OwnedFd; 2]
                },
                "input",
            ),
            (
                quote! {
                    input: u32,
                    #[zlink(fd_index, rename = "outputIndex")] output: u32,
                    #[zlink(fds)] fds: [OwnedFd; 2]
                },
                "outputIndex",
            ),
            (
                quote! {
                    #[zlink(rename = "inputIndex")]
                    #[zlink(fd_index)]
                    input: u32,
                    #[zlink(fds)] fds: [OwnedFd; 1]
                },
                "inputIndex",
            ),
            // An alias of an array: the compiler, not the macro, sees that it is one.
            (
                quote! { #[zlink(fd_index)] file: u32, #[zlink(fds)] fds: Pair },
                "file",
            ),
        ] {
            let mut method: ImplItemFn = parse_quote! {
                async fn probe(&self, #params) {}
            };
            let mut interface = Some("org.example.probe".to_owned());

            let method = MethodInfo::extract(&mut method, &mut interface).unwrap();
            let (fds, wire_name) = method.fds_array_param().unwrap();
            assert_eq!(fds.name, "fds");
            assert_eq!(wire_name, name);
        }
    }

    #[test]
    fn peer_info_params_are_checked() {
        for (params, message) in [
            (
                quote! {
                    #[zlink(peer_info)] a: PeerInfo<'_, Sock>,
                    #[zlink(peer_info)] b: PeerInfo<'_, Sock>
                },
                "at most one `#[zlink(peer_info)]` parameter",
            ),
            (
                quote! { #[zlink(peer_info, fds)] fds: Vec<OwnedFd> },
                "can't be both `#[zlink(peer_info)]` and `#[zlink(fds)]`",
            ),
            (
                quote! { #[zlink(peer_info)] _: PeerInfo<'_, Sock> },
                "must be named by an identifier",
            ),
            (
                quote! { #[zlink(connection)] _: &mut Connection<Sock> },
                "`#[zlink(connection)]` was replaced by `#[zlink(peer_info)]`",
            ),
        ] {
            let mut method: ImplItemFn = parse_quote! {
                async fn probe(&self, #params) {}
            };
            let mut interface = Some("org.example.probe".to_owned());

            let Err(err) = MethodInfo::extract(&mut method, &mut interface) else {
                panic!("`{params}` must be rejected");
            };
            assert!(err.to_string().contains(message), "{err}");
        }
    }

    #[test]
    fn connection_attribute_points_to_peer_info() {
        let mut method: ImplItemFn = parse_quote! {
            async fn probe(&self, #[zlink(connection)] conn: &mut Connection<Sock>) {}
        };
        let mut interface = Some("org.example.probe".to_owned());

        let Err(err) = MethodInfo::extract(&mut method, &mut interface) else {
            panic!("`#[zlink(connection)]` must be rejected");
        };
        assert!(
            err.to_string()
                .starts_with("`#[zlink(connection)]` was replaced by `#[zlink(peer_info)]`"),
            "{err}"
        );
    }

    #[test]
    fn upgrade_cannot_be_combined_with_more_or_return_fds() {
        for (attrs, conflict) in [
            (
                "upgrade, more",
                "upgrade (`upgrade`) and streaming (`more`)",
            ),
            (
                "upgrade, return_fds",
                "upgrade (`upgrade`) and return file descriptors (`return_fds`)",
            ),
        ] {
            let attrs: TokenStream = attrs.parse().unwrap();
            let mut method: ImplItemFn = parse_quote! {
                #[zlink(#attrs)]
                async fn probe(&self) -> Result<Reply, Error> { todo!() }
            };
            let mut interface = Some("org.example.probe".to_owned());

            let Err(err) = MethodInfo::extract(&mut method, &mut interface) else {
                panic!("`{attrs}` must be rejected");
            };

            assert!(
                err.to_string().contains(conflict),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn upgrade_must_return_state_along_with_reply() {
        for output in [
            "",
            "-> ()",
            "-> Reply",
            "-> Result<Reply, Error>",
            "-> Result<(), Error>",
            "-> (Reply, State, u32)",
        ] {
            let output: TokenStream = output.parse().unwrap();
            let mut method: ImplItemFn = parse_quote! {
                #[zlink(upgrade)]
                async fn probe(&self) #output { todo!() }
            };
            let mut interface = Some("org.example.probe".to_owned());

            let Err(err) = MethodInfo::extract(&mut method, &mut interface) else {
                panic!("`{output}` must be rejected");
            };

            // Both forms are named.
            let err = err.to_string();
            assert!(
                err.contains("`(Reply, State)`") && err.contains("`Result<(Reply, State), Error>`"),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn upgrade_reply_is_split_from_state() {
        for (output, reply, state, returns_result) in [
            ("(Reply, State)", Some("Reply"), "State", false),
            ("((), State)", None, "State", false),
            (
                "Result<(Reply, State), Error>",
                Some("Reply"),
                "State",
                true,
            ),
            ("Result<((), State), Error>", None, "State", true),
            // Only one level of tuple is split.
            ("(Reply, (u8, bool))", Some("Reply"), "(u8,bool)", false),
        ] {
            let output: Type = syn::parse_str(output).unwrap();
            let mut method: ImplItemFn = parse_quote! {
                #[zlink(upgrade)]
                async fn probe(&self) -> #output { todo!() }
            };
            let mut interface = Some("org.example.probe".to_owned());

            let method = MethodInfo::extract(&mut method, &mut interface).unwrap();

            // Only the reply is described and serialized.
            assert!(method.is_upgrade);
            assert_eq!(compact(method.return_type).as_deref(), reply);
            assert_eq!(compact(method.upgrade_state).as_deref(), Some(state));
            assert_eq!(method.returns_result, returns_result);
        }
    }

    /// Validation must judge the same string `ParamInfo::wire_name` does, or a raw ident slips past
    /// it and reaches the IDL unraw'd as `_foo`. Both spellings resolve to `_foo`, which the field
    /// grammar rejects at its first character.
    #[test]
    fn underscore_prefixed_params_rejected_raw_or_not() {
        for src in ["_foo: String", "r#_foo: String"] {
            let param: FnArg = syn::parse_str(src).unwrap();
            let mut method: ImplItemFn = parse_quote! {
                async fn probe(&self, #param) -> Result<Reply, Error> { todo!() }
            };
            let mut interface = Some("org.example.probe".to_owned());

            let Err(err) = MethodInfo::extract(&mut method, &mut interface) else {
                panic!("`{src}` must be rejected: it reaches the IDL as `_foo`");
            };

            let err = err.to_string();
            assert!(
                err.contains("`_foo`") && err.contains("parameter name"),
                "message must name the offending parameter: {err}"
            );
            assert!(
                err.contains("rename"),
                "message must point at the `rename` escape hatch: {err}"
            );
        }
    }

    // The tokens of `ty` without any whitespace, so that how they're spaced doesn't matter.
    fn compact(ty: Option<Type>) -> Option<String> {
        ty.map(|ty| ty.to_token_stream().to_string().replace(' ', ""))
    }
}
