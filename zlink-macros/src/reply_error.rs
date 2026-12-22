use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Data, DataEnum, DeriveInput, Error, Fields, FieldsNamed, parse_quote, spanned::Spanned};

use crate::{
    naming::{self, RenameAll},
    utils::{self, convert_type_lifetimes, has_zlink_bool_attr},
};

/// Main entry point for the `ReplyError` derive macro that generates serde implementations.
///
/// This macro:
/// 1. Generates manual `serde::Serialize` implementation for qualified error names
/// 2. Generates `serde::Deserialize` via helper enum with adjacently tagged format
/// 3. Requires `#[zlink(interface = "...")]` to automatically generate qualified error names
/// 4. Handles unit variants, with or without `parameters`, and named variants with `parameters`
/// 5. Serializes a variant marked with `#[zlink(varlink_service)]` as the error of the
///    `org.varlink.service` interface that it holds, and implements `From` for that error
pub(crate) fn derive_reply_error(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let ast = syn::parse_macro_input!(input as DeriveInput);

    let result = derive_reply_error_impl(&ast);

    match result {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Whether an error variant is marked with `#[zlink(varlink_service)]`, as one that holds an error
/// of the `org.varlink.service` interface, and is sent as that error.
///
/// The variant holds nothing else, and has no name on the wire, nor do its fields, to rename.
pub(crate) fn is_varlink_service_error(variant: &syn::Variant) -> Result<bool, Error> {
    let mut marked = false;
    for attr in &variant.attrs {
        if !attr.path().is_ident("zlink") {
            continue;
        }

        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("varlink_service") {
                return utils::skip_unknown_meta(&meta);
            }
            if meta.input.peek(syn::Token![=]) || meta.input.peek(syn::token::Paren) {
                return Err(meta.error("`varlink_service` takes no value"));
            }
            marked = true;

            Ok(())
        })?;
    }
    if !marked {
        return Ok(false);
    }

    let renamed = naming::parse_rename(&variant.attrs)?.is_some()
        || naming::parse_rename_all(&variant.attrs, naming::Grammar::Field)?.is_some();
    if renamed {
        return Err(Error::new_spanned(
            variant,
            "a variant marked with `#[zlink(varlink_service)]` is sent as the error that it holds, \
             so it has nothing to rename",
        ));
    }

    match &variant.fields {
        Fields::Unnamed(fields) if fields.unnamed.len() == 1 => Ok(true),
        _ => Err(Error::new_spanned(
            variant,
            "a variant marked with `#[zlink(varlink_service)]` holds an error of the \
             `org.varlink.service` interface, and nothing else: \
             `Service(zlink::varlink_service::Error<'static>)`",
        )),
    }
}

fn derive_reply_error_impl(input: &DeriveInput) -> Result<TokenStream2, Error> {
    let name = &input.ident;
    let generics = &input.generics;

    // Parse the interface from zlink attributes (mandatory).
    let interface = parse_interface_from_attrs(&input.attrs)?.ok_or_else(|| {
        Error::new(
            proc_macro2::Span::call_site(),
            "ReplyError macro requires #[zlink(interface = \"...\")] attribute",
        )
    })?;
    let crate_path = utils::parse_crate_path(&input.attrs)?;

    naming::reject_container_rename(
        &input.attrs,
        "`#[zlink(rename)]` has no effect on the `ReplyError` derive: error names are qualified \
         by `#[zlink(interface)]`. Rename individual variants instead.",
    )?;

    let data_enum = extract_enum_data(&input.data)?;

    // Validate that enum variants are supported.
    validate_enum_variants(data_enum)?;

    // Generate manual Serialize implementation (still custom for variant naming).
    let serialize_impl =
        generate_serialize_impl(name, data_enum, generics, &interface, &input.attrs)?;

    // For Deserialize, generate a helper enum with serde derives and convert to original.
    let deserialize_impl =
        generate_deserialize_with_derive(input, data_enum, &interface, &crate_path)?;

    let from_impl = generate_from_varlink_service_error(name, data_enum, generics, &crate_path);

    Ok(quote! {
        #serialize_impl
        #deserialize_impl
        #from_impl
    })
}

