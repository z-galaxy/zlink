use super::eq::{same_custom_type, str_eq};
use crate::{
    idl::{CustomEnum, CustomType, CustomTypeRef, Error, Field, Parameter, Type},
    names::TypeName,
};

/// The custom types in the description of an interface, each of them once.
///
/// This is used by generated code from the `#[interface]` macro, at compile time.
#[derive(Debug)]
pub struct InterfaceTypes {
    definitions: [&'static CustomType<'static>; MAX_TYPES],
    /// The hashes of the names of the types.
    hashes: [u64; MAX_TYPES],
    num_types: usize,
}

impl InterfaceTypes {
    /// The types in `listed`, those that `used` and the errors of all `error_types` refer to, and
    /// those that the fields of all of these refer to in turn.
    ///
    /// Rust types with the same name and definition count as one type. Only the fields of the first
    /// one are followed, along with those of the types in `used` themselves.
    ///
    /// # Panics
    ///
    /// Panics if types with the same name have different definitions, or if there are more than
    /// 1024 types.
    pub const fn new(
        listed: &[&'static CustomType<'static>],
        used: &[&'static Type<'static>],
        error_types: &[&'static [&'static Error<'static>]],
    ) -> Self {
        let mut types = Self {
            definitions: [PLACEHOLDER; MAX_TYPES],
            hashes: [0; MAX_TYPES],
            num_types: 0,
        };

        let mut i = 0;
        while i < listed.len() {
            types.add(listed[i]);
            i += 1;
        }

        let mut i = 0;
        while i < used.len() {
            types.add_from_type(used[i]);
            i += 1;
        }

        let mut i = 0;
        while i < error_types.len() {
            types.add_from_errors(error_types[i]);
            i += 1;
        }

        // The list grows by the types that each of them refers to.
        let mut i = 0;
        while i < types.num_types {
            types.add_from_custom_type(types.definitions[i]);
            i += 1;
        }

        // The type of a parameter or a reply can count as one with another type, whose fields led
        // to the types above. The types in its own fields have to match them too, above all for a
        // reply, whose fields are the outputs of its method.
        let mut i = 0;
        while i < used.len() {
            if let Type::Custom(custom) = used[i] {
                types.add_from_custom_type(definition(custom));
            }
            i += 1;
        }

        types
    }

    /// How many types there are.
    pub const fn num_types(&self) -> usize {
        self.num_types
    }

    /// The definitions of the types, of which there are `NUM`.
    pub const fn definitions<const NUM: usize>(&self) -> [&'static CustomType<'static>; NUM] {
        let mut definitions = [PLACEHOLDER; NUM];
        let mut i = 0;
        while i < NUM {
            definitions[i] = self.definitions[i];
            i += 1;
        }

        definitions
    }

    /// Whether one of the types has the given name.
    pub(super) const fn contains(&self, name: &TypeName<'_>) -> bool {
        self.position(name).is_some()
    }

    const fn add_from_errors(&mut self, errors: &'static [&'static Error<'static>]) {
        let mut i = 0;
        while i < errors.len() {
            self.add_from_fields(errors[i].fields_as_slice());
            i += 1;
        }
    }

    const fn add_from_custom_type(&mut self, ty: &'static CustomType<'static>) {
        if let Some(object) = ty.as_object() {
            self.add_from_fields(object.fields_as_slice());
        }
    }

    const fn add_from_fields(&mut self, fields: Option<&'static [&'static Field<'static>]>) {
        let fields = fields.expect(NOT_BORROWED);
        let mut i = 0;
        while i < fields.len() {
            self.add_from_type(fields[i].ty());
            i += 1;
        }
    }

    const fn add_from_type(&mut self, ty: &'static Type<'static>) {
        match ty {
            Type::Custom(custom) => self.add(definition(custom)),
            Type::Optional(inner) | Type::Array(inner) | Type::Map(inner) => {
                self.add_from_type(inner.inner())
            }
            Type::Object(fields) => self.add_from_fields(fields.as_borrowed()),
            _ => (),
        }
    }

    /// Add a type, unless it's there already.
    const fn add(&mut self, ty: &'static CustomType<'static>) {
        if let Some(index) = self.position(ty.name()) {
            assert!(
                same_custom_type(self.definitions[index], ty),
                "the interface uses different custom types of the same name; rename one of them \
                 with `#[zlink(rename = \"...\")]`"
            );
            // If `ty` is another Rust type than the first one, its fields can still refer to
            // different types of the same names. Constants can't compare addresses to tell that,
            // though, and following the fields of a type that uses itself each time that it turns
            // up would never end.
            return;
        }

        self.definitions[self.num_types] = ty;
        self.hashes[self.num_types] = hash(ty.name().as_str());
        self.num_types += 1;
    }

    const fn position(&self, name: &TypeName<'_>) -> Option<usize> {
        let name = name.as_str();
        let name_hash = hash(name);
        let mut i = 0;
        while i < self.num_types {
            // The compiler limits how much a constant can compute, and comparing the names of
            // hundreds of types for each use of one takes too much.
            if self.hashes[i] == name_hash && str_eq(self.definitions[i].name().as_str(), name) {
                return Some(i);
            }
            i += 1;
        }

        None
    }
}

/// The output parameters of a method that replies with the type `reply`, which are its fields.
///
/// This is called by generated code from the `#[interface]` macro, at compile time.
///
/// # Panics
///
/// Panics if `reply` isn't a struct.
pub const fn reply_params(reply: &'static Type<'static>) -> &'static [&'static Parameter<'static>] {
    let fields = match reply {
        Type::Object(fields) => fields.as_borrowed(),
        Type::Custom(custom) => {
            let object = definition(custom).as_object();
            object.expect(NOT_A_STRUCT).fields_as_slice()
        }
        _ => panic!("{}", NOT_A_STRUCT),
    };

