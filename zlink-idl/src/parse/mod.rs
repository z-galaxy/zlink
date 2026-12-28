//! Parsing of Varlink IDL.
//!
//! An [`Interface`] is parsed from a string through its [`TryFrom`] implementation, which
//! returns an [`Error`] on failure.

use winnow::{
    ModalResult, Parser,
    ascii::{multispace0, multispace1},
    combinator::{alt, cut_err, delimited, fail, opt, preceded, repeat, separated},
    error::{ErrMode, InputError},
    token::{literal, take_while},
};
use zlink_names::parse::{field_name, interface_name, type_name};

mod error;
pub use error::Error;

use super::{
    Comment, CustomEnum, CustomObject, CustomType, EnumVariant, Field, Interface, List, Method,
    Type, TypeRef,
};

use alloc::{format, string::ToString, vec::Vec};

/// Parse a `# ... eol` comment as inter-token whitespace, discarding its
/// content. Used by [`ws`].
fn comment_as_ws<'a>(input: &mut &'a [u8]) -> ModalResult<(), InputError<&'a [u8]>> {
    (
        literal("#"),
        take_while(0.., |c: u8| c != b'\n' && c != b'\r'),
        opt(alt((literal("\r\n"), literal("\n"), literal("\r")))),
    )
        .void()
        .parse_next(input)
}

/// Parse whitespace and comments according to Varlink grammar.
/// The `_` production in Varlink grammar: whitespace / comment / eol_r.
fn ws<'a>(input: &mut &'a [u8]) -> ModalResult<(), InputError<&'a [u8]>> {
    repeat(0.., alt((multispace1.void(), comment_as_ws))).parse_next(input)
}

/// Parse only whitespace (not comments) - used in interface parsing where comments are members.
fn whitespace_only<'a>(input: &mut &'a [u8]) -> ModalResult<(), InputError<&'a [u8]>> {
    multispace0.void().parse_next(input)
}

/// Parse a primitive type.
fn primitive_type<'a>(input: &mut &'a [u8]) -> ModalResult<Type<'a>, InputError<&'a [u8]>> {
    alt((
        literal("bool").map(|_| Type::Bool),
        literal("int").map(|_| Type::Int),
        literal("float").map(|_| Type::Float),
        literal("string").map(|_| Type::String),
        literal("object").map(|_| Type::ForeignObject),
        literal("any").map(|_| Type::Any),
    ))
    .parse_next(input)
}

/// Parse a field in a struct or parameter list. Its type is `depth` levels deep.
fn field<'a>(depth: usize) -> impl Parser<&'a [u8], Field<'a>, ErrMode<InputError<&'a [u8]>>> {
    (
        parse_preceding_comments,
        field_name,
        preceded((ws, literal(":"), ws), varlink_type(depth)),
    )
        .map(|(comments, name, ty)| {
            // The name is a `FieldName` already, so there is no conversion that can fail.
            let Ok(field) = Field::new_owned(name, ty, comments);

            field
        })
}

/// Parse an enum variant: any preceding comments followed by the variant name.
fn enum_variant<'a>(input: &mut &'a [u8]) -> ModalResult<EnumVariant<'a>, InputError<&'a [u8]>> {
    (parse_preceding_comments, field_name)
        .map(|(comments, name)| {
            let Ok(variant) = EnumVariant::new_owned(name, comments);

            variant
        })
        .parse_next(input)
}

/// Parse an inline type (struct or enum) that is `depth` levels deep.
fn inline_type<'a>(depth: usize) -> impl Parser<&'a [u8], Type<'a>, ErrMode<InputError<&'a [u8]>>> {
    members(depth + 1).map(|members| match members {
        Members::Fields(fields) => Type::Object(List::from(fields)),
        Members::Variants(variants) => Type::Enum(List::from(variants)),
    })
}

/// Parse an element type (primitive, custom, or inline) that is `depth` levels deep.
fn element_type<'a>(
    depth: usize,
) -> impl Parser<&'a [u8], Type<'a>, ErrMode<InputError<&'a [u8]>>> {
    let custom_type = type_name.map(|name| Type::Custom(name.into()));

    alt((primitive_type, custom_type, inline_type(depth)))
}

/// Parse an optional type, `?type`, that is `depth` levels deep.
fn optional_type<'a>(
    depth: usize,
) -> impl Parser<&'a [u8], Type<'a>, ErrMode<InputError<&'a [u8]>>> {
    preceded(literal("?"), non_optional_type(depth))
        .map(|inner| Type::Optional(TypeRef::new_owned(inner)))
}

/// Parse any type except optional that is `depth` levels deep. An optional type can't be optional
/// again.
fn non_optional_type<'a>(
    depth: usize,
) -> impl Parser<&'a [u8], Type<'a>, ErrMode<InputError<&'a [u8]>>> {
    alt((array_type(depth), map_type(depth), element_type(depth)))
}

