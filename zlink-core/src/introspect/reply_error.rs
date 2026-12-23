use super::eq::{same_fields, str_eq};
use crate::{
    idl::Error,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        idl::{Comment, Field, Type},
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