/// Parse interface attribute from #[zlink(interface = "...")], if there is one.
pub(crate) fn parse_interface_from_attrs(
    attrs: &[syn::Attribute],
) -> Result<Option<String>, Error> {
    for attr in attrs {
        if !attr.path().is_ident("zlink") {
            continue;
        }

        let mut interface_result = None;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("interface") {
                let value = meta.value()?;
                let lit_str: syn::LitStr = value.parse()?;
                crate::naming::validate_interface(&lit_str)?;
                interface_result = Some(lit_str.value());
            } else {
                // Skip unknown attributes by consuming their values.
                let _ = meta.value()?;
                let _: syn::Expr = meta.input.parse()?;
            }
            Ok(())
        })?;

        if interface_result.is_some() {
            return Ok(interface_result);
        }
    }

    Ok(None)
}

/// Validate that enum variants are supported by the `ReplyError` derive macro.
///
/// A tuple variant of an enum that passes is the one marked with `#[zlink(varlink_service)]`.
fn validate_enum_variants(data_enum: &DataEnum) -> Result<(), Error> {
    let mut has_varlink_service = false;
    for variant in &data_enum.variants {
        if is_varlink_service_error(variant)? {
            if has_varlink_service {
                return Err(Error::new_spanned(
                    variant,
                    "at most one variant can be marked with `#[zlink(varlink_service)]`",
                ));
            }
            has_varlink_service = true;
            continue;
        }

        match &variant.fields {
            Fields::Unit | Fields::Named(_) => {
                // Unit variants and named field variants are fine.
            }
            Fields::Unnamed(_) => {
                return Err(Error::new_spanned(
                    variant,
                    "ReplyError derive macro does not support tuple variants, except for one that \
                     holds an error of the `org.varlink.service` interface, marked with \
                     `#[zlink(varlink_service)]`",
                ));
            }
        }
    }
    Ok(())
}

/// Check if a given Data is an enum and extract it.
fn extract_enum_data(data: &Data) -> Result<&DataEnum, Error> {
    match data {
        Data::Enum(data_enum) => Ok(data_enum),
        Data::Struct(_) => Err(Error::new(
            proc_macro2::Span::call_site(),
            "ReplyError derive macro only supports enums, not structs",
        )),
        Data::Union(_) => Err(Error::new(
            proc_macro2::Span::call_site(),
            "ReplyError derive macro only supports enums, not unions",
        )),
    }
}

fn generate_serialize_impl(
    name: &syn::Ident,
    data_enum: &DataEnum,
    generics: &syn::Generics,
    interface: &str,
    input_attrs: &[syn::Attribute],
) -> Result<TokenStream2, Error> {
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let has_lifetimes = !generics.lifetimes().collect::<Vec<_>>().is_empty();

    let rename_all = naming::parse_rename_all(input_attrs, naming::Grammar::Type)?;
    // Generate match arms for each variant (empty for empty enums).
    let variant_arms = data_enum
        .variants
        .iter()
        .map(|variant| {
            generate_serialize_variant_arm(variant, interface, has_lifetimes, rename_all)
        })
        .collect::<Result<Vec<_>, _>>()?;

    // For empty enums, we need to dereference self to match the uninhabited type.
    let match_expr = if data_enum.variants.is_empty() {
        quote! { *self }
    } else {
        quote! { self }
    };

    Ok(quote! {
        impl #impl_generics serde::Serialize for #name #ty_generics #where_clause {
            fn serialize<S>(&self, #[allow(unused)] serializer: S) -> core::result::Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                match #match_expr {
                    #(#variant_arms)*
                }
            }
        }
    })
}

