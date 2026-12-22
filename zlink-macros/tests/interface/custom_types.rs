//! Tests for the custom types in the descriptions of interfaces: those that a description refers
//! to, which the macro finds by itself, and those that `types = [...]` adds.

use futures_util::{Stream, stream};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, marker::PhantomData};
use zlink::{
    Reply, idl,
    introspect::{self, CustomType, Type},
    names::{FieldName, TypeName},
    service::Interface,
    test_utils::mock_socket::MockSocket,
};

#[test]
fn types_are_found_wherever_methods_use_them() {
    assert_eq!(
        type_names::<Library>(),
        [
            // Those of the parameters and replies of the methods, in inline objects too.
            "Book", "Label", "Genre", "Year", "Shelf", "Catalog", "Loan",
            // Those that these types use.
            "Author", "Page",
        ]
    );
}

#[test]
fn types_that_use_themselves_are_found() {
    assert_eq!(type_names::<Files>(), ["Folder", "File"]);
}

#[test]
fn types_of_one_name_and_definition_are_one() {
    assert_eq!(type_names::<Notes>(), ["Note", "Tag"]);

    // The fields of a reply still come from its own type, along with their comments.
    let outputs = outputs::<Notes>("Correct");
    let comments = outputs[0].comments().map(|comment| comment.text().trim());
    assert_eq!(comments.collect::<Vec<_>>(), ["The corrected text."]);
}

#[test]
fn types_that_are_described_by_hand_are_found() {
    assert_eq!(
        type_names::<Clock>(),
        ["Timestamp", "Alarm", "Interval", "Zone"]
    );

    let outputs = outputs::<Clock>("Read");
    let names = outputs.iter().map(|output| output.name().as_str());
    assert_eq!(names.collect::<Vec<_>>(), ["zone"]);
}

#[test]
fn listed_types_come_first() {
    assert_eq!(
        type_names::<Radio>(),
        ["Station", "Band", "Song", "Program", "Host"]
    );
}

/// The names of the custom types in the description of `I`.
fn type_names<I>() -> Vec<&'static str>
where
    I: Interface<MockSocket>,
{
    let types = I::DESCRIPTION.custom_types();
    types.map(|ty| ty.name().as_str()).collect()
}

/// The output parameters of the given method in the description of `I`.
fn outputs<I>(name: &str) -> Vec<&'static idl::Parameter<'static>>
where
    I: Interface<MockSocket>,
{
    let mut methods = I::DESCRIPTION.methods();
    let method = methods.find(|method| method.name() == name).unwrap();
    method.outputs().collect()
}

/// An interface whose methods use custom types in all the places where they can.
struct Library;

#[zlink::interface("org.example.library")]
impl Library {
    async fn add(&self, books: Option<Vec<HashMap<String, Box<Book>>>>) {
        let _ = books;
    }

    async fn stick(&self, label: Label<'_>) {
        let _ = label;
    }

    async fn search(&self, filter: Filter) -> Found {
        let _ = filter;

        Found {
            shelves: Vec::new(),
        }
    }

    async fn browse(&self) -> Catalog {
        Catalog {
            page: Page {
                text: String::new(),
                language: PhantomData,
            },
        }
    }

