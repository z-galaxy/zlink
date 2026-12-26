use proc_macro2::TokenStream;
use quote::quote;
use syn::{Attribute, Error, FnArg, Meta, Pat};

use super::utils::{ParamAttrs, resolve_serialized_name};
use crate::utils::{extract_zlink_attrs, is_option_type, parse_rename_value};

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

    /// The setters of the flags of the calls of the method, such as `.set_oneway(true)`.
    pub(super) fn call_flags(&self) -> TokenStream {
        [
            (self.is_streaming, quote! { .set_more(true) }),
            (self.is_oneway, quote! { .set_oneway(true) }),
            (self.is_upgrade, quote! { .set_upgrade(true) }),
            // Has the connection receive the file descriptors of the replies.
            (self.return_fds, quote! { .set_return_fds(true) }),
        ]
        .into_iter()
        .filter_map(|(is_set, setter)| is_set.then_some(setter))
        .collect()
    }
}

/// Information about a method argument.
pub(super) struct ArgInfo<'a> {
    pub name: &'a syn::Ident,
    pub ty: &'a syn::Type,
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
                let ty = &*pat_type.ty;

                // Get pre-extracted parameter attributes
                let param_attrs = param_attrs_map.get(&name.to_string());
                let serialized_name = match resolve_serialized_name(name, param_attrs, rename_all) {
                    Ok(serialized_name) => serialized_name,
                    Err(err) => return Some(Err(err)),
                };
                let is_fds = param_attrs.map(|attrs| attrs.is_fds).unwrap_or(false);

                // Check if the type is optional
                let is_optional = is_option_type(ty);

                Some(Ok(ArgInfo {
                    name,
                    ty,
                    is_optional,
                    serialized_name,
                    is_fds,
                }))
            })
            .collect()
    }

    /// The argument, for the signatures of the methods of chains.
    pub(super) fn arg(&self) -> TokenStream {
        let Self { name, ty, .. } = self;

        quote! { #name: #ty }
    }

    /// The field that the argument goes in, whose type is the type parameter `ty`, or an `Option`
    /// of it for an optional argument.
    ///
    /// The field of an optional argument is left out of the call while it's `None`, as a service
    /// that doesn't have the parameter, such as one of an earlier version of its interface, refuses
    /// it, even as `null`.
    pub(super) fn field(&self, ty: &syn::Ident) -> TokenStream {
        let name = self.name;
        let rename = self
            .serialized_name
            .as_ref()
            .map(|renamed| quote! { #[serde(rename = #renamed)] });
        if self.is_optional {
            quote! {
                #rename
                #[serde(skip_serializing_if = "Option::is_none")]
                #name: Option<#ty>
            }
        } else {
            quote! {
                #rename
                #name: #ty
            }
        }
    }
}
