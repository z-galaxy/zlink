use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Attribute, Error, Type, TypeGroup, TypeParen};
#[cfg(any(feature = "proxy", feature = "service"))]
use syn::{Expr, ExprLit, Lit, LitStr, Meta, Token, punctuated::Punctuated};
#[cfg(feature = "introspection")]
use syn::{GenericArgument, PathArguments};

/// Parse the crate path from attributes, defaulting to `::zlink`.
///
/// Looks for `#[zlink(crate = "...")]` attribute and uses the specified crate path.
/// If no such attribute is found, defaults to `::zlink`.
///
/// # Examples
///
/// ```ignore
/// #[derive(Type)]
/// #[zlink(crate = "crate")]
/// struct MyStruct;
/// ```
pub(crate) fn parse_crate_path(attrs: &[Attribute]) -> Result<TokenStream2, Error> {
    for attr in attrs {
        if attr.path().is_ident("zlink") {
            let mut result = None;
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("crate") {
                    let value = meta.value()?;
                    let lit_str: syn::LitStr = value.parse()?;
                    let crate_path = lit_str.value();
                    result = Some(syn::parse_str(&crate_path)?);
                } else {
                    skip_unknown_meta(&meta)?;
                }
                Ok(())
            })?;

            if let Some(path) = result {
                return Ok(path);
            }
        }
    }
    // Default to ::zlink
    Ok(quote! { ::zlink })
}