    #[zlink(more)]
    async fn watch(&self, _more: bool) -> impl Stream<Item = Reply<Loan>> + Unpin {
        stream::empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
struct Book {
    author: Author,
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
struct Author {
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
struct Label<'a> {
    text: &'a str,
}

/// An inline object of the description, with the fields of another one in it.
#[derive(Debug, Clone, Serialize, Deserialize, introspect::Type)]
struct Filter {
    genre: Genre,
    #[serde(flatten)]
    #[zlink(flatten)]
    period: Period,
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
enum Genre {
    Fiction,
    Poetry,
}

#[derive(Debug, Clone, Serialize, Deserialize, introspect::Type)]
struct Period {
    since: Year,
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
struct Year {
    number: i64,
}

/// An inline object, whose fields are the parameters of a reply.
#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct Found {
    shelves: Vec<Shelf>,
}

#[derive(Debug, Serialize, Deserialize, CustomType)]
struct Shelf {
    number: u32,
}

/// A custom type whose fields are the parameters of a reply.
#[derive(Debug, Serialize, Deserialize, CustomType)]
struct Catalog {
    page: Page<English>,
}

#[derive(Debug, Serialize, Deserialize, CustomType)]
struct Page<Language> {
    text: String,
    // Not described, so its type doesn't have to be.
    #[serde(skip)]
    #[zlink(skip)]
    language: PhantomData<Language>,
}

#[derive(Debug)]
struct English;

/// The type of the items of a stream.
#[derive(Debug, Serialize, Deserialize, CustomType)]
struct Loan {
    days: u32,
}

/// An interface with custom types that use themselves.
struct Files;

#[zlink::interface("org.example.files")]
impl Files {
    async fn create(&self, folder: Folder) {
        let _ = folder;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
struct Folder {
    folders: Vec<Folder>,
    files: Vec<File>,
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
struct File {
    folder: Box<Folder>,
}

/// An interface that takes the borrowed version of a type, and replies with the owned one.
struct Notes;

#[zlink::interface("org.example.notes")]
impl Notes {
    async fn take(&self, note: Note<'_>) -> Notebook {
        let _ = note;

        Notebook { notes: Vec::new() }
    }

    async fn correct(&self, note: Note<'_>) -> OwnedNote {
        OwnedNote {
            text: note.text.to_owned(),
            tag: OwnedTag {
                name: note.tag.name.to_owned(),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
struct Note<'a> {
    /// The text as submitted.
    text: &'a str,
    #[serde(borrow)]
    tag: Tag<'a>,
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
struct Tag<'a> {
    name: &'a str,
}

#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct Notebook {
    notes: Vec<OwnedNote>,
}

#[derive(Debug, Serialize, Deserialize, CustomType)]
#[zlink(rename = "Note")]
struct OwnedNote {
    /// The corrected text.
    text: String,
    tag: OwnedTag,
}

#[derive(Debug, Serialize, Deserialize, CustomType)]
#[zlink(rename = "Tag")]
struct OwnedTag {
    name: String,
}

/// An interface with types that implement the `introspect` traits by hand.
struct Clock;

#[zlink::interface("org.example.clock")]
impl Clock {
    async fn set(&self, time: Timestamp) {
        let _ = time;
    }

    async fn read(&self) -> Timestamp {
        Timestamp {
            zone: Zone { offset: 1 },
        }
    }

    async fn ring(&self, alarm: Versioned<Alarm>, snooze: Interval<u32>) {
        let _ = (alarm, snooze);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Timestamp {
    zone: Zone,
}

impl CustomType for Timestamp {
    const CUSTOM_TYPE: &'static idl::CustomType<'static> = &TIMESTAMP;
}

impl Type for Timestamp {
    const TYPE: &'static idl::Type<'static> =
        &idl::Type::Custom(idl::CustomTypeRef::new(&TIMESTAMP));
}

static TIMESTAMP: idl::CustomType<'static> = {
    const ZONE: &idl::Field<'static> = &idl::Field::new(
        FieldName::from_static_str_unchecked("zone"),
        Zone::TYPE,
        &[],
    );

    let name = TypeName::from_static_str_unchecked("Timestamp");
    idl::CustomType::Object(idl::CustomObject::new(name, &[ZONE], &[]))
};

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
struct Zone {
    offset: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
struct Alarm {
    hour: u8,
}

/// A wrapper that isn't in the description.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
struct Versioned<T>(T);

impl<T> Type for Versioned<T>
where
    T: Type,
{
    const TYPE: &'static idl::Type<'static> = T::TYPE;
}

/// A custom type with fields of a generic type, which the derive macro doesn't support, and which a
/// `static` can't refer to.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Interval<T> {
    minutes: T,
}

impl<T> Interval<T>
where
    T: Type,
{
    const MINUTES: &'static idl::Field<'static> = &idl::Field::new(
        FieldName::from_static_str_unchecked("minutes"),
        T::TYPE,
        &[],
    );
}

impl<T> CustomType for Interval<T>
where
    T: Type,
{
    const CUSTOM_TYPE: &'static idl::CustomType<'static> = &{
        let name = TypeName::from_static_str_unchecked("Interval");
        idl::CustomType::Object(idl::CustomObject::new(name, &[Self::MINUTES], &[]))
    };
}

impl<T> Type for Interval<T>
where
    T: Type,
{
    const TYPE: &'static idl::Type<'static> =
        &idl::Type::Custom(idl::CustomTypeRef::new(Self::CUSTOM_TYPE));
}

/// An interface that lists custom types, some of which its methods use too.
struct Radio;

#[zlink::interface("org.example.radio", types = [Station, Band])]
impl Radio {
    #[zlink(types = [Song, Station])]
    async fn tune(&self, program: Program, band: Band) {
        let _ = (program, band);
    }
}

/// A type that nothing in the interface refers to.
#[derive(Debug, Serialize, Deserialize, CustomType)]
struct Station {
    host: Host,
}

#[derive(Debug, Serialize, Deserialize, CustomType)]
struct Host {
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
enum Band {
    Am,
    Fm,
}

#[derive(Debug, Serialize, Deserialize, CustomType)]
struct Song {
    title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
struct Program {
    name: String,
}