/// Parse an array type, `[]type`, that is `depth` levels deep.
fn array_type<'a>(depth: usize) -> impl Parser<&'a [u8], Type<'a>, ErrMode<InputError<&'a [u8]>>> {
    preceded(literal("[]"), varlink_type(depth + 1))
        .map(|inner| Type::Array(TypeRef::new_owned(inner)))
}

/// Parse a map type, `[string]type`, that is `depth` levels deep.
fn map_type<'a>(depth: usize) -> impl Parser<&'a [u8], Type<'a>, ErrMode<InputError<&'a [u8]>>> {
    preceded(literal("[string]"), varlink_type(depth + 1))
        .map(|inner| Type::Map(TypeRef::new_owned(inner)))
}

/// Parse any Varlink type that is `depth` levels deep. Each array, map and inline type that it's
/// inside of is one level.
fn varlink_type<'a>(
    depth: usize,
) -> impl Parser<&'a [u8], Type<'a>, ErrMode<InputError<&'a [u8]>>> {
    move |input: &mut &'a [u8]| {
        if depth > MAX_DEPTH {
            return cut_err(fail).parse_next(input);
        }

        // This closure builds the parser each time it runs. A parser that holds itself can't be
        // built.
        alt((optional_type(depth), non_optional_type(depth))).parse_next(input)
    }
}

/// How many levels deep a type can be (see [`varlink_type`]).
///
/// Each level takes up some of the stack, both while it's parsed and while the parsed type is used
/// or dropped. sd-varlink allows 64 levels too, but only inline types are levels there.
const MAX_DEPTH: usize = 64;

/// Parse a method definition: method Name(inputs) -> (outputs).
fn method_def<'a>(input: &mut &'a [u8]) -> ModalResult<Method<'a>, InputError<&'a [u8]>> {
    (
        definition("method", type_name),
        preceded(ws, list(field(0))),
        preceded((ws, literal("->"), ws), list(field(0))),
    )
        .map(|((comments, name), input_params, output_params)| {
            // The name is a `TypeName` already, so there is no conversion that can fail.
            let Ok(method) = Method::new_owned(name, input_params, output_params, comments);

            method
        })
        .parse_next(input)
}

/// Parse an error definition: error Name (fields).
fn error_def<'a>(input: &mut &'a [u8]) -> ModalResult<super::Error<'a>, InputError<&'a [u8]>> {
    (definition("error", type_name), preceded(ws, list(field(0))))
        .map(|((comments, name), params)| {
            let Ok(error) = super::Error::new_owned(name, params, comments);

            error
        })
        .parse_next(input)
}

/// Parse a type definition: type Name <definition>.
fn type_def<'a>(input: &mut &'a [u8]) -> ModalResult<CustomType<'a>, InputError<&'a [u8]>> {
    (definition("type", type_name), preceded(ws, members(0)))
        .map(|((comments, name), members)| match members {
            Members::Fields(fields) => {
                let Ok(custom_object) = CustomObject::new_owned(name, fields, comments);

                CustomType::from(custom_object)
            }
            Members::Variants(variants) => {
                let Ok(custom_enum) = CustomEnum::new_owned(name, variants, comments);

                CustomType::from(custom_enum)
            }
        })
        .parse_next(input)
}

/// Parse zero or more comments that precede a definition. Whitespace before,
/// between, and after the comments is consumed; if no comment is found, the
/// input is left untouched.
fn parse_preceding_comments<'a>(
    input: &mut &'a [u8],
) -> ModalResult<Vec<Comment<'a>>, InputError<&'a [u8]>> {
    repeat(
        0..,
        delimited(whitespace_only, comment_def, whitespace_only),
    )
    .parse_next(input)
}

/// Parse a single `# ...` comment up to (but not including) the end of line.
/// Leading spaces and tabs after `#` are stripped from the captured content.
fn comment_def<'a>(input: &mut &'a [u8]) -> ModalResult<Comment<'a>, InputError<&'a [u8]>> {
    preceded(
        (
            literal("#"),
            take_while(0.., |c: u8| c == b' ' || c == b'\t'),
        ),
        take_while(0.., |c: u8| c != b'\n'),
    )
    .map(|content| {
        // The input is that of a string, and only cut at ASCII characters.
        Comment::new(core::str::from_utf8(content).unwrap())
    })
    .parse_next(input)
}

