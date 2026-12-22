use super::assert::str_eq;
use crate::{idl::Error, names::InterfaceName};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::TypeName;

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
}
