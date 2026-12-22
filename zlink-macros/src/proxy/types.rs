use proc_macro2::TokenStream;
use quote::quote;
use syn::{Attribute, Error, FnArg, Meta, Pat};

use super::utils::{
    ParamAttrs, convert_to_single_lifetime, extract_zlink_attrs, parse_rename_value,
    resolve_serialized_name, type_contains_lifetime,
};
use crate::utils::is_option_type;

/// Attributes that can be applied to proxy methods via #[zlink(...)].
#[derive(Default)]
pub(super) struct MethodAttrs {
    /// Rename the method for the Varlink call.
    pub rename: Option<syn::LitStr>,
    /// Method returns a stream of responses.
    pub is_streaming: bool,
    /// Method is one-way (fire and forget).
    pub is_oneway: bool,
    /// Method asks for the connection to be upgraded to another protocol.
    pub is_upgrade: bool,
    /// Method returns file descriptors.
    pub return_fds: bool,
}

impl MethodAttrs {
    /// Extract method attributes from a method's attribute list.
    pub(super) fn extract(attrs: &mut Vec<Attribute>) -> Result<Self, Error> {
        let mut method_attrs = Self::default();

        for meta in extract_zlink_attrs(attrs)? {
            match &meta {
                Meta::NameValue(nv) if nv.path.is_ident("rename") => {
                    if method_attrs.rename.is_some() {
                        return Err(Error::new_spanned(&meta, "duplicate `rename` attribute"));
                    }
                    method_attrs.rename = parse_rename_value(&nv.value)?;
                }
                Meta::Path(path) if path.is_ident("more") => {
                    if method_attrs.is_streaming {
                        return Err(Error::new_spanned(&meta, "duplicate `more` attribute"));
                    }
                    method_attrs.is_streaming = true;
                }
                Meta::Path(path) if path.is_ident("oneway") => {
                    if method_attrs.is_oneway {
                        return Err(Error::new_spanned(&meta, "duplicate `oneway` attribute"));
                    }
                    method_attrs.is_oneway = true;
                }
                Meta::Path(path) if path.is_ident("upgrade") => {
                    if method_attrs.is_upgrade {
                        return Err(Error::new_spanned(&meta, "duplicate `upgrade` attribute"));
                    }
                    method_attrs.is_upgrade = true;
                }
                Meta::Path(path) if path.is_ident("return_fds") => {
                    if method_attrs.return_fds {
                        return Err(Error::new_spanned(
                            &meta,
                            "duplicate `return_fds` attribute",
                        ));
                    }
                    method_attrs.return_fds = true;
                }
                _ => {
                    return Err(Error::new_spanned(&meta, "unknown zlink attribute"));
                }
            }
        }

        Ok(method_attrs)
    }
}

/// Information about a method argument.
pub(super) struct ArgInfo<'a> {
    pub name: &'a syn::Ident,
    pub ty_for_params: syn::Type,
    pub has_lifetime: bool,
    pub is_optional: bool,
    pub serialized_name: Option<String>,
    pub is_fds: bool,
}

impl<'a> ArgInfo<'a> {
    /// Extract the information about the arguments of `method`, all but its receiver, given the
    /// attributes of its parameters, by name, which `extract_param_attrs` took out of them.
    pub(super) fn extract(
        method: &'a syn::TraitItemFn,
        param_attrs_map: &std::collections::HashMap<String, ParamAttrs>,
        rename_all: Option<crate::naming::RenameAll>,
    ) -> Result<Vec<Self>, Error> {
        let has_explicit_lifetimes = method.sig.generics.lifetimes().next().is_some();

        method
            .sig
            .inputs
            .iter()
            .skip(1)
            .filter_map(|arg| {
                let FnArg::Typed(pat_type) = arg else {
                    return None;
                };
                let Pat::Ident(pat_ident) = &*pat_type.pat else {
                    return None;
                };

                let name = &pat_ident.ident;
                let ty = &pat_type.ty;

                // Get pre-extracted parameter attributes
                let param_attrs = param_attrs_map.get(&name.to_string());
                let serialized_name = match resolve_serialized_name(name, param_attrs, rename_all) {
                    Ok(serialized_name) => serialized_name,
                    Err(err) => return Some(Err(err)),
                };
                let is_fds = param_attrs.map(|attrs| attrs.is_fds).unwrap_or(false);

                // Check if the type is optional
                let is_optional = is_option_type(ty);

                // Only convert to single lifetime if there are no explicit lifetimes
                let ty_for_params = if has_explicit_lifetimes {
                    (**ty).clone()
                } else {
                    convert_to_single_lifetime(ty)
                };

                // Check if this argument has lifetimes
                let has_lifetime = type_contains_lifetime(&ty_for_params);

                Some(Ok(ArgInfo {
                    name,
                    ty_for_params,
                    is_optional,
                    has_lifetime,
                    serialized_name,
                    is_fds,
                }))
            })
            .collect()
    }

    /// The serde attributes of the field that the argument goes in: the name of the parameter,
    /// where it isn't that of the field, and, for an optional argument, that the parameter is left
    /// out of the call while it's `None`, as a service that doesn't have it, such as one of an
    /// earlier version of its interface, refuses it, even as `null`.
    pub(super) fn serde_attrs(&self) -> TokenStream {
        if let Some(ref renamed) = self.serialized_name {
            if self.is_optional {
                quote! { #[serde(rename = #renamed, skip_serializing_if = "Option::is_none")] }
            } else {
                quote! { #[serde(rename = #renamed)] }
            }
        } else if self.is_optional {
            quote! { #[serde(skip_serializing_if = "Option::is_none")] }
        } else {
            quote! {}
        }
    }
}
