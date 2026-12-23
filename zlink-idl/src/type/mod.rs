//! Type definitions for Varlink IDL.

mod custom_type_ref;
pub use custom_type_ref::CustomTypeRef;

mod type_ref;
pub use type_ref::TypeRef;

use core::fmt;

use super::{EnumVariant, Field, List};

/// Represents a type in Varlink IDL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type<'a> {
    /// Boolean type.
    Bool,
    /// 64-bit signed integer.
    Int,
    /// 64-bit floating point.
    Float,
    /// UTF-8 string.
    String,
    /// Foreign untyped object.
    ForeignObject,
    /// Any JSON value (systemd extension).
    Any,
    /// Optional/nullable type.
    Optional(TypeRef<'a>),
    /// Array type.
    Array(TypeRef<'a>),
    /// Map type with string keys.
    Map(TypeRef<'a>),
    /// Custom named type reference.
    Custom(CustomTypeRef<'a>),
    /// Inline enum type.
    Enum(List<'a, EnumVariant<'a>>),
    /// Inline struct type.
    Object(List<'a, Field<'a>>),
}

impl<'a> Type<'a> {
    /// The child type if this type is optional.
    pub const fn as_optional(&self) -> Option<&TypeRef<'a>> {
        match self {
            Type::Optional(optional) => Some(optional),
            _ => None,
        }
    }

    /// The array element type if this type is an array.
    pub const fn as_array(&self) -> Option<&TypeRef<'a>> {
        match self {
            Type::Array(array) => Some(array),
            _ => None,
        }
    }

    /// The map value type if this type is a map.
    pub const fn as_map(&self) -> Option<&TypeRef<'a>> {
        match self {
            Type::Map(map) => Some(map),
            _ => None,
        }
    }

    /// The reference to the custom type if this type is a custom type.
    pub const fn as_custom(&self) -> Option<&CustomTypeRef<'a>> {
        match self {
            Type::Custom(custom) => Some(custom),
            _ => None,
        }
    }

    /// The enum variants if this type is an enum.
    pub const fn as_enum(&self) -> Option<&List<'a, EnumVariant<'a>>> {
        match self {
            Type::Enum(variants) => Some(variants),
            _ => None,
        }
    }

    /// The object fields if this type is an object.
    pub const fn as_object(&self) -> Option<&List<'a, Field<'a>>> {
        match self {
            Type::Object(fields) => Some(fields),
            _ => None,
        }
    }
}

impl<'a> fmt::Display for Type<'a> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Bool => write!(f, "bool"),
            Type::Int => write!(f, "int"),
            Type::Float => write!(f, "float"),
            Type::String => write!(f, "string"),
            Type::ForeignObject => write!(f, "object"),
            Type::Any => write!(f, "any"),
            Type::Optional(optional) => write!(f, "?{optional}"),
            Type::Array(array) => write!(f, "[]{array}"),
            Type::Map(map) => write!(f, "[string]{map}"),
            Type::Custom(custom) => write!(f, "{custom}"),
            Type::Enum(variants) => {
                // Check if any variant has comments to determine formatting
                let has_variant_comments = variants.iter().any(|v| v.has_comments());

                if has_variant_comments {
                    // Multi-line format when any variant has comments
                    writeln!(f, "(")?;
                    let last = variants.len().saturating_sub(1);
                    for (i, variant) in variants.iter().enumerate() {
                        // Write comments first
                        for comment in variant.comments() {
                            writeln!(f, "\t{}", comment)?;
                        }
                        // Then write the variant name, comma-separated
                        if i == last {
                            writeln!(f, "\t{}", variant.name())?;
                        } else {
                            writeln!(f, "\t{},", variant.name())?;
                        }
                    }
                    write!(f, ")")
                } else {
                    // Single-line format when no variants have comments
                    write!(f, "(")?;
                    let mut first = true;
                    for variant in variants.iter() {
                        if !first {
                            write!(f, ", ")?;
                        }
                        first = false;
                        write!(f, "{}", variant)?;
                    }
                    write!(f, ")")
                }
            }
            Type::Object(fields) => {
                write!(f, "(")?;
                let mut first = true;
                for field in fields.iter() {
                    if !first {
                        write!(f, ", ")?;
                    }
                    first = false;
                    write!(f, "{field}")?;
                }
                write!(f, ")")
            }
        }
    }
}

impl<'a> PartialEq<TypeRef<'a>> for Type<'a> {
    fn eq(&self, other: &TypeRef<'a>) -> bool {
        self == other.inner()
    }
}

