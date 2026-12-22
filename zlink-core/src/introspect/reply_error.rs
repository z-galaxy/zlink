use super::assert::str_eq;
use crate::{
    idl::{EnumVariant, Error, Field, Type},
    names::{InterfaceName, TypeName},
};

/// Trait providing description of a interface method reply error type.
pub trait ReplyError {
    /// The interface that the errors belong to, if the type declares one.
    ///
    /// An error is sent under the name of this interface, so the descriptions of other interfaces
    /// leave the errors out, even if their methods return them.
    const INTERFACE: Option<&'static InterfaceName<'static>> = None;

    /// The list of possible errors variants.
    const VARIANTS: &'static [&'static Error<'static>];
}

/// The errors of `E` that belong to `interface`: none if `E` declares another one, or else all.
///
/// This is called by generated code from the `#[interface]` macro, at compile time.
pub const fn errors_of<E>(interface: &str) -> &'static [&'static Error<'static>]
where
    E: ReplyError,
{
    match E::INTERFACE {
        Some(name) if !str_eq(name.as_str(), interface) => &[],
        _ => E::VARIANTS,
    }
}

/// Merge the errors of all the error types of an interface, given those of each.
///
/// The errors of an interface have unique names, so an error that several types define is kept only
/// once. The array holds the merged errors, followed by placeholders, and the number is how many
/// errors there are.
///
/// This is called by generated code from the `#[interface]` macro, at compile time.
///
/// # Panics
///
/// Panics if errors of the same name have different parameters, or if there are more than `MAX`
/// errors, once merged.
pub const fn merge_errors<const MAX: usize>(
    error_types: &[&'static [&'static Error<'static>]],
) -> ([&'static Error<'static>; MAX], usize) {
    const PLACEHOLDER: &Error<'static> =
        &Error::new(TypeName::from_static_str_unchecked("Placeholder"), &[], &[]);

    let mut errors = [PLACEHOLDER; MAX];
    let mut num_errors = 0;

    let mut i = 0;
    while i < error_types.len() {
        let variants = error_types[i];
        let mut j = 0;
        while j < variants.len() {
            if !contains(errors.split_at(num_errors).0, variants[j]) {
                errors[num_errors] = variants[j];
                num_errors += 1;
            }
            j += 1;
        }
        i += 1;
    }

    (errors, num_errors)
}

/// Whether `errors` has one of the same name as `error`.
///
/// # Panics
///
/// Panics if the two have different parameters.
const fn contains(errors: &[&Error<'_>], error: &Error<'_>) -> bool {
    let mut i = 0;
    while i < errors.len() {
        if str_eq(errors[i].name().as_str(), error.name().as_str()) {
            assert!(
                same_fields(errors[i].fields_as_slice(), error.fields_as_slice()),
                "the interface has errors of the same name with different parameters; give them \
                 the same parameters, in the same order, or rename one of them with \
                 `#[zlink(rename = \"...\")]`"
            );
            return true;
        }
        i += 1;
    }

    false
}

// These compare the definitions of errors, except for their comments. Constants can't use `==` for
// that yet, and only have borrowed lists.
const fn same_fields(a: Option<&[&Field<'_>]>, b: Option<&[&Field<'_>]>) -> bool {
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
        (Type::Custom(a), Type::Custom(b)) => str_eq(a.as_str(), b.as_str()),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        idl::{Comment, List, TypeRef},
        names::FieldName,
    };

    #[test]
    fn reply_errors() {
        // Test with a type that implements ReplyErrors.
        struct MyType;

        // `const` items can't use the validating conversions.
        const MY_ERROR: Error<'static> =
            Error::new(TypeName::from_static_str_unchecked("MyError"), &[], &[]);

        impl ReplyError for MyType {
            const VARIANTS: &'static [&'static Error<'static>] = &[&MY_ERROR];
        }

        assert_eq!(MyType::VARIANTS.len(), 1);
        assert_eq!(MyType::VARIANTS[0].name(), "MyError");
    }

    #[test]
    fn errors_belong_to_the_declared_interface() {
        const ERROR: &Error<'static> =
            &Error::new(TypeName::from_static_str_unchecked("NotFound"), &[], &[]);

        struct Undeclared;
        impl ReplyError for Undeclared {
            const VARIANTS: &'static [&'static Error<'static>] = &[ERROR];
        }

        struct Declared;
        impl ReplyError for Declared {
            const INTERFACE: Option<&'static InterfaceName<'static>> = Some(
                &InterfaceName::from_static_str_unchecked("org.example.library"),
            );
            const VARIANTS: &'static [&'static Error<'static>] = &[ERROR];
        }

        const _: () = {
            assert!(errors_of::<Undeclared>("org.example.library").len() == 1);
            assert!(errors_of::<Declared>("org.example.library").len() == 1);
            assert!(errors_of::<Declared>("org.example.shop").is_empty());
        };
    }

    #[test]
    fn merged_errors_have_unique_names() {
        const OTHER_NOT_FOUND: &Error<'static> = &{
            const TITLE: &Field<'static> = &Field::new(
                FieldName::from_static_str_unchecked("title"),
                &Type::String,
                &[&Comment::new("The title of the book.")],
            );

            Error::new(
                TypeName::from_static_str_unchecked("NotFound"),
                &[TITLE],
                &[],
            )
        };
        const CLOSED: &Error<'static> =
            &Error::new(TypeName::from_static_str_unchecked("Closed"), &[], &[]);

        const MERGED: ([&Error<'static>; 5], usize) = merge_errors(&[
            &[],
            &[NOT_FOUND],
            &[CLOSED, OTHER_NOT_FOUND],
            &[NOT_FOUND, CLOSED],
        ]);
        let (errors, num_errors) = MERGED;
        assert_eq!(errors[..num_errors], [NOT_FOUND, CLOSED]);
    }

    #[test]
    #[should_panic(expected = "errors of the same name with different parameters")]
    fn merging_different_errors_of_the_same_name_panics() {
        const OTHER_NOT_FOUND: &Error<'static> =
            &Error::new(TypeName::from_static_str_unchecked("NotFound"), &[], &[]);

        merge_errors::<2>(&[&[NOT_FOUND], &[OTHER_NOT_FOUND]]);
    }

    #[test]
    fn types_are_compared_by_their_definitions() {
        const OPEN: &EnumVariant<'static> =
            &EnumVariant::new(FieldName::from_static_str_unchecked("open"), &[]);
        const CLOSED: &EnumVariant<'static> =
            &EnumVariant::new(FieldName::from_static_str_unchecked("closed"), &[]);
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
            Type::Custom(TypeName::from_static_str_unchecked("Book")),
            Type::Custom(TypeName::from_static_str_unchecked("Loan")),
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
    }

    const NOT_FOUND: &Error<'static> = &Error::new(
        TypeName::from_static_str_unchecked("NotFound"),
        &[TITLE],
        &[],
    );

    const TITLE: &Field<'static> = &Field::new(
        FieldName::from_static_str_unchecked("title"),
        &Type::String,
        &[],
    );
}
