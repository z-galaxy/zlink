//! Compile-time assertions for interface descriptions.
//!
//! These const functions are used by the `#[interface]` macro to verify at compile time that
//! any custom types referenced in method signatures, errors and other custom types are declared in
//! `types = [...]`, and that the types, methods and errors have unique names.

use crate::{idl, names::TypeName};

/// Assert at compile time that every custom type referenced by a field of a type in `types` is
/// listed in `declared`.
///
/// # Panics
///
/// Panics at compile time if any field type is (or contains) a `Custom(name)` that is not in
/// `declared`.
pub const fn assert_custom_types_declared(
    types: &[&idl::CustomType<'_>],
    declared: &[&TypeName<'_>],
) {
    let mut i = 0;
    while i < types.len() {
        if let Some(object) = types[i].as_object() {
            let fields = object
                .fields_as_slice()
                .expect("the fields of a custom type in a constant are borrowed");
            assert_params_declared(fields, declared);
        }
        i += 1;
    }
}

/// Assert at compile time that every custom type referenced by a field of an error in `errors` is
/// listed in `declared`.
///
/// # Panics
///
/// Panics at compile time if any field type is (or contains) a `Custom(name)` that is not in
/// `declared`.
pub const fn assert_errors_declared(errors: &[&idl::Error<'_>], declared: &[&TypeName<'_>]) {
    let mut i = 0;
    while i < errors.len() {
        let fields = errors[i]
            .fields_as_slice()
            .expect("the fields of an error in a constant are borrowed");
        assert_params_declared(fields, declared);
        i += 1;
    }
}

/// Assert at compile time that every parameter in `params` whose type is a custom type
/// reference has its name listed in `declared`.
///
/// This is the batch version of [`assert_type_declared`] used for checking method output
/// parameters, where the full `&[&Parameter]` slice is available as a const.
///
/// # Panics
///
/// Panics at compile time if any parameter type is (or contains) a `Custom(name)` that
/// is not in `declared`.
pub const fn assert_params_declared(params: &[&idl::Parameter<'_>], declared: &[&TypeName<'_>]) {
    let mut i = 0;
    while i < params.len() {
        assert_type_declared(params[i].ty(), declared);
        i += 1;
    }
}

/// Assert at compile time that if a type is a custom type reference, its name appears in
/// the declared types list.
///
/// This is called by generated code from the `#[interface]` macro. If the assertion fails,
/// compilation stops with a message telling the user to add the type to `types = [...]`.
///
/// # Panics
///
/// Panics at compile time if `ty` is (or contains) a `Custom(name)` that is not in
/// `declared`.
pub const fn assert_type_declared(ty: &idl::Type<'_>, declared: &[&TypeName<'_>]) {
    match ty {
        idl::Type::Custom(name) => assert!(
            name_in_list(name, declared),
            "custom type used in method signature, error or other type is not declared in \
             `types = [...]`; add it to the `types` list on the \
             `#[zlink(interface = \"...\", types = [...])]` attribute"
        ),
        idl::Type::Optional(inner) | idl::Type::Array(inner) | idl::Type::Map(inner) => {
            assert_type_declared(inner.inner(), declared)
        }
        idl::Type::Object(fields) => {
            let fields = fields
                .as_borrowed()
                .expect("the fields of an object in a constant are borrowed");
            assert_params_declared(fields, declared)
        }
        _ => (),
    }
}

/// Assert at compile time that the types, methods and errors of an interface have unique names,
/// given the names of its types and methods, and its merged errors.
///
/// # Panics
///
/// Panics at compile time if one of `names` is the name of another one, or of an error.
pub const fn assert_names_unique(names: &[&TypeName<'_>], errors: &[&idl::Error<'_>]) {
    let mut i = 0;
    while i < names.len() {
        assert_name_unused(names[i], names.split_at(i).0);
        i += 1;
    }

    let mut i = 0;
    while i < errors.len() {
        assert_name_unused(errors[i].name(), names);
        i += 1;
    }
}

// Manual const-compatible string comparison helpers.
//
// `PartialEq` for `[u8]`/`str` is not yet const-stable (see
// https://github.com/rust-lang/rust/issues/143874), so we roll our own
// byte-by-byte comparison. Remove these once const `PartialEq` is stabilized.
pub(super) const fn str_eq(a: &str, b: &str) -> bool {
    bytes_eq(a.as_bytes(), b.as_bytes())
}

const fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn assert_name_unused(name: &TypeName<'_>, used: &[&TypeName<'_>]) {
    assert!(
        !name_in_list(name, used),
        "two of the types, methods and errors of the interface have the same name; rename one of \
         them with `#[zlink(rename = \"...\")]`, or, if it's the type of a reply, derive \
         `introspect::Type` for it instead of listing it in `types = [...]`; if they are one type, \
         listed by two different paths, use the same path everywhere"
    );
}

