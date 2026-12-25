//! How the lists in the definitions are written in the IDL.

use core::fmt::{self, Display};

use super::{Comment, EnumVariant, List};

/// The comments on a definition, which go on the lines before it.
pub(crate) struct Comments<'l, 'a>(pub(crate) &'l List<'a, Comment<'a>>);

impl Display for Comments<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0
            .iter()
            .try_for_each(|comment| writeln!(f, "{comment}"))
    }
}

/// The items of a list, such as the fields of an object, in parentheses.
pub(crate) struct Items<'l, 'a, T>(pub(crate) &'l List<'a, T>);

impl<T> Display for Items<'_, '_, T>
where
    T: Display,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(")?;
        for (i, item) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            item.fmt(f)?;
        }
        f.write_str(")")
    }
}

/// The variants of an enum in parentheses: on lines of their own if any of them has comments.
pub(crate) struct Variants<'l, 'a>(pub(crate) &'l List<'a, EnumVariant<'a>>);

impl Display for Variants<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.0.iter().any(EnumVariant::has_comments) {
            return Items(self.0).fmt(f);
        }

        f.write_str("(\n")?;
        for (i, variant) in self.0.iter().enumerate() {
            for comment in variant.comments() {
                writeln!(f, "\t{comment}")?;
            }
            let separator = if i == self.0.len() - 1 { "" } else { "," };
            writeln!(f, "\t{}{separator}", variant.name())?;
        }
        f.write_str(")")
    }
}