    fields.expect(NOT_BORROWED)
}

const fn definition(custom: &CustomTypeRef<'static>) -> &'static CustomType<'static> {
    custom
        .definition()
        .expect("a reference to a custom type in a constant has the definition")
}

/// The FNV-1a hash of `s`.
const fn hash(s: &str) -> u64 {
    let bytes = s.as_bytes();
    let mut hash = 0xcbf29ce484222325;
    let mut i = 0;
    while i < bytes.len() {
        hash = (hash ^ bytes[i] as u64).wrapping_mul(0x100000001b3);
        i += 1;
    }

    hash
}

const NOT_A_STRUCT: &str = "Varlink method return type must be a struct (object); enums, arrays, \
     primitives and other types cannot be used as top-level return types — wrap them in a struct, \
     e.g. `struct Reply { items: Vec<T> }`";

const NOT_BORROWED: &str = "the fields of a type in a constant are borrowed";

/// What the unused part of a list of types holds.
const PLACEHOLDER: &CustomType<'static> = &CustomType::Enum(CustomEnum::new(
    TypeName::from_static_str_unchecked("Placeholder"),
    &[],
    &[],
));

/// More than any interface needs. Only the compiler uses the lists of this size.
const MAX_TYPES: usize = 1024;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        introspect::{self, CustomType, Type},
        names::FieldName,
    };
    use alloc::{collections::BTreeMap, string::String, vec::Vec};
    use serde::{Deserialize, Serialize};

    #[test]
    fn types_are_found_wherever_they_are_used() {
        const TYPES: InterfaceTypes = InterfaceTypes::new(
            &[],
            &[
                <BTreeMap<String, Vec<Option<Book>>>>::TYPE,
                Desk::TYPE,
                Book::TYPE,
            ],
            &[&[ALREADY_LENT]],
        );

        assert_eq!(names(&TYPES), ["Book", "Loan", "Reader", "Author"]);
    }

    #[test]
    fn listed_types_come_first() {
        const TYPES: InterfaceTypes = InterfaceTypes::new(
            &[Genre::CUSTOM_TYPE, Book::CUSTOM_TYPE],
            &[Reader::TYPE, Book::TYPE],
            &[],
        );

        assert_eq!(names(&TYPES), ["Genre", "Book", "Reader", "Author"]);
    }

    #[test]
    #[should_panic(expected = "different custom types of the same name")]
    fn different_types_of_one_name_panic() {
        InterfaceTypes::new(&[], &[Book::TYPE, OtherAuthor::TYPE], &[]);
    }

    #[test]
    #[should_panic(expected = "different custom types of the same name")]
    fn different_types_of_one_name_in_replies_panic() {
        /// Counts as one with [`Book`], unlike the types in their fields.
        #[derive(Serialize, Deserialize, CustomType)]
        #[zlink(crate = "crate", rename = "Book")]
        struct OtherBook {
            authors: Vec<OtherAuthor>,
        }

        InterfaceTypes::new(&[], &[Book::TYPE, OtherBook::TYPE], &[]);
    }

    #[test]
    #[should_panic(expected = "different custom types of the same name")]
    fn different_types_of_one_name_in_errors_panic() {
        #[derive(Serialize, Deserialize, CustomType)]
        #[zlink(crate = "crate", rename = "Reader")]
        struct OtherReader {
            id: u32,
        }

        /// Counts as the same error as [`ALREADY_LENT`], as the types of the fields have one name.
        const OTHER_ALREADY_LENT: &Error<'static> = &{
            const READER: &Field<'static> = &Field::new(
                FieldName::from_static_str_unchecked("reader"),
                OtherReader::TYPE,
                &[],
            );

            let name = TypeName::from_static_str_unchecked("AlreadyLent");
            Error::new(name, &[READER], &[])
        };

        InterfaceTypes::new(&[], &[], &[&[ALREADY_LENT], &[OTHER_ALREADY_LENT]]);
    }

    #[test]
    fn reply_params_are_the_fields_of_the_reply() {
        assert_eq!(reply_params(Desk::TYPE)[0].name(), "loans");
        assert_eq!(reply_params(Author::TYPE)[0].name(), "name");
    }

    #[test]
    #[should_panic(expected = "must be a struct")]
    fn reply_params_of_an_enum_panic() {
        reply_params(Genre::TYPE);
    }

    #[test]
    #[should_panic(expected = "must be a struct")]
    fn reply_params_of_an_array_panic() {
        reply_params(<Vec<Author>>::TYPE);
    }

    fn names(types: &InterfaceTypes) -> Vec<&'static str> {
        let types = types.definitions[..types.num_types].iter();
        types.map(|ty| ty.name().as_str()).collect()
    }

    /// An error with a [`Reader`].
    const ALREADY_LENT: &Error<'static> = &{
        const READER: &Field<'static> = &Field::new(
            FieldName::from_static_str_unchecked("reader"),
            Reader::TYPE,
            &[],
        );

        let name = TypeName::from_static_str_unchecked("AlreadyLent");
        Error::new(name, &[READER], &[])
    };

    /// An inline object.
    #[derive(Serialize, Deserialize, introspect::Type)]
    #[zlink(crate = "crate")]
    struct Desk {
        loans: Vec<Loan>,
    }

    #[derive(Serialize, Deserialize, CustomType)]
    #[zlink(crate = "crate")]
    struct Loan {
        reader: Reader,
        book: Book,
    }

    #[derive(Serialize, Deserialize, CustomType)]
    #[zlink(crate = "crate")]
    struct Reader {
        name: String,
    }

    #[derive(Serialize, Deserialize, CustomType)]
    #[zlink(crate = "crate")]
    struct Book {
        authors: Vec<Author>,
    }

    #[derive(Serialize, Deserialize, CustomType)]
    #[zlink(crate = "crate")]
    struct Author {
        name: String,
    }

    /// A type that has the name of [`Author`], but another definition.
    #[derive(Serialize, Deserialize, CustomType)]
    #[zlink(crate = "crate", rename = "Author")]
    struct OtherAuthor {
        pseudonym: String,
    }

    #[derive(Serialize, Deserialize, CustomType)]
    #[zlink(crate = "crate")]
    enum Genre {
        Fiction,
        Poetry,
    }
}
