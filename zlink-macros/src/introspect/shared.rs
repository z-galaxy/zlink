use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{DataEnum, Error, Fields, FieldsNamed, FieldsUnnamed, Type};

use crate::{
    naming::{self, RenameAll},
    utils,
};

/// The slice of `Comment`s that holds `comments`.
pub(crate) fn comments_expr(comments: &[String], crate_path: &TokenStream2) -> TokenStream2 {
    quote! { &[#(&#crate_path::idl::Comment::new(#comments)),*] }
}

/// The expression that builds a `TypeName` from a name that was validated at compile time.
///
/// The macros check every name when they expand, so the code they generate doesn't check it again:
/// it builds the name without validating it.
pub(crate) fn type_name_expr(name: &str, crate_path: &TokenStream2) -> TokenStream2 {
    quote! { #crate_path::names::TypeName::from_static_str_unchecked(#name) }
}

/// The expression that builds a `FieldName` from a name that was validated at compile time.
///
/// The macros check every name when they expand, so the code they generate doesn't check it again:
/// it builds the name without validating it.
pub(crate) fn field_name_expr(name: &str, crate_path: &TokenStream2) -> TokenStream2 {
    quote! { #crate_path::names::FieldName::from_static_str_unchecked(#name) }
}

/// The slice, of type `&'static [&'static Field<'static>]`, that holds the `fields` of
/// `self_type`, which they can refer to as `Self`.
pub(super) fn fields_expr(
    fields: &Fields,
    self_type: &Type,
    crate_path: &TokenStream2,
    rename_all: Option<RenameAll>,
) -> Result<TokenStream2, Error> {
    let named = match fields {
        Fields::Named(FieldsNamed { named, .. }) => named,
        Fields::Unnamed(FieldsUnnamed { unnamed, .. }) => {
            return Err(Error::new_spanned(
                unnamed,
                "Only named fields are supported",
            ));
        }
        // Unit structs have no fields.
        Fields::Unit => return Ok(quote! { &[] }),
    };

    let mut checks = Vec::new();
    // The fields come in groups where some of them are flattened: the ones that each flattened
    // field stands for, and the ones between two of those. `fields` are the ones after the last
    // flattened field, so all of them if there is none.
    let mut groups = Vec::new();
    let mut fields = Vec::new();

    for field in named {
        let field_name = field
            .ident
            .as_ref()
            .ok_or_else(|| Error::new_spanned(field, "Field must have a name"))?;

        match crate::attr_mode::field_mode(&field.attrs, field_name)? {
            crate::attr_mode::FieldMode::Skip => continue,
            crate::attr_mode::FieldMode::Flatten => {
                let field_type = utils::standalone_type(&field.ty, self_type);
                // Specific, field-named compile error when the target is not an inline object.
                // Fires at const-eval alongside `object_fields`'s generic panic;
                // this one names the field.
                let msg = format!(
                    "#[zlink(flatten)] on field `{}`: its type must be an inline object \
                     type (a `#[derive(Type)]` struct); named custom types and scalars \
                     are not supported",
                    naming::unraw(field_name),
                );
                checks.push(quote! {
                    const _: () = {
                        if <#field_type as #crate_path::introspect::Type>::TYPE
                            .as_object()
                            .is_none()
                        {
                            ::core::panic!(#msg);
                        }
                    };
                });
                groups.push(quote! { &[#(#fields),*] });
                fields.clear();
                groups.push(quote! {
                    #crate_path::idl::flatten::object_fields(
                        <#field_type as #crate_path::introspect::Type>::TYPE
                    )
                });
            }
            crate::attr_mode::FieldMode::Normal => {
                let field_type = utils::standalone_type(&field.ty, self_type);
                let field_name_str = naming::field_name(&field.attrs, field_name, rename_all)?;
                let field_name_expr = field_name_expr(&field_name_str, crate_path);

                let comments =
                    comments_expr(&utils::extract_doc_comments(&field.attrs), crate_path);

                fields.push(quote! {
                    &#crate_path::idl::Field::new(
                        #field_name_expr,
                        <#field_type as #crate_path::introspect::Type>::TYPE,
                        #comments
                    )
                });
            }
        }
    }

    if groups.is_empty() {
        return Ok(quote!({
            static __FIELDS: &[&#crate_path::idl::Field<'static>] = &[#(#fields),*];
            __FIELDS
        }));
    }

    Ok(quote!({
        #(#checks)*
        const __GROUPS: &[&[&#crate_path::idl::Field<'static>]] =
            &[#(#groups,)* &[#(#fields),*]];
        const __N: usize = #crate_path::idl::flatten::total_field_count(__GROUPS);
        static __FIELDS: [&#crate_path::idl::Field<'static>; __N] =
            #crate_path::idl::flatten::concat_fields::<__N>(__GROUPS);
        &__FIELDS
    }))
}

/// The slice, of type `&'static [&'static EnumVariant<'static>]`, that holds the variants of an
/// enum, which can only be unit ones.
pub(super) fn enum_variants_expr(
    data_enum: &DataEnum,
    crate_path: &TokenStream2,
    rename_all: Option<RenameAll>,
) -> Result<TokenStream2, Error> {
    let mut variants = Vec::new();

    for variant in &data_enum.variants {
        match crate::attr_mode::field_mode(&variant.attrs, &variant.ident)? {
            crate::attr_mode::FieldMode::Skip => continue,
            crate::attr_mode::FieldMode::Flatten => {
                return Err(Error::new_spanned(
                    &variant.ident,
                    "`#[zlink(flatten)]` is not supported on enum variants",
                ));
            }
            crate::attr_mode::FieldMode::Normal => {}
        }

        // Only support unit variants (no associated data).
        match &variant.fields {
            Fields::Unit => {
                let variant_name =
                    naming::enum_variant_name(&variant.attrs, &variant.ident, rename_all)?;
                let variant_name_expr = field_name_expr(&variant_name, crate_path);
                let comments =
                    comments_expr(&utils::extract_doc_comments(&variant.attrs), crate_path);

                variants.push(quote! {
                    &#crate_path::idl::EnumVariant::new(#variant_name_expr, #comments)
                });
            }
            Fields::Named(_) => {
                return Err(Error::new_spanned(
                    variant,
                    "Type derive macro only supports unit enum variants, not struct \
                     variants",
                ));
            }
            Fields::Unnamed(_) => {
                return Err(Error::new_spanned(
                    variant,
                    "Type derive macro only supports unit enum variants, not tuple \
                     variants",
                ));
            }
        }
    }

    Ok(quote!({
        static __VARIANTS: &[&#crate_path::idl::EnumVariant<'static>] = &[#(#variants),*];
        __VARIANTS
    }))
}
