//! Compile-time checks of interface descriptions.

use super::{InterfaceTypes, eq::str_eq};
use crate::{
    idl::{Error, Method},
    names::TypeName,
};

/// Check that types, methods and errors have unique names across the interface.
///
/// The caller must merge duplicate errors first.
///
/// This is called by generated code from the `#[interface]` macro, at compile time.
///
/// # Panics
///
/// Panics if two of them have the same name.
pub const fn assert_names_unique(
    types: &InterfaceTypes,
    methods: &[&Method<'_>],
    errors: &[&Error<'_>],
) {
    let mut i = 0;
    while i < methods.len() {
        assert_unused(methods[i].name(), types, methods.split_at(i).0);
        i += 1;
    }

    let mut i = 0;
    while i < errors.len() {
        assert_unused(errors[i].name(), types, methods);
        i += 1;
    }
}

/// Assert that none of `types` and `methods` has the given name.
const fn assert_unused(name: &TypeName<'_>, types: &InterfaceTypes, methods: &[&Method<'_>]) {
    let mut used = types.contains(name);
    let mut i = 0;
    while i < methods.len() {
        used = used || str_eq(methods[i].name().as_str(), name.as_str());
        i += 1;
    }

    assert!(
        !used,
        "two of the types, methods and errors of the interface have the same name; rename one of \
         them with `#[zlink(rename = \"...\")]`, or, if it's the type of a reply, derive \
         `introspect::Type` for it instead of `introspect::CustomType`, and remove it from any \
         `types = [...]`"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idl::{CustomEnum, CustomType};

    #[test]
    fn unique_names_pass() {
        assert_names_unique(
            &types(),
            &[&method("Lend"), &method("Find")],
            &[&error("AlreadyLent")],
        );
    }

    #[test]
    #[should_panic(expected = "have the same name")]
    fn method_named_like_a_type_panics() {
        assert_names_unique(&types(), &[&method("Lend"), &method("Genre")], &[]);
    }

    #[test]
    #[should_panic(expected = "have the same name")]
    fn method_named_like_another_panics() {
        assert_names_unique(
            &types(),
            &[&method("Lend"), &method("Find"), &method("Lend")],
            &[],
        );
    }

    #[test]
    #[should_panic(expected = "have the same name")]
    fn error_named_like_a_type_panics() {
        assert_names_unique(&types(), &[], &[&error("AlreadyLent"), &error("Genre")]);
    }

    #[test]
    #[should_panic(expected = "have the same name")]
    fn error_named_like_a_method_panics() {
        assert_names_unique(
            &types(),
            &[&method("Lend"), &method("Find")],
            &[&error("Find")],
        );
    }

    /// The types of an interface that only has the type `Genre`.
    const fn types() -> InterfaceTypes {
        const GENRE: &CustomType<'static> = &CustomType::Enum(CustomEnum::new(
            TypeName::from_static_str_unchecked("Genre"),
            &[],
            &[],
        ));

        InterfaceTypes::new(&[GENRE], &[], &[])
    }

    const fn method(name: &'static str) -> Method<'static> {
        Method::new(TypeName::from_static_str_unchecked(name), &[], &[], &[])
    }

    const fn error(name: &'static str) -> Error<'static> {
        Error::new(TypeName::from_static_str_unchecked(name), &[], &[])
    }
}
