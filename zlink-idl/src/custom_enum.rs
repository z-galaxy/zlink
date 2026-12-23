//! Enum type definition for Varlink IDL.

use core::fmt;

use alloc::vec::Vec;

use zlink_names::TypeName;

use super::{EnumVariant, List};

/// An enum type definition in Varlink IDL (enum-like with named variants).
#[derive(Debug, Clone, Eq)]
pub struct CustomEnum<'a> {
    /// The name of the enum type.
    name: TypeName<'a>,
    /// The variants of the enum type.
    variants: List<'a, EnumVariant<'a>>,
    /// The comments associated with this enum type.
    comments: List<'a, super::Comment<'a>>,
}

impl<'a> CustomEnum<'a> {
    /// Creates a new enum type with the given name, borrowed variants, and comments.
    ///
    /// As this is a `const fn`, it takes a name that is already validated. In `const` contexts,
    /// make one with [`TypeName::from_static_str_unchecked`]. For anything else that converts
    /// into a [`TypeName`], such as a string slice, use [`CustomEnum::new_owned`].
    pub const fn new(
        name: TypeName<'a>,
        variants: &'a [&'a EnumVariant<'a>],
        comments: &'a [&'a super::Comment<'a>],
    ) -> Self {
        Self {
            name,
            variants: List::Borrowed(variants),
            comments: List::Borrowed(comments),
        }
    }

    /// Creates a new enum type with the given name, owned variants, and comments.
    ///
    /// The name can be anything that converts into a [`TypeName`], such as a string slice.
    ///
    /// # Errors
    ///
    /// If `name` doesn't convert into a [`TypeName`], e.g. because it is a string that is not a
    /// valid type name.
    pub fn new_owned<N>(
        name: N,
        variants: Vec<EnumVariant<'a>>,
        comments: Vec<super::Comment<'a>>,
    ) -> Result<Self, N::Error>
    where
        N: TryInto<TypeName<'a>>,
    {
        Ok(Self {
            name: name.try_into()?,
            variants: List::from(variants),
            comments: List::from(comments),
        })
    }

    /// Returns the name of the enum type.
    pub const fn name(&self) -> &TypeName<'a> {
        &self.name
    }

    /// Returns an iterator over the variants of the enum type.
    pub fn variants(&self) -> impl Iterator<Item = &EnumVariant<'a>> {
        self.variants.iter()
    }

    /// The variants as a slice, if they are borrowed.
    pub const fn variants_as_slice(&self) -> Option<&[&EnumVariant<'a>]> {
        self.variants.as_borrowed()
    }

    /// Returns an iterator over the comments associated with this enum type.
    pub fn comments(&self) -> impl Iterator<Item = &super::Comment<'a>> {
        self.comments.iter()
    }
}

impl<'a> fmt::Display for CustomEnum<'a> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Comments first
        for comment in self.comments.iter() {
            writeln!(f, "{comment}")?;
        }

        // Check if any variant has comments to determine formatting
        let has_variant_comments = self.variants.iter().any(|v| v.has_comments());

        if has_variant_comments {
            // Multi-line format when any variant has comments
            writeln!(f, "type {} (", self.name)?;
            let last = self.variants.len().saturating_sub(1);
            for (i, variant) in self.variants.iter().enumerate() {
                // Write comments first
                for comment in variant.comments() {
                    writeln!(f, "\t{}", comment)?;
                }
                // Then write the variant name
                if i == last {
                    writeln!(f, "\t{}", variant.name())?;
                } else {
                    writeln!(f, "\t{},", variant.name())?;
                }
            }
            write!(f, ")")
        } else {
            // Single-line format when no variants have comments
            write!(f, "type {} (", self.name)?;
            let mut first = true;
            for variant in self.variants.iter() {
                if !first {
                    write!(f, ", ")?;
                }
                first = false;
                write!(f, "{}", variant)?;
            }
            write!(f, ")")
        }
    }
}

impl<'a> PartialEq for CustomEnum<'a> {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.variants == other.variants
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use crate::{Comment, EnumVariant};
    use core::fmt::Write;

    #[test]
    fn display_with_comments() {
        let comment1 = Comment::new("Status enumeration");
        let comment2 = Comment::new("Represents current state");
        let comments = [&comment1, &comment2];

        let var1 = EnumVariant::new("active".try_into().unwrap(), &[]);
        let var2 = EnumVariant::new("inactive".try_into().unwrap(), &[]);
        let var3 = EnumVariant::new("pending".try_into().unwrap(), &[]);
        let variants = [&var1, &var2, &var3];

        let custom_enum = CustomEnum::new("Status".try_into().unwrap(), &variants, &comments);
        let mut displayed = String::new();
        write!(&mut displayed, "{}", custom_enum).unwrap();
        assert_eq!(
            displayed,
            "# Status enumeration\n# Represents current state\ntype Status (active, inactive, pending)"
        );
    }