/// The expression that collects the file descriptors in `fds`, any collection of anything that
/// converts into `Fd`, into the `Vec<Fd>` that a `HandleResult` or a `ReplyStreamItem` carries.
#[cfg(feature = "service")]
pub(crate) fn collect_fds(fds: TokenStream2, crate_path: &TokenStream2) -> TokenStream2 {
    let fds = convert_fds(fds, crate_path);

    quote! { ::core::iter::Iterator::collect::<::std::vec::Vec<_>>(#fds) }
}

/// `reply` along with no file descriptors, as a `HandleResult` or a `ReplyStreamItem` holds it.
#[cfg(feature = "service")]
pub(crate) fn without_fds(reply: TokenStream2) -> TokenStream2 {
    #[cfg(feature = "std")]
    let reply = quote! { (#reply, ::std::vec::Vec::new()) };

    reply
}

/// The expression that converts the file descriptors in `fds`, any collection of anything that
/// converts into `Fd`, into the iterator of `Fd`s that the methods that send file descriptors take.
#[cfg(any(all(feature = "proxy", feature = "std"), feature = "service"))]
pub(crate) fn convert_fds(fds: TokenStream2, crate_path: &TokenStream2) -> TokenStream2 {
    quote! {
        ::core::iter::Iterator::map(
            ::core::iter::IntoIterator::into_iter(#fds),
            #crate_path::Fd::from,
        )
    }
}

/// Consume an unknown `#[zlink(..)]` key's payload so the surrounding walk can continue.
///
/// Keys come in three shapes: bare (`borrow`), name-value (`crate = "x"`) and list (`foo(..)`).
/// Bare keys have no payload to consume, so peeking first avoids failing the whole walk.
pub(crate) fn skip_unknown_meta(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<()> {
    if meta.input.peek(syn::Token![=]) {
        let value = meta.value()?;
        let _: syn::Expr = value.parse()?;
    } else if meta.input.peek(syn::token::Paren) {
        let content;
        syn::parenthesized!(content in meta.input);
        let _: proc_macro2::TokenStream = content.parse()?;
    }

    Ok(())
}

/// Take the `zlink` attributes out of a list of attributes, and hand out their arguments together,
/// as those of a single attribute, so that an argument repeated in two of them is a duplicate.
///
/// Fails on an attribute that has no list of arguments, or whose arguments don't parse, so that a
/// mistake in one of them isn't taken for the absence of all of them.
#[cfg(any(feature = "proxy", feature = "service"))]
pub(crate) fn extract_zlink_attrs(
    attrs: &mut Vec<Attribute>,
) -> Result<Punctuated<Meta, Token![,]>, Error> {
    let mut meta_items = Punctuated::new();
    for attr in attrs.extract_if(.., |attr| attr.path().is_ident("zlink")) {
        let Meta::List(list) = &attr.meta else {
            return Err(Error::new_spanned(&attr, "expected `#[zlink(...)]`"));
        };
        meta_items.extend(list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?);
    }

    Ok(meta_items)
}

/// Parse a rename value from an expression.
///
/// The literal is kept, not just its value, so a bad name can be reported against the span the
/// user wrote it at.
///
/// A `macro_rules` macro passes a literal on in an invisible group, which stays around the value
/// where more follows it in the attribute, as in `#[zlink(rename = $name, oneway)]`, so the value
/// is taken out of its groups first.
#[cfg(any(feature = "proxy", feature = "service"))]
pub(crate) fn parse_rename_value(expr: &Expr) -> Result<Option<LitStr>, Error> {
    let mut value = expr;
    while let Expr::Group(group) = value {
        value = &group.expr;
    }

    match value {
        Expr::Lit(ExprLit {
            lit: Lit::Str(lit_str),
            ..
        }) => Ok(Some(lit_str.clone())),
        _ => Err(Error::new_spanned(
            expr,
            "rename value must be a string literal",
        )),
    }
}

/// `ty` out of the invisible group that a `macro_rules` macro puts around a type that it passes on,
/// and out of parentheses.
#[cfg(any(feature = "proxy", feature = "service"))]
pub(crate) fn ungrouped(ty: &Type) -> &Type {
    match ty {
        Type::Group(TypeGroup { elem, .. }) | Type::Paren(TypeParen { elem, .. }) => {
            ungrouped(elem)
        }
        _ => ty,
    }
}

/// Extract the lines of the doc comments from attributes.
///
/// A comment in the IDL has a single line, which starts with a space after its `#`, so each line is
/// without the one that follows its `///`.
#[cfg(feature = "introspection")]
pub(crate) fn extract_doc_comments(attrs: &[Attribute]) -> Vec<String> {
    let mut comments = Vec::new();

    for attr in attrs {
        if attr.path().is_ident("doc") {
            // Try different parsing methods
            if let Ok(lit_str) = attr.parse_args::<syn::LitStr>() {
                comments.extend(comment_lines(&lit_str.value()));
            } else if let syn::Meta::NameValue(meta_name_value) = &attr.meta
                && let syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(lit_str),
                    ..
                }) = &meta_name_value.value
            {
                comments.extend(comment_lines(&lit_str.value()));
            }
        }
    }

    comments
}

/// The type of a field of `self_type`, in a form that's also valid outside of the declaration of
/// `self_type`: with all lifetimes elided, and with `self_type` in place of `Self`.
#[cfg(feature = "introspection")]
pub(crate) fn standalone_type(ty: &Type, self_type: &Type) -> Type {
    match ty {
        Type::Reference(type_ref) => Type::Reference(syn::TypeReference {
            attrs: type_ref.attrs.clone(),
            and_token: type_ref.and_token,
            lifetime: None,
            mutability: type_ref.mutability,
            elem: Box::new(standalone_type(&type_ref.elem, self_type)),
        }),
        Type::Path(type_path) if type_path.path.is_ident("Self") => {
            standalone_type(self_type, self_type)
        }
        Type::Path(type_path) => {
            let mut new_type_path = type_path.clone();
            if let Some(ref mut qself) = new_type_path.qself {
                *qself.ty = standalone_type(&qself.ty, self_type);
            }
            for segment in &mut new_type_path.path.segments {
                match &mut segment.arguments {
                    PathArguments::AngleBracketed(args) => {
                        // Filter out lifetime arguments and recursively process type arguments
                        let mut new_args = syn::punctuated::Punctuated::new();
                        for arg in args.args.iter() {
                            match arg {
                                GenericArgument::Type(ty) => {
                                    new_args.push(GenericArgument::Type(standalone_type(
                                        ty, self_type,
                                    )));
                                }
                                GenericArgument::Lifetime(_) => {
                                    // Replace with elided lifetime '_
                                    new_args.push(GenericArgument::Lifetime(syn::Lifetime::new(
                                        "'_",
                                        proc_macro2::Span::call_site(),
                                    )));
                                }
                                other => {
                                    new_args.push(other.clone());
                                }
                            }
                        }
                        args.args = new_args;
                    }
                    PathArguments::Parenthesized(args) => {
                        for input in &mut args.inputs {
                            input.ty = standalone_type(&input.ty, self_type);
                        }
                        if let syn::ReturnType::Type(_, ref mut output) = args.output {
                            **output = standalone_type(output, self_type);
                        }
                    }
                    PathArguments::None => {}
                }
            }
            Type::Path(new_type_path)
        }
        Type::Tuple(type_tuple) => {
            let mut new_type_tuple = type_tuple.clone();
            for elem in &mut new_type_tuple.elems {
                *elem = standalone_type(elem, self_type);
            }
            Type::Tuple(new_type_tuple)
        }
        Type::Array(type_array) => {
            let mut new_type_array = type_array.clone();
            *new_type_array.elem = standalone_type(&type_array.elem, self_type);
            Type::Array(new_type_array)
        }
        Type::Slice(type_slice) => {
            let mut new_type_slice = type_slice.clone();
            *new_type_slice.elem = standalone_type(&type_slice.elem, self_type);
            Type::Slice(new_type_slice)
        }
        Type::Ptr(type_ptr) => {
            let mut new_type_ptr = type_ptr.clone();
            *new_type_ptr.elem = standalone_type(&type_ptr.elem, self_type);
            Type::Ptr(new_type_ptr)
        }
        Type::Group(type_group) => {
            let mut new_type_group = type_group.clone();
            *new_type_group.elem = standalone_type(&type_group.elem, self_type);
            Type::Group(new_type_group)
        }
        Type::Paren(type_paren) => {
            let mut new_type_paren = type_paren.clone();
            *new_type_paren.elem = standalone_type(&type_paren.elem, self_type);
            Type::Paren(new_type_paren)
        }
        // For types that don't contain other types or lifetimes, return as-is
        Type::FnPtr(_)
        | Type::ImplTrait(_)
        | Type::Infer(_)
        | Type::Macro(_)
        | Type::Never(_)
        | Type::TraitObject(_)
        | Type::Verbatim(_) => ty.clone(),

        // Handle any new types added to syn that we haven't covered
        _ => ty.clone(),
    }
}

/// Check if a type is `Option<T>`.
/// Handles `Option`, `std::option::Option`, and `core::option::Option`.
#[cfg(feature = "proxy")]
pub(crate) fn is_option_type(ty: &Type) -> bool {
    let Type::Path(type_path) = ungrouped(ty) else {
        return false;
    };

    let path = &type_path.path;

    // Check if this is a single segment (just "Option")
    if path.segments.len() == 1 {
        return path.segments.first().unwrap().ident == "Option";
    }

    // Check for multi-segment paths like std::option::Option or core::option::Option
    if path.segments.len() >= 2 {
        let segments: Vec<_> = path.segments.iter().map(|s| s.ident.to_string()).collect();
        let path_str = segments.join("::");

        return path_str == "std::option::Option"
            || path_str == "core::option::Option"
            || path_str.ends_with("::std::option::Option")
            || path_str.ends_with("::core::option::Option");
    }

    false
}

/// Convert all lifetimes in a type to a specific target lifetime.
/// This is useful for generating synthetic lifetimes in macro expansions.
///
/// A type keeps a `'static` argument: a method that takes a `Cow<'static, str>` needs one that owns
/// its string, and that's what a call is deserialized into.
#[cfg(feature = "service")]
pub(crate) fn convert_type_lifetimes(ty: &Type, target_lifetime: &str) -> Type {
    let target_lt: syn::Lifetime = syn::parse_str(target_lifetime).unwrap();

    match ty {
        Type::Reference(type_ref) => {
            let elem = convert_type_lifetimes(&type_ref.elem, target_lifetime);
            Type::Reference(syn::TypeReference {
                attrs: type_ref.attrs.clone(),
                and_token: type_ref.and_token,
                lifetime: Some(target_lt),
                mutability: type_ref.mutability,
                elem: Box::new(elem),
            })
        }
        Type::Path(type_path) => {
            let mut new_path = type_path.clone();
            for segment in &mut new_path.path.segments {
                let syn::PathArguments::AngleBracketed(args) = &mut segment.arguments else {
                    continue;
                };
                let mut new_args = args.clone();
                new_args.args = args
                    .args
                    .iter()
                    .map(|arg| match arg {
                        syn::GenericArgument::Type(inner_ty) => syn::GenericArgument::Type(
                            convert_type_lifetimes(inner_ty, target_lifetime),
                        ),
                        syn::GenericArgument::Lifetime(lifetime) if lifetime.ident != "static" => {
                            syn::GenericArgument::Lifetime(target_lt.clone())
                        }
                        _ => arg.clone(),
                    })
                    .collect();
                segment.arguments = syn::PathArguments::AngleBracketed(new_args);
            }
            Type::Path(new_path)
        }
        Type::Slice(type_slice) => {
            let elem = convert_type_lifetimes(&type_slice.elem, target_lifetime);
            Type::Slice(syn::TypeSlice {
                attrs: type_slice.attrs.clone(),
                bracket_token: type_slice.bracket_token,
                elem: Box::new(elem),
            })
        }
        Type::Array(type_array) => {
            let elem = convert_type_lifetimes(&type_array.elem, target_lifetime);
            Type::Array(syn::TypeArray {
                attrs: type_array.attrs.clone(),
                bracket_token: type_array.bracket_token,
                elem: Box::new(elem),
                semi_token: type_array.semi_token,
                len: type_array.len.clone(),
            })
        }
        Type::Tuple(type_tuple) => {
            let elems = type_tuple
                .elems
                .iter()
                .map(|elem| convert_type_lifetimes(elem, target_lifetime))
                .collect();
            Type::Tuple(syn::TypeTuple {
                attrs: type_tuple.attrs.clone(),
                paren_token: type_tuple.paren_token,
                elems,
            })
        }
        // A `macro_rules` macro passes a type on in an invisible group.
        Type::Group(type_group) => {
            let elem = convert_type_lifetimes(&type_group.elem, target_lifetime);
            Type::Group(TypeGroup {
                attrs: type_group.attrs.clone(),
                group_token: type_group.group_token,
                elem: Box::new(elem),
            })
        }
        Type::Paren(type_paren) => {
            let elem = convert_type_lifetimes(&type_paren.elem, target_lifetime);
            Type::Paren(TypeParen {
                attrs: type_paren.attrs.clone(),
                paren_token: type_paren.paren_token,
                elem: Box::new(elem),
            })
        }
        _ => ty.clone(),
    }
}

/// Check if a boolean zlink attribute with a specific key is present.
///
/// For example, check for `#[zlink(borrow)]` by calling with key "borrow".
/// Returns true if the attribute is found.
pub(crate) fn has_zlink_bool_attr(attrs: &[Attribute], key: &str) -> bool {
    for attr in attrs {
        if !attr.path().is_ident("zlink") {
            continue;
        }

        let mut found = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident(key) {
                found = true;
            } else {
                skip_unknown_meta(&meta)?;
            }
            Ok(())
        });

        if found {
            return true;
        }
    }
    false
}

/// The lines of a doc comment, each without the space that it starts with, if any.
#[cfg(feature = "introspection")]
fn comment_lines(doc: &str) -> impl Iterator<Item = String> {
    doc.split('\n')
        .map(|line| line.strip_prefix(' ').unwrap_or(line).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    #[cfg(feature = "introspection")]
    #[test]
    fn crate_path_after_valueless_key() {
        let attr: Attribute = parse_quote!(#[zlink(borrow, crate = "crate")]);
        let path = parse_crate_path(&[attr]).unwrap();
        assert_eq!(path.to_string(), "crate");
    }
}
