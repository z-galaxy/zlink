#[cfg(feature = "introspection")]
use proc_macro2::Span;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Attribute, Error, LitStr, Type, TypeGroup, TypeParen};
#[cfg(any(feature = "proxy", feature = "service"))]
use syn::{Expr, ExprLit, Lit, Meta, Token, punctuated::Punctuated};
#[cfg(feature = "introspection")]
use syn::{GenericArgument, Lifetime, PathArguments, TypeArray, TypePtr, TypeSlice};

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
    match parse_zlink_lit_str(attrs, "crate")? {
        Some(path) => syn::parse_str(&path.value()),
        None => Ok(quote! { ::zlink }),
    }
}

/// The string value of `#[zlink(<key> = "...")]`, if present.
///
/// Parse errors are reported rather than swallowed, so that a mistake in an attribute isn't taken
/// for its absence.
pub(crate) fn parse_zlink_lit_str(attrs: &[Attribute], key: &str) -> Result<Option<LitStr>, Error> {
    let mut result = None;

    for attr in attrs {
        if !attr.path().is_ident("zlink") {
            continue;
        }

        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident(key) {
                let lit: LitStr = meta.value()?.parse()?;
                if result.is_some() {
                    return Err(meta.error(format!("duplicate `{key}` attribute")));
                }
                result = Some(lit);
            } else {
                skip_unknown_meta(&meta)?;
            }

            Ok(())
        })?;
    }

    Ok(result)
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
/// `self_type`: with its lifetimes elided, and with `self_type` in place of `Self`, as
/// [`rewrite_type`] does it.
#[cfg(feature = "introspection")]
pub(crate) fn standalone_type(ty: &Type, self_type: &Type) -> Type {
    let mut ty = ty.clone();
    rewrite_type(
        &mut ty,
        &Lifetime::new("'_", Span::call_site()),
        Some(self_type),
    );

    ty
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

/// `ty` with its lifetimes, elided ones included, turned into `target_lifetime`, as
/// [`rewrite_type`] does it.
#[cfg(feature = "service")]
pub(crate) fn convert_type_lifetimes(ty: &Type, target_lifetime: &str) -> Type {
    let mut ty = ty.clone();
    rewrite_type(
        &mut ty,
        &Lifetime::new(target_lifetime, Span::call_site()),
        None,
    );

    ty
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

/// Turn the lifetimes in `ty`, elided ones included, into `lifetime`, and `Self` into `self_type`,
/// if given.
///
/// A type keeps a `'static` argument: a method that takes a `Cow<'static, str>` needs one that owns
/// its string, and that's what a call is deserialized into.
///
/// A `macro_rules` macro passes a type on in an invisible group, which is a type of its own here.
#[cfg(feature = "introspection")]
fn rewrite_type(ty: &mut Type, lifetime: &Lifetime, self_type: Option<&Type>) {
    if let Type::Path(path) = &*ty
        && path.path.is_ident("Self")
        && let Some(self_type) = self_type
    {
        *ty = self_type.clone();
    }

    match ty {
        Type::Reference(reference) => {
            reference.lifetime = Some(lifetime.clone());
            rewrite_type(&mut reference.elem, lifetime, self_type);
        }
        Type::Path(path) => {
            if let Some(qself) = &mut path.qself {
                rewrite_type(&mut qself.ty, lifetime, self_type);
            }
            for segment in &mut path.path.segments {
                let PathArguments::AngleBracketed(args) = &mut segment.arguments else {
                    continue;
                };
                for arg in &mut args.args {
                    match arg {
                        GenericArgument::Type(ty) => rewrite_type(ty, lifetime, self_type),
                        GenericArgument::Lifetime(arg) if arg.ident != "static" => {
                            *arg = lifetime.clone()
                        }
                        _ => {}
                    }
                }
            }
        }
        Type::Tuple(tuple) => {
            for elem in &mut tuple.elems {
                rewrite_type(elem, lifetime, self_type);
            }
        }
        Type::Array(TypeArray { elem, .. })
        | Type::Group(TypeGroup { elem, .. })
        | Type::Paren(TypeParen { elem, .. })
        | Type::Ptr(TypePtr { elem, .. })
        | Type::Slice(TypeSlice { elem, .. }) => rewrite_type(elem, lifetime, self_type),
        _ => {}
    }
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