    #[test]
    fn display_with_variant_comments() {
        let var_comment = Comment::new("The active state");
        let var1 = EnumVariant::new_owned("active", vec![var_comment]).unwrap();
        let var2 = EnumVariant::new_owned("inactive", vec![]).unwrap();
        let custom_enum = CustomEnum::new_owned("Status", vec![var1, var2], vec![]).unwrap();

        let mut displayed = String::new();
        write!(&mut displayed, "{}", custom_enum).unwrap();
        assert_eq!(
            displayed,
            "type Status (\n\t# The active state\n\tactive,\n\tinactive\n)"
        );
    }

    #[test]
    fn comprehensive_enum_with_per_variant_comments() {
        // Test enum-level comments plus per-variant comments
        let enum_comment = Comment::new("Status enumeration with detailed docs");

        let active_comment = Comment::new("System is operational");
        let inactive_comment = Comment::new("System is stopped");
        let pending_comment = Comment::new("System is starting up");

        let var1 = EnumVariant::new_owned("active", vec![active_comment]).unwrap();
        let var2 = EnumVariant::new_owned("inactive", vec![inactive_comment]).unwrap();
        let var3 = EnumVariant::new_owned("pending", vec![pending_comment]).unwrap();

        let custom_enum =
            CustomEnum::new_owned("SystemStatus", vec![var1, var2, var3], vec![enum_comment])
                .unwrap();

        // Test that we can access all the information
        assert_eq!(custom_enum.name(), "SystemStatus");
        assert_eq!(custom_enum.variants().count(), 3);
        assert_eq!(custom_enum.comments().count(), 1);

        // Test display output includes both enum and variant comments
        let mut displayed = String::new();
        write!(&mut displayed, "{}", custom_enum).unwrap();

        // Should contain enum comment
        assert!(displayed.contains("Status enumeration with detailed docs"));
        // Should contain variant comments on separate lines
        assert!(displayed.contains("# System is operational\n\tactive"));
        assert!(displayed.contains("# System is stopped\n\tinactive"));
        assert!(displayed.contains("# System is starting up\n\tpending"));
    }

    #[test]
    fn formatting_with_and_without_comments() {
        // Test single-line format when no variants have comments
        let var1 = EnumVariant::new("red".try_into().unwrap(), &[]);
        let var2 = EnumVariant::new("green".try_into().unwrap(), &[]);
        let var3 = EnumVariant::new("blue".try_into().unwrap(), &[]);
        let variants_no_comments = [&var1, &var2, &var3];

        let enum_no_comments =
            CustomEnum::new("Color".try_into().unwrap(), &variants_no_comments, &[]);
        let mut displayed = String::new();
        write!(&mut displayed, "{}", enum_no_comments).unwrap();
        assert_eq!(displayed, "type Color (red, green, blue)");

        // Test multi-line format when any variant has comments
        let comment = Comment::new("Primary color");
        let comment_refs = [&comment];
        let var_with_comment = EnumVariant::new("red".try_into().unwrap(), &comment_refs);
        let var_without_comment1 = EnumVariant::new("green".try_into().unwrap(), &[]);
        let var_without_comment2 = EnumVariant::new("blue".try_into().unwrap(), &[]);
        let variants_with_comments = [
            &var_with_comment,
            &var_without_comment1,
            &var_without_comment2,
        ];

        let enum_with_comments =
            CustomEnum::new("Color".try_into().unwrap(), &variants_with_comments, &[]);
        let mut displayed = String::new();
        write!(&mut displayed, "{}", enum_with_comments).unwrap();
        assert_eq!(
            displayed,
            "type Color (\n\t# Primary color\n\tred,\n\tgreen,\n\tblue\n)"
        );
    }

    #[test]
    fn new_owned_rejects_an_invalid_name() {
        let custom_enum = CustomEnum::new_owned("Status", vec![], vec![]).unwrap();
        assert_eq!(custom_enum.name(), "Status");

        assert_eq!(
            CustomEnum::new_owned("status", vec![], vec![]).unwrap_err(),
            zlink_names::Error::InvalidTypeName
        );
    }
}
