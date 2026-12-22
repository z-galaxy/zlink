//! Comparisons that work in constants.
//!
//! At our MSRV, we need explicit comparisons for strings and IDL types in constants (see
//! <https://github.com/rust-lang/rust/issues/143874>). Once `==` works on them there, it can
//! replace `str_eq`. The comparisons of IDL types leave out comments, though, which the `==` of
//! `EnumVariant` compares.
//!
//! IDL types only have borrowed lists in constants: owned ones count as different.

use crate::idl::{CustomType, EnumVariant, Field, Type};

pub(super) const fn same_custom_type(a: &CustomType<'_>, b: &CustomType<'_>) -> bool {
    str_eq(a.name().as_str(), b.name().as_str())
        && match (a, b) {
            (CustomType::Object(a), CustomType::Object(b)) => {
                same_fields(a.fields_as_slice(), b.fields_as_slice())
            }
            (CustomType::Enum(a), CustomType::Enum(b)) => {
                same_variants(a.variants_as_slice(), b.variants_as_slice())
            }
            _ => false,
        }
}

pub(super) const fn same_fields(a: Option<&[&Field<'_>]>, b: Option<&[&Field<'_>]>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    if a.len() != b.len() {
        return false;
    }

    let mut i = 0;
    while i < a.len() {
        if !str_eq(a[i].name().as_str(), b[i].name().as_str()) || !same_type(a[i].ty(), b[i].ty()) {
            return false;
        }
        i += 1;
    }

    true
}

pub(super) const fn str_eq(a: &str, b: &str) -> bool {
    bytes_eq(a.as_bytes(), b.as_bytes())
}

const fn same_type(a: &Type<'_>, b: &Type<'_>) -> bool {
    match (a, b) {
        (Type::Bool, Type::Bool)
        | (Type::Int, Type::Int)
        | (Type::Float, Type::Float)
        | (Type::String, Type::String)
        | (Type::ForeignObject, Type::ForeignObject)
        | (Type::Any, Type::Any) => true,
        (Type::Optional(a), Type::Optional(b))
        | (Type::Array(a), Type::Array(b))
        | (Type::Map(a), Type::Map(b)) => same_type(a.inner(), b.inner()),
        (Type::Custom(a), Type::Custom(b)) => str_eq(a.name().as_str(), b.name().as_str()),
        (Type::Enum(a), Type::Enum(b)) => same_variants(a.as_borrowed(), b.as_borrowed()),
        (Type::Object(a), Type::Object(b)) => same_fields(a.as_borrowed(), b.as_borrowed()),
        _ => false,
    }
}

const fn same_variants(a: Option<&[&EnumVariant<'_>]>, b: Option<&[&EnumVariant<'_>]>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    if a.len() != b.len() {
        return false;
    }

    let mut i = 0;
    while i < a.len() {
        if !str_eq(a[i].name().as_str(), b[i].name().as_str()) {
            return false;
        }
        i += 1;
    }

    true
}

const fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    // The compiler limits how many calls a constant can make, so there isn't one for each byte.
    let len = a.len();
    if len != b.len() {
        return false;
    }

    let mut i = 0;
    while i < len {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        idl::{CustomEnum, CustomObject, List, TypeRef},
        names::{FieldName, TypeName},
    };

    #[test]
    fn types_are_compared_by_their_definitions() {
        const OPEN: &EnumVariant<'static> =
            &EnumVariant::new(FieldName::from_static_str_unchecked("open"), &[]);
        const CLOSED: &EnumVariant<'static> =
            &EnumVariant::new(FieldName::from_static_str_unchecked("closed"), &[]);
        const TITLE: &Field<'static> = &Field::new(
            FieldName::from_static_str_unchecked("title"),
            &Type::String,
            &[],
        );
        const PAGES: &Field<'static> = &Field::new(
            FieldName::from_static_str_unchecked("pages"),
            &Type::Int,
            &[],
        );
        const PAGES_READ: &Field<'static> = &{
            const INTS: &Type<'static> = &Type::Array(TypeRef::new(&Type::Int));

            Field::new(FieldName::from_static_str_unchecked("pages"), INTS, &[])
        };

        let types = [
            Type::Bool,
            Type::Int,
            Type::Float,
            Type::String,
            Type::ForeignObject,
            Type::Any,
            Type::Optional(TypeRef::new(&Type::Int)),
            Type::Optional(TypeRef::new(&Type::String)),
            Type::Array(TypeRef::new(&Type::Int)),
            Type::Array(TypeRef::new(&Type::String)),
            Type::Map(TypeRef::new(&Type::Int)),
            Type::Map(TypeRef::new(&Type::String)),
            Type::Custom(TypeName::from_static_str_unchecked("Book").into()),
            Type::Custom(TypeName::from_static_str_unchecked("Loan").into()),
            Type::Enum(List::Borrowed(&[OPEN])),
            Type::Enum(List::Borrowed(&[CLOSED])),
            Type::Enum(List::Borrowed(&[OPEN, CLOSED])),
            Type::Object(List::Borrowed(&[TITLE])),
            Type::Object(List::Borrowed(&[PAGES])),
            Type::Object(List::Borrowed(&[PAGES_READ])),
            Type::Object(List::Borrowed(&[TITLE, PAGES])),
        ];
        for (i, a) in types.iter().enumerate() {
            for (j, b) in types.iter().enumerate() {
                assert_eq!(same_type(a, b), i == j, "{a} and {b}");
            }
        }

        let book = TypeName::from_static_str_unchecked("Book");
        let loan = TypeName::from_static_str_unchecked("Loan");
        let custom_types = [
            CustomType::Object(CustomObject::new(book.clone(), &[], &[])),
            CustomType::Object(CustomObject::new(book.clone(), &[TITLE], &[])),
            CustomType::Object(CustomObject::new(loan.clone(), &[TITLE], &[])),
            CustomType::Enum(CustomEnum::new(book.clone(), &[], &[])),
            CustomType::Enum(CustomEnum::new(book, &[OPEN], &[])),
            CustomType::Enum(CustomEnum::new(loan, &[OPEN], &[])),
        ];
        for (i, a) in custom_types.iter().enumerate() {
            for (j, b) in custom_types.iter().enumerate() {
                assert_eq!(same_custom_type(a, b), i == j, "{a} and {b}");
            }
        }
    }
}
