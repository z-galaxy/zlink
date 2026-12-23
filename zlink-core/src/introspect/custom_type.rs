/// Custom type introspection.
///
/// This trait is similar to [`crate::introspect::Type`] but provides custom type definitions
/// that include the type name and are suitable for IDL generation. While
/// [`crate::introspect::Type`] returns inline type information, this trait returns named custom
/// type definitions.
///
/// # Examples
///
/// The derive macro implements both traits for a type. Here is how to do that by hand:
///
/// ```rust
/// use zlink_core::introspect::{CustomType, Type};
/// use zlink_core::idl::{self, CustomObject, CustomTypeRef, Field};
/// use zlink_core::names::{FieldName, TypeName};
///
/// struct Point {
///     x: f64,
///     y: f64,
/// }
///
/// impl CustomType for Point {
///     const CUSTOM_TYPE: &'static idl::CustomType<'static> = &POINT;
/// }
///
/// impl Type for Point {
///     const TYPE: &'static idl::Type<'static> = &idl::Type::Custom(CustomTypeRef::new(&POINT));
/// }
///
/// static POINT: idl::CustomType<'static> = {
///     // `static` items can't use the validating conversions, so the names are not checked.
///     static FIELD_X: Field<'static> = Field::new(
///         FieldName::from_static_str_unchecked("x"),
///         &zlink_core::idl::Type::Float,
///         &[],
///     );
///     static FIELD_Y: Field<'static> = Field::new(
///         FieldName::from_static_str_unchecked("y"),
///         &zlink_core::idl::Type::Float,
///         &[],
///     );
///     static FIELDS: &[&Field<'static>] = &[&FIELD_X, &FIELD_Y];
///
///     let name = TypeName::from_static_str_unchecked("Point");
///     idl::CustomType::Object(CustomObject::new(name, FIELDS, &[]))
/// };
/// ```
///
/// The definition is in a `static`, rather than in the constant, so that the type can also use
/// itself, directly or through other types: a constant can't depend on itself.
pub trait CustomType {
    /// The custom type information including the type name.
    const CUSTOM_TYPE: &'static crate::idl::CustomType<'static>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        idl::{self, CustomEnum, CustomObject, EnumVariant, Field},
        introspect,
        names::{FieldName, TypeName},
    };

    // Test implementation for a custom struct type
    struct TestPoint;

    impl CustomType for TestPoint {
        const CUSTOM_TYPE: &'static idl::CustomType<'static> = &{
            // `const` items can't use the validating conversions.
            static FIELD_X: Field<'static> = Field::new(
                FieldName::from_static_str_unchecked("x"),
                <f64 as introspect::Type>::TYPE,
                &[],
            );
            static FIELD_Y: Field<'static> = Field::new(
                FieldName::from_static_str_unchecked("y"),
                <f64 as introspect::Type>::TYPE,
                &[],
            );
            static FIELDS: &[&Field<'static>] = &[&FIELD_X, &FIELD_Y];

            idl::CustomType::Object(CustomObject::new(
                TypeName::from_static_str_unchecked("Point"),
                FIELDS,
                &[],
            ))
        };
    }

    // Test implementation for a custom enum type
    struct TestStatus;

    impl CustomType for TestStatus {
        const CUSTOM_TYPE: &'static idl::CustomType<'static> = &{
            // `const` items can't use the validating conversions.
            static VARIANT_ACTIVE: EnumVariant<'static> =
                EnumVariant::new(FieldName::from_static_str_unchecked("Active"), &[]);
            static VARIANT_INACTIVE: EnumVariant<'static> =
                EnumVariant::new(FieldName::from_static_str_unchecked("Inactive"), &[]);
            static VARIANT_PENDING: EnumVariant<'static> =
                EnumVariant::new(FieldName::from_static_str_unchecked("Pending"), &[]);
            static VARIANTS: &[&EnumVariant<'static>] =
                &[&VARIANT_ACTIVE, &VARIANT_INACTIVE, &VARIANT_PENDING];

            idl::CustomType::Enum(CustomEnum::new(
                TypeName::from_static_str_unchecked("Status"),
                VARIANTS,
                &[],
            ))
        };
    }

    #[test]
    fn custom_struct_type() {
        match TestPoint::CUSTOM_TYPE {
            idl::CustomType::Object(obj) => {
                assert_eq!(obj.name(), "Point");

                let fields: Vec<_> = obj.fields().collect();
                assert_eq!(fields.len(), 2);

                assert_eq!(fields[0].name(), "x");
                assert_eq!(fields[0].ty(), &idl::Type::Float);

                assert_eq!(fields[1].name(), "y");
                assert_eq!(fields[1].ty(), &idl::Type::Float);
            }
            _ => panic!("Expected custom object type"),
        }
    }

    #[test]
    fn custom_enum_type() {
        match TestStatus::CUSTOM_TYPE {
            idl::CustomType::Enum(enm) => {
                assert_eq!(enm.name(), "Status");

                let variants: Vec<_> = enm.variants().collect();
                assert_eq!(variants.len(), 3);

                assert_eq!(variants[0].name(), "Active");
                assert_eq!(variants[1].name(), "Inactive");
                assert_eq!(variants[2].name(), "Pending");
            }
            _ => panic!("Expected custom enum type"),
        }
    }

    #[test]
    fn const_compatibility() {
        // Verify that TYPE can be used in const contexts
        const _POINT_TYPE: &idl::CustomType<'static> = TestPoint::CUSTOM_TYPE;
        const _STATUS_TYPE: &idl::CustomType<'static> = TestStatus::CUSTOM_TYPE;
    }

    #[test]
    fn type_name_access() {
        assert_eq!(TestPoint::CUSTOM_TYPE.name(), "Point");
        assert_eq!(TestStatus::CUSTOM_TYPE.name(), "Status");
    }

    #[test]
    fn type_variant_checking() {
        assert!(TestPoint::CUSTOM_TYPE.is_object());
        assert!(!TestPoint::CUSTOM_TYPE.is_enum());

        assert!(!TestStatus::CUSTOM_TYPE.is_object());
        assert!(TestStatus::CUSTOM_TYPE.is_enum());
    }
}
