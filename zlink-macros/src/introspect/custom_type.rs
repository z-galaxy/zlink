use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Data, DataEnum, DeriveInput, Error, Fields, Type, parse_quote};

use crate::{
    naming::{self, RenameAll},
    utils,
};

use super::shared;

/// Main entry point for the custom Type derive macro.
pub(crate) fn derive_custom_type(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = syn::parse_macro_input!(input as DeriveInput);

    match derive_custom_type_impl(input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn derive_custom_type_impl(input: DeriveInput) -> Result<TokenStream2, Error> {
    let name = &input.ident;
    // Not `naming::resolve`: a container has no `rename_all` of its own to apply to itself, only
    // one it hands down to its fields. The name still has to be one Varlink can say.
    let name_str = match naming::parse_rename(&input.attrs)? {
        Some(lit) => {
            let name_str = lit.value();
            naming::validate(
                &name_str,
                naming::Grammar::Type,
                "type name",
                naming::NameSource::Rename(&lit),
            )?;

            name_str
        }
        None => {
            let name_str = naming::unraw(name);
            naming::validate(
                &name_str,
                naming::Grammar::Type,
                "type name",
                naming::NameSource::Ident(name),
            )?;

            name_str
        }
    };
    let rename_all = naming::parse_rename_all(&input.attrs, naming::Grammar::Field)?;
    let generics = &input.generics;
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let crate_path = utils::parse_crate_path(&input.attrs)?;

    let type_comments = utils::extract_doc_comments(&input.attrs);
    let type_comment_objects = shared::generate_comment_objects(&type_comments, &crate_path);
    let type_name_expr = shared::type_name_expr(&name_str, &crate_path);

    let custom_type = match &input.data {
        Data::Struct(data_struct) => {
            let fields = &data_struct.fields;
            let self_type = parse_quote! { #name #ty_generics };
            let (field_statics, field_refs_init) =
                generate_field_definitions(fields, &self_type, &crate_path, rename_all)?;

            quote!({
                #(#field_statics)*

                static FIELD_REFS: &[&#crate_path::idl::Field<'static>] = #field_refs_init;

                #crate_path::idl::CustomType::Object(
                    #crate_path::idl::CustomObject::new(#type_name_expr, FIELD_REFS, &[#(#type_comment_objects),*])
                )
            })
        }
        Data::Enum(data_enum) => {
            let variant_refs =
                generate_enum_variant_definitions(data_enum, &crate_path, rename_all)?;

            quote!({
                static VARIANT_REFS: &[&#crate_path::idl::EnumVariant<'static>] = &[
                    #(#variant_refs),*
                ];

                #crate_path::idl::CustomType::Enum(
                   #crate_path::idl::CustomEnum::new(#type_name_expr, VARIANT_REFS, &[#(#type_comment_objects),*])
                )
            })
        }
        Data::Union(_) => {
            return Err(Error::new_spanned(
                input,
                "Type derive macro only supports structs and enums, not unions",
            ));
        }
    };

    Ok(quote! {
        const _: () = {
            // Not a constant, as the type can use itself, and a constant can't depend on itself.
            static __DEFINITION: #crate_path::idl::CustomType<'static> = #custom_type;

            impl #impl_generics #crate_path::introspect::CustomType for #name #ty_generics
            #where_clause
            {
                const CUSTOM_TYPE: &'static #crate_path::idl::CustomType<'static> = &__DEFINITION;
            }

            impl #impl_generics #crate_path::introspect::Type for #name #ty_generics
            #where_clause
            {
                const TYPE: &'static #crate_path::idl::Type<'static> =
                    &#crate_path::idl::Type::Custom(
                        #crate_path::idl::CustomTypeRef::new(&__DEFINITION),
                    );
            }
        };
    })
}

fn generate_field_definitions(
    fields: &Fields,
    self_type: &Type,
    crate_path: &TokenStream2,
    rename_all: Option<RenameAll>,
) -> Result<(Vec<TokenStream2>, TokenStream2), Error> {
    shared::generate_field_definitions(fields, self_type, crate_path, None, rename_all)
}

fn generate_enum_variant_definitions(
    data_enum: &DataEnum,
    crate_path: &TokenStream2,
    rename_all: Option<RenameAll>,
) -> Result<Vec<TokenStream2>, Error> {
    shared::generate_enum_variant_definitions(data_enum, crate_path, rename_all)
}