const fn name_in_list(name: &TypeName<'_>, declared: &[&TypeName<'_>]) -> bool {
    let mut i = 0;
    while i < declared.len() {
        if str_eq(name.as_str(), declared[i].as_str()) {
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
        idl::{CustomObject, CustomType, Error, Field, List, Type, TypeRef},
        names::FieldName,
    };

    /// The names of the declared types, as the `#[interface]` macro lists them.
    const DECLARED: &[&TypeName<'static>] = &[
        &TypeName::from_static_str_unchecked("Book"),
        &TypeName::from_static_str_unchecked("Album"),
    ];

    #[test]
    fn primitive_types_always_pass() {
        // Primitives should never trigger the assertion, even with an empty declared list.
        const _: () = {
            assert_type_declared(&Type::Bool, &[]);
            assert_type_declared(&Type::Int, &[]);
            assert_type_declared(&Type::Float, &[]);
            assert_type_declared(&Type::String, &[]);
            assert_type_declared(&Type::ForeignObject, &[]);
            assert_type_declared(&Type::Any, &[]);
        };
    }

    #[test]
    fn custom_type_passes_when_declared() {
        // As in the `TYPE`s that the macros generate, the types are behind references: a name has
        // a destructor, which can't run in `const` context.
        const BOOK: &Type<'static> = &Type::Custom(TypeName::from_static_str_unchecked("Book"));
        const ALBUM: &Type<'static> = &Type::Custom(TypeName::from_static_str_unchecked("Album"));
        const _: () = {
            assert_type_declared(BOOK, DECLARED);
            assert_type_declared(ALBUM, DECLARED);
        };
    }

    #[test]
    fn nested_custom_type_passes_when_declared() {
        // Optional<Custom>, Array<Custom>, Map<Custom> should all be checked.
        // These can't be const because TypeRef contains a Box variant with Drop.
        static BOOK: Type<'static> = Type::Custom(TypeName::from_static_str_unchecked("Book"));
        assert_type_declared(&Type::Optional(TypeRef::new(&BOOK)), DECLARED);
        assert_type_declared(&Type::Array(TypeRef::new(&BOOK)), DECLARED);
        assert_type_declared(&Type::Map(TypeRef::new(&BOOK)), DECLARED);
    }

    #[test]
    fn custom_type_in_other_types_passes_when_declared() {
        const _: () = {
            assert_type_declared(LOAN, DECLARED);
            assert_custom_types_declared(&[SHELF], DECLARED);
        };
    }

    #[test]
    fn custom_type_in_error_passes_when_declared() {
        const _: () = assert_errors_declared(&[ALREADY_LENT], DECLARED);
    }

    #[test]
    fn unique_names_pass() {
        const _: () = assert_names_unique(DECLARED, &[ALREADY_LENT]);
    }

    #[test]
    #[should_panic(expected = "not declared in `types = [...]`")]
    fn undeclared_custom_type_panics() {
        assert_type_declared(&Type::Custom("Missing".try_into().unwrap()), DECLARED);
    }

    #[test]
    #[should_panic(expected = "not declared in `types = [...]`")]
    fn undeclared_nested_custom_type_panics() {
        static MISSING: Type<'static> =
            Type::Custom(TypeName::from_static_str_unchecked("Missing"));
        assert_type_declared(&Type::Optional(TypeRef::new(&MISSING)), DECLARED);
    }

    #[test]
    #[should_panic(expected = "not declared in `types = [...]`")]
    fn undeclared_custom_type_in_inline_object_panics() {
        assert_type_declared(LOAN, &[]);
    }

    #[test]
    #[should_panic(expected = "not declared in `types = [...]`")]
    fn undeclared_custom_type_in_custom_type_panics() {
        assert_custom_types_declared(&[SHELF], &[]);
    }

    #[test]
    #[should_panic(expected = "not declared in `types = [...]`")]
    fn undeclared_custom_type_in_error_panics() {
        assert_errors_declared(&[ALREADY_LENT], &[]);
    }

    #[test]
    #[should_panic(expected = "have the same name")]
    fn type_named_like_a_method_panics() {
        let name = TypeName::from_static_str_unchecked("Lend");
        assert_names_unique(&[&name, &name], &[]);
    }

    #[test]
    #[should_panic(expected = "have the same name")]
    fn error_named_like_a_type_panics() {
        let not_found = Error::new(TypeName::from_static_str_unchecked("NotFound"), &[], &[]);
        let name = TypeName::from_static_str_unchecked("AlreadyLent");
        assert_names_unique(&[&name], &[&not_found, ALREADY_LENT]);
    }

    /// An inline object that references the type `Book`.
    const LOAN: &Type<'static> = &Type::Object(List::Borrowed(&[BOOK]));

    /// A custom type that references the type `Book`.
    const SHELF: &CustomType<'static> = &CustomType::Object(CustomObject::new(
        TypeName::from_static_str_unchecked("Shelf"),
        &[BOOK],
        &[],
    ));

    /// An error that references the type `Book`.
    const ALREADY_LENT: &Error<'static> = &Error::new(
        TypeName::from_static_str_unchecked("AlreadyLent"),
        &[BOOK],
        &[],
    );

    const BOOK: &Field<'static> = &{
        const TYPE: &Type<'static> = &Type::Custom(TypeName::from_static_str_unchecked("Book"));

        Field::new(FieldName::from_static_str_unchecked("book"), TYPE, &[])
    };
}