fn generate_serialize_variant_arm(
    variant: &syn::Variant,
    interface: &str,
    has_lifetimes: bool,
    rename_all: Option<RenameAll>,
) -> Result<TokenStream2, Error> {
    let variant_name = &variant.ident;
    let fields = match &variant.fields {
        Fields::Unit => None,
        Fields::Named(fields) => Some(fields),
        // The variant marked with `#[zlink(varlink_service)]`, sent as the error that it holds.
        Fields::Unnamed(_) => {
            return Ok(quote! {
                Self::#variant_name(error) => serde::Serialize::serialize(error, serializer),
            });
        }
    };
    let resolved = naming::error_name(&variant.attrs, variant_name, rename_all)?;
    let qualified_name = format!("{interface}.{resolved}");
    let field_rename_all = naming::parse_rename_all(&variant.attrs, naming::Grammar::Field)?;

    match fields {
        // Unit variant - serialize as tagged enum with just error field.
        None => Ok(quote! {
            Self::#variant_name => {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("error", #qualified_name)?;
                map.end()
            }
        }),
        Some(fields) => {
            // Named fields - serialize as tagged enum with parameters.
            let field_info = FieldInfo::extract(fields, field_rename_all)?;
            let field_count = field_info.names.len();
            let field_names = &field_info.names;
            let field_types = &field_info.types;
            let field_name_strs = &field_info.name_strings;

            // Convert field types to use synthetic lifetime for ParametersSerializer
            // only if enum has lifetimes.
            let serializer_field_types: Vec<syn::Type> = if has_lifetimes {
                field_types
                    .iter()
                    .map(|ty| convert_type_lifetimes(ty, "'__param"))
                    .collect()
            } else {
                field_types.iter().map(|&ty| ty.clone()).collect()
            };

            Ok(quote! {
                Self::#variant_name { #(#field_names,)* } => {
                    use serde::ser::SerializeMap;

                    let mut map = serializer.serialize_map(Some(2))?;
                    map.serialize_entry("error", #qualified_name)?;

                    // Create a nested "parameters" object.
                    map.serialize_entry("parameters", &{
                        use serde::ser::SerializeMap;
                        struct ParametersSerializer<'__param> {
                            #(#field_names: &'__param #serializer_field_types,)*
                        }

                        impl<'__param> serde::Serialize for ParametersSerializer<'__param> {
                            fn serialize<S>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error>
                            where
                                S: serde::Serializer,
                            {
                                let mut map = serializer.serialize_map(Some(#field_count))?;
                                #(
                                    map.serialize_entry(#field_name_strs, self.#field_names)?;
                                )*
                                map.end()
                            }
                        }

                        ParametersSerializer {
                            #(#field_names,)*
                        }
                    })?;

                    map.end()
                }
            })
        }
    }
}

