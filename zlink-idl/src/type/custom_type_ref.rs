use core::{fmt, mem::MaybeUninit, ops::Deref};

use zlink_names::TypeName;

use crate::CustomType;

/// A reference to a custom type: its name, and its definition where that is known.
///
/// The IDL refers to custom types by their names, so the references in a parsed interface don't
/// have the definitions. Two references are equal if their names are.
#[derive(Clone)]
pub struct CustomTypeRef<'a>(Inner<'a>);

impl<'a> CustomTypeRef<'a> {
    /// A reference to the custom type that `definition` defines.
    pub const fn new(definition: &'a CustomType<'a>) -> Self {
        Self(Inner::Definition(Definition::new(definition)))
    }

    /// The name of the custom type.
    pub const fn name(&self) -> &TypeName<'a> {
        match &self.0 {
            Inner::Definition(definition) => definition.get().name(),
            Inner::Name(name) => name,
        }
    }

    /// The definition of the custom type, unless only its name is known.
    pub const fn definition(&self) -> Option<&'a CustomType<'a>> {
        match &self.0 {
            Inner::Definition(definition) => Some(definition.get()),
            Inner::Name(_) => None,
        }
    }
}

impl<'a> From<TypeName<'a>> for CustomTypeRef<'a> {
    fn from(name: TypeName<'a>) -> Self {
        Self(Inner::Name(name))
    }
}

impl<'a> TryFrom<&'a str> for CustomTypeRef<'a> {
    type Error = zlink_names::Error;

    fn try_from(name: &'a str) -> Result<Self, Self::Error> {
        TypeName::try_from(name).map(Self::from)
    }
}

impl<'a> Deref for CustomTypeRef<'a> {
    type Target = TypeName<'a>;

    fn deref(&self) -> &Self::Target {
        self.name()
    }
}

impl fmt::Debug for CustomTypeRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Not the definition, which can lead back to this reference.
        f.debug_tuple("CustomTypeRef").field(self.name()).finish()
    }
}

impl fmt::Display for CustomTypeRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.name(), f)
    }
}

impl PartialEq for CustomTypeRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.name() == other.name()
    }
}

impl Eq for CustomTypeRef<'_> {}

impl PartialEq<str> for CustomTypeRef<'_> {
    fn eq(&self, other: &str) -> bool {
        self.name() == other
    }
}

impl PartialEq<&str> for CustomTypeRef<'_> {
    fn eq(&self, other: &&str) -> bool {
        self.name() == *other
    }
}

#[derive(Clone)]
enum Inner<'a> {
    Definition(Definition<'a>),
    Name(TypeName<'a>),
}

/// The definition of a custom type, which can lead back to itself.
///
/// The compiler checks the value of a constant along with all that it refers to, and fails if that
/// leads back to the constant, as it does for a type that uses itself. It doesn't look into a
/// `MaybeUninit`, though.
#[derive(Clone, Copy)]
struct Definition<'a>(MaybeUninit<&'a CustomType<'a>>);

impl<'a> Definition<'a> {
    const fn new(definition: &'a CustomType<'a>) -> Self {
        Self(MaybeUninit::new(definition))
    }

    const fn get(&self) -> &'a CustomType<'a> {
        // SAFETY: `new`, the only place that creates these, initializes it.
        unsafe { self.0.assume_init() }
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;

    use super::*;
    use crate::{CustomObject, Field, Type, TypeRef};
    use zlink_names::FieldName;

    #[test]
    fn definition_can_lead_back_to_itself() {
        let node = NODE.as_custom().unwrap();
        assert_eq!(node, "Node");

        let object = node.definition().unwrap().as_object().unwrap();
        let next = object.fields().next().unwrap().ty().as_optional().unwrap();
        assert_eq!(next.as_custom().unwrap().definition(), node.definition());
        assert_eq!(
            format!("{NODE:?}"),
            "Custom(CustomTypeRef(TypeName(\"Node\")))"
        );
    }

    #[test]
    fn references_are_equal_if_the_names_are() {
        let by_name = CustomTypeRef::try_from("Node").unwrap();

        assert_eq!(by_name.definition(), None);
        assert_eq!(by_name, CustomTypeRef::new(&DEFINITION));
        assert_ne!(CustomTypeRef::try_from("Edge").unwrap(), by_name);
    }

    static DEFINITION: CustomType<'static> = {
        let name = TypeName::from_static_str_unchecked("Node");
        CustomType::Object(CustomObject::new(name, &[NEXT], &[]))
    };
    const NEXT: &Field<'static> = &Field::new(
        FieldName::from_static_str_unchecked("next"),
        OPTIONAL_NODE,
        &[],
    );
    const OPTIONAL_NODE: &Type<'static> = &Type::Optional(TypeRef::new(NODE));
    const NODE: &Type<'static> = &Type::Custom(CustomTypeRef::new(&DEFINITION));
}
