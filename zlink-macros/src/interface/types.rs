//! Types used in the processing of the `interface` attribute macro.

use syn::{FnArg, Ident, LitStr, Pat, Token, Type, TypeReference};

use crate::utils::ungrouped;

/// Information about a method parameter.
#[derive(Clone)]
pub(super) struct ParamInfo {
    /// The parameter name.
    pub name: Ident,
    /// The `mut` of the parameter's binding, if it has one.
    pub mutability: Option<Token![mut]>,
    /// The parameter type, out of the invisible group that a `macro_rules` macro passes it on in.
    pub ty: Type,
    /// The serialized name (from `#[zlink(rename = "...")]`). The literal is kept, not just its
    /// value, so a bad wire name can be reported against the span the user wrote it at.
    pub serialized_name: Option<LitStr>,
    /// Whether this parameter is marked with `#[zlink(peer_info)]`.
    pub is_peer_info: bool,
    /// Whether this parameter is marked with `#[zlink(fds)]`.
    pub is_fds: bool,
    /// Whether this parameter is marked with `#[zlink(fd_index)]`, as one that references the file
    /// descriptors of the call by their index.
    pub is_fd_index: bool,
    /// Whether this is the `more` parameter for streaming methods.
    pub is_more: bool,
    /// Whether this parameter is marked with `#[zlink(state)]`.
    pub is_state: bool,
}

impl ParamInfo {
    /// Whether the parameter is one of the call's, i-e it is on the wire and in the IDL.
    ///
    /// The other parameters get what the service has rather than what the caller sent: the
    /// peer info, the `more` flag of the call, the file descriptors or the shared state.
    pub(super) fn is_serialized(&self) -> bool {
        !self.is_peer_info && !self.is_more && !self.is_fds && !self.is_state
    }

    /// The reference type of a `#[zlink(state)]` parameter, `&T` or `&mut T`.
    ///
    /// `None` for the other parameters. The type of a state parameter is checked to be a reference
    /// when the method is parsed.
    pub(super) fn state_reference(&self) -> Option<&TypeReference> {
        match &self.ty {
            Type::Reference(reference) if self.is_state => Some(reference),
            _ => None,
        }
    }

    /// The parameter name used on the wire (and in the IDL).
    ///
    /// This is the explicit `#[zlink(rename = "...")]` name if provided, the unraw'd Rust
    /// parameter name otherwise. Unrawing is what keeps the IDL and the wire in agreement: serde
    /// unraws the name it deserializes, so an `r#`-prefixed IDL name would advertise a parameter
    /// the method could never accept.
    pub(super) fn wire_name(&self) -> String {
        match &self.serialized_name {
            Some(name) => name.value(),
            None => crate::naming::unraw(&self.name),
        }
    }

    /// Extract parameter information from a function argument.
    pub(super) fn from_fn_arg(arg: &FnArg) -> Option<Self> {
        let FnArg::Typed(pat_type) = arg else {
            return None;
        };
        let Pat::Ident(pat_ident) = &*pat_type.pat else {
            return None;
        };

        Some(Self {
            name: pat_ident.ident.clone(),
            mutability: pat_ident.mutability,
            ty: ungrouped(&pat_type.ty).clone(),
            serialized_name: None,
            is_peer_info: false,
            is_fds: false,
            is_fd_index: false,
            is_more: false,
            is_state: false,
        })
    }
}