/// Generate Deserialize implementation using a helper enum with serde derives.
fn generate_deserialize_with_derive(
    input: &DeriveInput,
    data_enum: &DataEnum,
    interface: &str,
    crate_path: &TokenStream2,
) -> Result<TokenStream2, Error> {
    let name = &input.ident;
    let generics = &input.generics;

    // First extract field info for all variants from the original enum.
    let variant_field_info: Vec<Option<FieldInfo<'_>>> = data_enum
        .variants
        .iter()
        .map(|variant| match &variant.fields {
            Fields::Named(fields) => {
                let rename_all = naming::parse_rename_all(&variant.attrs, naming::Grammar::Field)?;
                FieldInfo::extract(fields, rename_all).map(Some)
            }
            _ => Ok(None),
        })
        .collect::<Result<Vec<_>, Error>>()?;

    // Clone and modify the enum to add serde attributes.
    let mut modified_enum = data_enum.clone();

    let rename_all = naming::parse_rename_all(&input.attrs, naming::Grammar::Type)?;

    // Now modify the variants.
    for (i, variant) in modified_enum.variants.iter_mut().enumerate() {
        // The variant marked with `#[zlink(varlink_service)]` isn't deserialized: a client receives
        // the errors of `org.varlink.service` as `zlink::Error::VarlinkService`. The helper still
        // needs one in its place, as it can be the only one to use the generics of the enum.
        if let Fields::Unnamed(fields) = &variant.fields {
            let ty = &fields.unnamed[0].ty;
            *variant = parse_quote!(#[serde(skip)] __VarlinkService(#ty));
            continue;
        }

        let field_info = &variant_field_info[i];
        let resolved = naming::error_name(&variant.attrs, &variant.ident, rename_all)?;
        let qualified_name = format!("{interface}.{resolved}");

        // Strip our helper attributes before they reach the generated helper enum, which only
        // derives `Deserialize` and so has nothing to declare `zlink`.
        variant.attrs.retain(|attr| !attr.path().is_ident("zlink"));
        variant
            .attrs
            .push(parse_quote!(#[serde(rename = #qualified_name)]));

        // An error without parameters can still come with an object as its parameters: an empty
        // one, as systemd before v259 sends, or one with parameters that the client doesn't know.
        // serde can't deserialize a unit variant from an object, so the helper's variant takes
        // the parameters, if they're an object, and ignores them. A unit variant can have an
        // explicit discriminant, which a variant with fields can't without a `repr`, and which the
        // helper doesn't need.
        if let Fields::Unit = variant.fields {
            variant.fields = Fields::Unnamed(parse_quote!(
                (::core::option::Option<#crate_path::reply::NoParameters>)
            ));
            variant.discriminant = None;
        }

        // Add serde attributes to fields based on their zlink attributes.
        if let (Fields::Named(fields), Some(field_info)) = (&mut variant.fields, field_info) {
            let iter = fields
                .named
                .iter_mut()
                .zip(&field_info.name_strings)
                .zip(&field_info.borrow_flags);
            for ((field, name_str), &borrow) in iter {
                // Remove zlink attributes and add serde equivalents.
                field.attrs.retain(|attr| !attr.path().is_ident("zlink"));
                field.attrs.push(parse_quote!(#[serde(rename = #name_str)]));
                if borrow {
                    field.attrs.push(parse_quote!(#[serde(borrow)]));
                }
            }
        }
    }

    // Add 'de lifetime for Deserialize.
    let mut impl_generics = generics.clone();
    impl_generics.params.insert(0, syn::parse_quote!('de));

    let has_lifetimes = !generics.lifetimes().collect::<Vec<_>>().is_empty();
    if has_lifetimes {
        let enum_lifetimes: Vec<_> = generics.lifetimes().collect();
        for lifetime in &enum_lifetimes {
            let lifetime_ident = &lifetime.lifetime;
            impl_generics
                .make_where_clause()
                .predicates
                .push(syn::parse_quote!('de: #lifetime_ident));
        }
    }

    let (impl_generics_tokens, _, impl_where_clause) = impl_generics.split_for_impl();
    let (orig_impl_generics, ty_generics, orig_where_clause) = generics.split_for_impl();

    let variants = &modified_enum.variants;

    // Generate conversion match arms from helper to original enum.
    let conversion_arms: Vec<_> = data_enum
        .variants
        .iter()
        .map(|variant| {
            let variant_name = &variant.ident;
            match &variant.fields {
                Fields::Unit => quote! {
                    __ZlinkDeserHelper::#variant_name(_) => #name::#variant_name
                },
                Fields::Named(fields) => {
                    let field_names: Vec<_> = fields
                        .named
                        .iter()
                        .filter_map(|f| f.ident.as_ref())
                        .collect();
                    quote! {
                        __ZlinkDeserHelper::#variant_name { #(#field_names),* } =>
                            #name::#variant_name { #(#field_names),* }
                    }
                }
                Fields::Unnamed(_) => quote! {
                    __ZlinkDeserHelper::__VarlinkService(error) => #name::#variant_name(error)
                },
            }
        })
        .collect();

    Ok(quote! {
        // Implement Deserialize using a modified version of the enum with serde attributes.
        #[allow(unreachable_code)]
        impl #impl_generics_tokens serde::Deserialize<'de> for #name #ty_generics #impl_where_clause {
            fn deserialize<D>(deserializer: D) -> core::result::Result<Self, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                // Nested in a function body, so the user's own `#[allow]` on their enum cannot
                // reach the variants cloned in here, and they cannot annotate this item.
                #[allow(non_camel_case_types)]
                #[derive(serde::Deserialize)]
                #[serde(tag = "error", content = "parameters")]
                enum __ZlinkDeserHelper #orig_impl_generics #orig_where_clause {
                    #variants
                }

                let helper = __ZlinkDeserHelper::deserialize(deserializer)?;

                // Convert from helper to original enum.
                Ok(match helper {
                    #(#conversion_arms),*
                })
            }
        }
    })
}

/// Generate the conversion of an error of the `org.varlink.service` interface into the enum, if it
/// has a variant marked with `#[zlink(varlink_service)]`.
///
/// The compiler checks there that the variant holds such an error, as its type can be an alias.
fn generate_from_varlink_service_error(
    name: &syn::Ident,
    data_enum: &DataEnum,
    generics: &syn::Generics,
    crate_path: &TokenStream2,
) -> Option<TokenStream2> {
    let (variant_name, fields) =
        data_enum
            .variants
            .iter()
            .find_map(|variant| match &variant.fields {
                Fields::Unnamed(fields) => Some((&variant.ident, fields)),
                _ => None,
            })?;
    let ty = &fields.unnamed[0].ty;
    // Where the compiler reports another type.
    let error = syn::Ident::new("error", ty.span());
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    Some(quote! {
        impl #impl_generics ::core::convert::From<#ty> for #name #ty_generics #where_clause {
            fn from(#error: #ty) -> Self {
                let error: #crate_path::varlink_service::Error<'_> = #error;

                Self::#variant_name(error)
            }
        }
    })
}

/// Field information extracted from named fields for reuse across
/// serialization/deserialization.
struct FieldInfo<'a> {
    names: Vec<&'a syn::Ident>,
    types: Vec<&'a syn::Type>,
    name_strings: Vec<String>,
    borrow_flags: Vec<bool>,
}

impl<'a> FieldInfo<'a> {
    /// Extract field information from named fields to avoid duplication.
    fn extract(fields: &'a FieldsNamed, rename_all: Option<RenameAll>) -> Result<Self, Error> {
        let mut names = Vec::new();
        let mut types = Vec::new();
        let mut name_strings = Vec::new();
        let mut borrow_flags = Vec::new();

        for field in &fields.named {
            let Some(name) = field.ident.as_ref() else {
                continue;
            };

            names.push(name);
            types.push(&field.ty);
            name_strings.push(naming::field_name(&field.attrs, name, rename_all)?);
            borrow_flags.push(has_zlink_bool_attr(&field.attrs, "borrow"));
        }

        Ok(Self {
            names,
            types,
            name_strings,
            borrow_flags,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varlink_service_variant_is_checked() {
        for (variants, message) in [
            (
                quote! { Service(Error<'static>) },
                "does not support tuple variants, except for one",
            ),
            (
                quote! { #[zlink(varlink_service)] Service },
                "holds an error of the `org.varlink.service` interface, and nothing else",
            ),
            (
                quote! { #[zlink(varlink_service)] Service { error: Error<'static> } },
                "holds an error of the `org.varlink.service` interface, and nothing else",
            ),
            (
                quote! { #[zlink(varlink_service)] Service(Error<'static>, u32) },
                "holds an error of the `org.varlink.service` interface, and nothing else",
            ),
            (
                quote! { #[zlink(varlink_service = false)] Service(Error<'static>) },
                "`varlink_service` takes no value",
            ),
            (
                quote! { #[zlink(varlink_service(Error))] Service(Error<'static>) },
                "`varlink_service` takes no value",
            ),
            (
                quote! { #[zlink(varlink_service, rename = "Generic")] Service(Error<'static>) },
                "has nothing to rename",
            ),
            (
                quote! {
                    #[zlink(varlink_service, rename_all = "camelCase")]
                    Service(Error<'static>)
                },
                "has nothing to rename",
            ),
            (
                quote! {
                    #[zlink(varlink_service)]
                    Service(Error<'static>),
                    #[zlink(varlink_service)]
                    Other(Error<'static>),
                },
                "at most one variant can be marked",
            ),
        ] {
            let input = parse_quote! {
                #[zlink(interface = "org.example.files")]
                enum FilesError { #variants }
            };
            let error = derive_reply_error_impl(&input).unwrap_err().to_string();
            assert!(error.contains(message), "{error}");
        }
    }
}