#[cfg(test)]
mod tests {
    use alloc::{string::ToString, vec};

    use super::*;
    use crate::{Comment, EnumVariant};

    #[test]
    fn type_names() {
        use core::fmt::Write;
        let mut buf = String::new();

        buf.clear();
        write!(buf, "{}", Type::Bool).unwrap();
        assert_eq!(buf, "bool");

        buf.clear();
        write!(buf, "{}", Type::Int).unwrap();
        assert_eq!(buf, "int");

        buf.clear();
        write!(buf, "{}", Type::Float).unwrap();
        assert_eq!(buf, "float");

        buf.clear();
        write!(buf, "{}", Type::String).unwrap();
        assert_eq!(buf, "string");

        buf.clear();
        write!(buf, "{}", Type::ForeignObject).unwrap();
        assert_eq!(buf, "object");

        buf.clear();
        write!(buf, "{}", Type::Any).unwrap();
        assert_eq!(buf, "any");
    }

    #[test]
    fn complex_type_names() {
        // Test with const-friendly borrowed variants
        const INT_TYPE: Type<'static> = Type::Int;
        const STRING_TYPE: Type<'static> = Type::String;
        const BOOL_TYPE: Type<'static> = Type::Bool;

        use core::fmt::Write;
        let mut buf = String::new();

        buf.clear();
        write!(buf, "{}", Type::Optional(TypeRef::new(&INT_TYPE))).unwrap();
        assert_eq!(buf, "?int");

        buf.clear();
        write!(buf, "{}", Type::Array(TypeRef::new(&STRING_TYPE))).unwrap();
        assert_eq!(buf, "[]string");

        buf.clear();
        write!(buf, "{}", Type::Map(TypeRef::new(&BOOL_TYPE))).unwrap();
        assert_eq!(buf, "[string]bool");

        // Test with owned variants
        assert_eq!(
            Type::Optional(TypeRef::new_owned(Type::Int)).to_string(),
            "?int"
        );
        assert_eq!(
            Type::Array(TypeRef::new_owned(Type::String)).to_string(),
            "[]string"
        );

        // Test complex nested types
        let nested_type = Type::Array(TypeRef::new_owned(Type::Optional(TypeRef::new_owned(
            Type::String,
        ))));
        assert_eq!(nested_type.to_string(), "[]?string");

        // Test inline enum
        let enum_type = Type::Enum(List::from(vec![
            EnumVariant::new("one".try_into().unwrap(), &[]),
            EnumVariant::new("two".try_into().unwrap(), &[]),
            EnumVariant::new("three".try_into().unwrap(), &[]),
        ]));
        assert_eq!(enum_type.to_string(), "(one, two, three)");

        // Test inline struct
        let struct_type = Type::Object(List::from(vec![
            Field::new("first".try_into().unwrap(), &Type::Int, &[]),
            Field::new("second".try_into().unwrap(), &Type::String, &[]),
        ]));
        assert_eq!(struct_type.to_string(), "(first: int, second: string)");
    }

    #[test]
    fn inline_enum_formatting_with_and_without_comments() {
        use core::fmt::Write;

        // Test single-line format when no variants have comments
        let var1 = EnumVariant::new("red".try_into().unwrap(), &[]);
        let var2 = EnumVariant::new("green".try_into().unwrap(), &[]);
        let var3 = EnumVariant::new("blue".try_into().unwrap(), &[]);
        let variants_no_comments = [&var1, &var2, &var3];
        let enum_no_comments = Type::Enum(List::from(&variants_no_comments[..]));

        let mut buf = String::new();
        write!(buf, "{}", enum_no_comments).unwrap();
        assert_eq!(buf, "(red, green, blue)");

        // Test multi-line format when any variant has comments
        let comment_refs = [&Comment::new("Primary color")];
        let var_with_comment = EnumVariant::new("red".try_into().unwrap(), &comment_refs);
        let var_without_comment1 = EnumVariant::new("green".try_into().unwrap(), &[]);
        let var_without_comment2 = EnumVariant::new("blue".try_into().unwrap(), &[]);
        let variants_with_comments = [
            &var_with_comment,
            &var_without_comment1,
            &var_without_comment2,
        ];
        let enum_with_comments = Type::Enum(List::from(&variants_with_comments[..]));

        let mut buf = String::new();
        write!(buf, "{}", enum_with_comments).unwrap();
        assert_eq!(buf, "(\n\t# Primary color\n\tred,\n\tgreen,\n\tblue\n)");
    }
}