/// One member of an interface body, used inside `interface_def` to collect
/// the three member kinds via a single `repeat`.
enum InterfaceMember<'a> {
    Custom(CustomType<'a>),
    Method(Method<'a>),
    Error(super::Error<'a>),
}

/// Parse an interface definition.
fn interface_def<'a>(input: &mut &'a [u8]) -> ModalResult<Interface<'a>, InputError<&'a [u8]>> {
    let member = alt((
        type_def.map(InterfaceMember::Custom),
        method_def.map(InterfaceMember::Method),
        error_def.map(InterfaceMember::Error),
    ));

    (
        definition("interface", interface_name),
        repeat(0.., preceded(whitespace_only, member)),
    )
        .map(|((comments, name), members): (_, Vec<_>)| {
            let mut methods = Vec::new();
            let mut custom_types = Vec::new();
            let mut errors = Vec::new();
            for m in members {
                match m {
                    InterfaceMember::Custom(c) => custom_types.push(c),
                    InterfaceMember::Method(m) => methods.push(m),
                    InterfaceMember::Error(e) => errors.push(e),
                }
            }

            // The name is an `InterfaceName` already, so there is no conversion that can fail.
            let Ok(interface) = Interface::new_owned(name, methods, custom_types, errors, comments);

            interface
        })
        .parse_next(input)
}

/// Parse the start of a definition: any preceding comments, its keyword and its name.
fn definition<'a, P, N>(
    keyword: &'static str,
    name: P,
) -> impl Parser<&'a [u8], (Vec<Comment<'a>>, N), ErrMode<InputError<&'a [u8]>>>
where
    P: Parser<&'a [u8], N, ErrMode<InputError<&'a [u8]>>>,
{
    let keyword = (
        literal(keyword),
        take_while(1.., |c: u8| c.is_ascii_whitespace()),
    );

    (parse_preceding_comments, preceded(keyword, name))
}

/// What a struct or an enum consists of.
enum Members<'a> {
    Fields(Vec<Field<'a>>),
    Variants(Vec<EnumVariant<'a>>),
}

/// Parse the members of a struct, `(field1: type1, field2: type2)`, or those of an enum,
/// `(variant1, variant2, variant3)`. The types of the fields are `depth` levels deep.
///
/// The ones of a struct are tried first: `()` (and any whitespace- or comment-only body) is an
/// empty struct, per the Varlink grammar (`struct = "(" struct_fields ")" | "(" ")"` — an empty
/// enum cannot be instantiated). Bare names fall through to an enum via `alt`'s backtracking.
fn members<'a>(depth: usize) -> impl Parser<&'a [u8], Members<'a>, ErrMode<InputError<&'a [u8]>>> {
    alt((
        list(field(depth)).map(Members::Fields),
        list(enum_variant).map(Members::Variants),
    ))
}

/// Parse a list in parentheses, whose items are separated by commas.
fn list<'a, P, T>(item: P) -> impl Parser<&'a [u8], Vec<T>, ErrMode<InputError<&'a [u8]>>>
where
    P: Parser<&'a [u8], T, ErrMode<InputError<&'a [u8]>>>,
{
    delimited(
        // Leading whitespace is consumed here so that a list with nothing else in it isn't
        // mistaken for one with an item.
        (literal("("), whitespace_only),
        // `ws` before the comma consumes any whitespace and trailing comments that follow the
        // previous item (e.g. `x: bool # trailing`). After the comma, `whitespace_only` leaves any
        // comments in the input for the next item's `parse_preceding_comments` to attach.
        separated(0.., item, (ws, literal(","), whitespace_only)),
        // `ws` (not `whitespace_only`) so a final comment before `)` (e.g. `(# comment\n)`) is
        // consumed.
        (ws, literal(")")),
    )
}

/// Parse an interface from a string.
pub(super) fn parse_interface(input: &str) -> Result<Interface<'_>, Error> {
    parse_from_str(input, interface_def)
}

/// Helper function to parse from string using byte-based parsers.
fn parse_from_str<'a, T>(
    input: &'a str,
    mut parser: impl Parser<&'a [u8], T, ErrMode<InputError<&'a [u8]>>>,
) -> Result<T, Error> {
    let input_bytes = input.trim().as_bytes();
    if input_bytes.is_empty() {
        return Err(Error::Empty);
    }

    let mut input_mut = input_bytes;
    match parser.parse_next(&mut input_mut) {
        Ok(result) => {
            let _ = ws(&mut input_mut);
            if input_mut.is_empty() {
                Ok(result)
            } else {
                Err(Error::TrailingInput(
                    core::str::from_utf8(input_mut)
                        .unwrap_or("<invalid UTF-8>")
                        .to_string(),
                ))
            }
        }
        // The parsers only cut for a type that is nested too deep.
        Err(ErrMode::Cut(_)) => Err(Error::Parse(format!(
            "types are nested more than {MAX_DEPTH} levels deep"
        ))),
        Err(err) => Err(Error::Parse(err.to_string())),
    }
}

#[cfg(test)]
mod tests;
