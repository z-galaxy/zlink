use zlink::idl::Interface;
use zlink_codegen::{
    CodeGenerator, CodegenOptions, IntType, generate_files, generate_interface, generate_interfaces,
};

#[test]
fn test_simple_interface() {
    let idl = r#"
# Simple Ping interface
interface org.example.ping

method Ping(message: string) -> (reply: string)
"#;

    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // Check that the generated code contains expected elements.
    assert!(code.contains("#[proxy(\"org.example.ping\")]"));
    assert!(code.contains("pub trait Ping"));
    assert!(code.contains("async fn ping"));
    // Check that string parameters use references
    assert!(code.contains("message: &str"));
}

#[test]
fn test_interface_with_types() {
    let idl = r#"
interface org.example.types

type Person (
    name: string,
    age: int,
    email: ?string
)

type Status (idle, busy, away)

method GetPerson(id: int) -> (person: Person)
method SetStatus(status: Status) -> ()
"#;

    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // Check that custom types are generated.
    assert!(code.contains("pub struct Person"));
    assert!(code.contains("pub name: String"));
    assert!(code.contains("pub age: i64"));
    assert!(code.contains("pub email: Option<String>"));

    assert!(code.contains("pub enum Status"));
    assert!(code.contains("Idle,"));
    assert!(code.contains("Busy,"));
    assert!(code.contains("Away,"));
}

#[test]
fn test_interface_with_errors() {
    let idl = r#"
interface org.example.errors

error NotFound(id: int)
error InvalidInput(message: string)

method Get(id: int) -> (value: string)
"#;

    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // Check that errors are generated.
    assert!(code.contains("#[derive(Debug, Clone, PartialEq, zlink::ReplyError)]"));
    assert!(code.contains("#[zlink(interface = \"org.example.errors\")]"));
    assert!(code.contains("pub enum ErrorsError"));
    assert!(code.contains("NotFound"));
    assert!(code.contains("InvalidInput"));
}

#[test]
fn test_interface_with_arrays_and_dicts() {
    let idl = r#"
interface org.example.collections

method ListItems() -> (items: []string)
method GetConfig() -> (config: [string]string)
method ProcessData(numbers: []int) -> (results: [string]int)
"#;

    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // Check that arrays and dicts are handled in output structs.
    // Output structs use references for strings for efficiency.
    assert!(code.contains("Vec<&'a str>"));
    assert!(code.contains("std::collections::HashMap<&'a str, &'a str>"));
    assert!(code.contains("std::collections::HashMap<&'a str, i64>"));

    // Check that parameters use references
    assert!(code.contains("numbers: &[i64]"));
}

#[test]
fn outputs_of_nested_strings() {
    let idl = r#"
interface org.example.nested

method GetGroups() -> (groups: [][]string)
method GetNamed() -> (name: string, options: []?string, maps: [string][]string)
"#;

    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // Output structs only borrow the strings that aren't nested any deeper than in a list or a map,
    // and only what borrows has a lifetime.
    assert_contains(
        &code,
        "pub struct GetGroupsOutput {\n    pub groups: Vec<Vec<String>>,\n}",
    );
    assert_contains(
        &code,
        "async fn get_groups(&mut self) -> zlink::Result<GetGroupsOutput>;",
    );
    assert_contains(
        &code,
        concat!(
            "pub struct GetNamedOutput<'a> {\n",
            "    #[serde(borrow)]\n",
            "    pub name: &'a str,\n",
            "    pub options: Vec<Option<String>>,\n",
            "    #[serde(borrow)]\n",
            "    pub maps: std::collections::HashMap<&'a str, Vec<String>>,\n",
            "}",
        ),
    );
}

#[test]
fn test_interface_with_optional_fields() {
    let idl = r#"
interface org.example.optional

type Config (
    name: string,
    value: ?string,
    enabled: ?bool
)

method GetConfig() -> (config: ?Config)
method SetConfig(config: ?Config) -> ()
"#;

    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // Check that optional fields are handled, and left out of what's sent when they're `None`.
    for field in ["pub value: Option<String>,", "pub enabled: Option<bool>,"] {
        let skipped = format!("#[serde(skip_serializing_if = \"Option::is_none\")]\n    {field}");
        assert!(code.contains(&skipped), "{code}");
    }
    assert_eq!(code.matches("skip_serializing_if").count(), 2, "{code}");
    assert!(code.contains("Option<Config>"));

    // Check that optional parameters are handled with references
    assert!(code.contains("config: Option<&Config>"));
}

#[test]
fn test_interface_with_multiple_outputs() {
    let idl = r#"
interface org.example.multi

method GetStats() -> (
    total: int,
    average: float,
    min: int,
    max: int
)
"#;

    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // Check that multiple outputs create a struct (no lifetime needed for primitives)
    assert!(code.contains("pub struct GetStatsOutput"));
    assert!(code.contains("pub total: i64"));
    assert!(code.contains("pub average: f64"));
    assert!(code.contains("pub min: i64"));
    assert!(code.contains("pub max: i64"));
}

#[test]
fn test_org_varlink_service() {
    let idl = r#"
# The Varlink Service Interface is provided by every varlink service. It
# describes the service and the interfaces it implements.
interface org.varlink.service

# Get a list of all the interfaces a service provides and information
# about the service implementation.
method GetInfo() -> (
    vendor: string,
    product: string,
    version: string,
    url: string,
    interfaces: []string
)

# Get the description of an interface that is implemented by this service.
method GetInterfaceDescription(interface: string) -> (description: string)

# The requested interface was not found.
error InterfaceNotFound (interface: string)

# The requested method was not found
error MethodNotFound (method: string)

# The interface defines the requested method, but the service does not
# implement it.
error MethodNotImplemented (method: string)

# One of the passed parameters is invalid.
error InvalidParameter (parameter: string)
"#;

    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // Check the generated code contains the expected elements.
    assert!(code.contains("#[proxy(\"org.varlink.service\")]"));
    assert!(code.contains("pub trait Service"));
    assert!(code.contains("async fn get_info"));
    assert!(code.contains("async fn get_interface_description"));
    assert!(code.contains("#[derive(Debug, Clone, PartialEq, zlink::ReplyError)]"));
    assert!(code.contains("#[zlink(interface = \"org.varlink.service\")]"));
    assert!(code.contains("pub enum ServiceError"));
    assert!(code.contains("InterfaceNotFound"));
    assert!(code.contains("MethodNotFound"));
    assert!(code.contains("MethodNotImplemented"));
    assert!(code.contains("InvalidParameter"));

    // Check that string parameters use references
    assert!(code.contains("interface: &str"));

    // Check that GetInfo creates an output struct for multiple outputs with lifetime
    assert!(code.contains("pub struct GetInfoOutput<'a>"));
    assert!(code.contains("pub vendor: &'a str"));
    assert!(code.contains("pub product: &'a str"));
    assert!(code.contains("pub version: &'a str"));
    assert!(code.contains("pub url: &'a str"));
    assert!(code.contains("pub interfaces: Vec<&'a str>"));
}

#[test]
fn test_reference_types_in_proxy() {
    let idl = r#"
interface org.example.refs

type CustomData (
    field1: string,
    field2: int
)

method SendString(text: string) -> ()
method SendArray(items: []string) -> ()
method SendMap(data: [string]int) -> ()
method SendCustom(data: CustomData) -> ()
method SendOptional(text: ?string, data: ?CustomData) -> ()
"#;

    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // Check that all parameters use appropriate reference types
    assert!(code.contains("text: &str"));
    assert!(code.contains("items: &[&str]"));
    assert!(code.contains("data: &std::collections::HashMap<&str, i64>"));
    assert!(code.contains("data: &CustomData"));
    assert!(code.contains("text: Option<&str>"));
    assert!(code.contains("data: Option<&CustomData>"));
}

#[test]
fn test_camelcase_rename_attributes() {
    let code = fixture_code("camelcase.idl");

    // Verify method parameters have #[zlink(rename)] attributes.
    assert!(code.contains(r#"#[zlink(rename = "userId")] user_id: i64"#));
    assert!(code.contains(r#"#[zlink(rename = "includeEmail")] include_email: Option<bool>"#));

    // Verify struct fields have #[serde(rename)] attributes.
    assert!(code.contains(r#"#[serde(rename = "userName")]"#));
    assert!(code.contains("pub user_name: String"));
    assert!(code.contains(r#"#[serde(rename = "emailAddress")]"#));
    assert!(code.contains("pub email_address: Option<String>"));

    // Verify output struct fields have #[serde(rename)] attributes.
    assert!(code.contains(r#"#[serde(rename = "userData")]"#));
    assert!(code.contains("pub user_data: UserData"));
    assert!(code.contains(r#"#[serde(rename = "lastLogin")]"#));
    assert!(code.contains("pub last_login: &'a str"));

    // Verify error fields have #[zlink(rename)] attributes (not #[serde(rename)]).
    assert!(code.contains("UserNotFound {"));
    assert!(code.contains(r#"#[zlink(rename = "userId")]"#));
    assert!(code.contains("user_id: i64"));
}

#[test]
fn test_interface_with_any_type() {
    let idl = r#"
interface org.example.anytype

type Config (
    name: string,
    metadata: any,
    extra: ?any,
    items: []any,
    tags: [string]any
)

method SetConfig(data: any) -> (result: any)
method GetData() -> (items: []any, map: [string]any)
"#;

    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // Check struct fields use serde_json::Value for any type.
    assert!(code.contains("pub metadata: serde_json::Value"));
    assert!(code.contains("pub extra: Option<serde_json::Value>"));
    assert!(code.contains("pub items: Vec<serde_json::Value>"));
    assert!(code.contains("pub tags: std::collections::HashMap<String, serde_json::Value>"));

    // Check method input parameters use references.
    assert!(code.contains("data: &serde_json::Value"));

    // Check single output returns serde_json::Value.
    assert!(code.contains("serde_json::Value"));

    // Check GetData output struct contains array and map of any.
    assert!(code.contains("Vec<serde_json::Value>"));
    assert!(code.contains("std::collections::HashMap<"));
}

#[test]
fn flags_proxy_methods() {
    let code = fixture_code("flags.idl");

    // The method supports the `more` flag: besides the regular method, there's a streaming one.
    assert_contains(
        &code,
        concat!(
            "    /// Lists the items.\n",
            "    async fn list(&mut self) -> zlink::Result<Result<ListOutput, FlagsError>>;\n",
            "    /// Lists the items.\n",
            "    ///\n",
            "    /// Calls the method with the `more` flag, streaming its replies.\n",
            "    #[zlink(more, rename = \"List\")]\n",
            "    async fn list_more(&mut self) -> zlink::Result<impl zlink::futures_util::Stream<",
            "Item = zlink::Result<Result<ListOutput, FlagsError>>>>;\n",
        ),
    );

    // The method requires the `more` flag: there's only a streaming method, with the plain name.
    assert_contains(
        &code,
        concat!(
            "    /// Watches the items for changes.\n",
            "    #[zlink(more)]\n",
            "    async fn watch(&mut self) -> zlink::Result<impl zlink::futures_util::Stream<",
            "Item = zlink::Result<Result<WatchOutput, FlagsError>>>>;\n",
        ),
    );

    // The method requires the `upgrade` flag: there's only a method for that, with the plain name.
    assert_contains(
        &code,
        concat!(
            "    /// Downloads an item over the upgraded connection.\n",
            "    #[zlink(upgrade)]\n",
            "    async fn download(&mut self, name: &str) -> ",
            "zlink::Result<Result<DownloadOutput, FlagsError>>;\n",
        ),
    );

    // The method supports the `upgrade` flag: besides the regular method, there's one for that.
    assert_contains(
        &code,
        concat!(
            "    /// Gets an item, or downloads it over the upgraded connection.\n",
            "    async fn fetch(&mut self, name: &str) -> ",
            "zlink::Result<Result<FetchOutput, FlagsError>>;\n",
            "    /// Gets an item, or downloads it over the upgraded connection.\n",
            "    ///\n",
            "    /// Calls the method with the `upgrade` flag, so a successful reply upgrades the ",
            "connection.\n",
            "    #[zlink(upgrade, rename = \"Fetch\")]\n",
            "    async fn fetch_upgrade(&mut self, name: &str) -> ",
            "zlink::Result<Result<FetchOutput, FlagsError>>;\n",
        ),
    );

    // The method without flags is as it always was.
    assert_contains(
        &code,
        concat!(
            "    /// Pings the service.\n",
            "    async fn ping(&mut self) -> zlink::Result<Result<(), FlagsError>>;\n",
        ),
    );

    // There are no other methods.
    assert_eq!(code.matches("async fn ").count(), 7);
}

#[test]
fn flags_owned_outputs() {
    // The replies to the calls with flags can't borrow from the connection.
    let code = fixture_code("flags.idl");
    assert_contains(&code, "pub struct ListOutput {\n    pub item: Item,\n}");
    assert_contains(
        &code,
        "pub struct WatchOutput {\n    pub name: String,\n    pub removed: bool,\n}",
    );
    assert_contains(
        &code,
        "pub struct DownloadOutput {\n    pub size: i64,\n    pub checksum: String,\n}",
    );
    assert!(!code.contains("'a"));
    assert!(!code.contains("'_"));
    assert!(!code.contains("serde(borrow)"));

    // The replies to the calls without flags still borrow, in the same interface.
    let idl = r#"
interface org.example.mixed

# [Requires 'more' flag]
method Watch() -> (name: string)

# [Supports 'upgrade' flag]
method Fetch() -> (names: []string, kinds: [string]string)

method Name() -> (name: string)
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    assert_contains(&code, "pub struct WatchOutput {\n    pub name: String,\n}");
    assert_contains(
        &code,
        concat!(
            "pub struct FetchOutput {\n",
            "    pub names: Vec<String>,\n",
            "    pub kinds: std::collections::HashMap<String, String>,\n",
            "}",
        ),
    );
    assert_contains(
        &code,
        "pub struct NameOutput<'a> {\n    #[serde(borrow)]\n    pub name: &'a str,\n}",
    );
    // The signatures agree with the structs.
    assert_contains(&code, "Item = zlink::Result<WatchOutput>>>;");
    assert_contains(
        &code,
        "async fn fetch(&mut self) -> zlink::Result<FetchOutput>;",
    );
    assert_contains(
        &code,
        "async fn fetch_upgrade(&mut self) -> zlink::Result<FetchOutput>;",
    );
    assert_contains(
        &code,
        "async fn name(&mut self) -> zlink::Result<NameOutput<'_>>;",
    );
}

#[test]
fn flags_comments_are_not_docs() {
    // None of the comments that mark the flags is left in the generated code.
    let code = fixture_code("flags.idl");
    for comment in [
        "[Supports 'more' flag]",
        "[Requires 'more' flag]",
        "[Supports 'upgrade' flag]",
        "[Requires 'upgrade' flag]",
    ] {
        assert!(!code.contains(comment), "`{comment}` found in:\n{code}");
    }

    // The other comments stay, in order, including the ones that merely look like the marking
    // ones. The marking ones are matched trimmed, so the trailing tab doesn't matter.
    let idl = concat!(
        "interface org.example.docs\n",
        "\n",
        "# Opens the file.\n",
        "# [Supports 'more' flag]\t\n",
        "# It stays open until it's closed.\n",
        "method Open() -> ()\n",
        "\n",
        "# [supports 'more' flag]\n",
        "# [Supports 'more' flags]\n",
        "# Supports 'more' flag\n",
        "method Close() -> ()\n",
    );
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    assert_contains(
        &code,
        concat!(
            "    /// Opens the file.\n",
            "    /// It stays open until it's closed.\n",
            "    async fn open(&mut self) -> zlink::Result<()>;\n",
            "    /// Opens the file.\n",
            "    /// It stays open until it's closed.\n",
            "    ///\n",
            "    /// Calls the method with the `more` flag, streaming its replies.\n",
            "    #[zlink(more, rename = \"Open\")]\n",
            "    async fn open_more(&mut self) -> zlink::Result<impl zlink::futures_util::Stream<",
            "Item = zlink::Result<()>>>;\n",
        ),
    );
    assert_contains(
        &code,
        concat!(
            "    /// [supports 'more' flag]\n",
            "    /// [Supports 'more' flags]\n",
            "    /// Supports 'more' flag\n",
            "    async fn close(&mut self) -> zlink::Result<()>;\n",
        ),
    );
    assert_eq!(code.matches("async fn ").count(), 3);
}

#[test]
fn flags_proxy_method_names() {
    let idl = r#"
interface org.example.names

# [Supports 'more' flag]
# [Supports 'upgrade' flag]
method Open(path: string) -> (fd: int)

# [Requires 'more' flag]
# [Requires 'upgrade' flag]
method Tunnel() -> ()

# [Supports 'more' flag]
method Type() -> ()
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // Both flags are supported: the regular method is followed by the one for each flag.
    assert_contains(
        &code,
        concat!(
            "    async fn open(&mut self, path: &str) -> zlink::Result<OpenOutput>;\n",
            "    /// Calls the method with the `more` flag, streaming its replies.\n",
            "    #[zlink(more, rename = \"Open\")]\n",
            "    async fn open_more(&mut self, path: &str) -> ",
            "zlink::Result<impl zlink::futures_util::Stream<",
            "Item = zlink::Result<OpenOutput>>>;\n",
            "    /// Calls the method with the `upgrade` flag, so a successful reply upgrades the ",
            "connection.\n",
            "    #[zlink(upgrade, rename = \"Open\")]\n",
            "    async fn open_upgrade(&mut self, path: &str) -> zlink::Result<OpenOutput>;\n",
        ),
    );

    // Both flags are required: there's no regular method, and none has the plain name.
    assert_contains(
        &code,
        concat!(
            "    /// Calls the method with the `more` flag, streaming its replies.\n",
            "    #[zlink(more, rename = \"Tunnel\")]\n",
            "    async fn tunnel_more(&mut self) -> ",
            "zlink::Result<impl zlink::futures_util::Stream<",
            "Item = zlink::Result<()>>>;\n",
            "    /// Calls the method with the `upgrade` flag, so a successful reply upgrades the ",
            "connection.\n",
            "    #[zlink(upgrade, rename = \"Tunnel\")]\n",
            "    async fn tunnel_upgrade(&mut self) -> zlink::Result<()>;\n",
        ),
    );
    assert!(!code.contains("fn tunnel("));

    // The names that are Rust keywords are only escaped if they're not suffixed.
    assert_contains(
        &code,
        "    async fn r#type(&mut self) -> zlink::Result<()>;\n",
    );
    assert_contains(
        &code,
        "    #[zlink(more, rename = \"Type\")]\n    async fn type_more(&mut self)",
    );
}

#[test]
fn keyword_struct_fields() {
    let code = fixture_code("names.idl");

    // The keywords that can be raw identifiers are, and the ones that can't be get an underscore.
    // The fields keep their names on the wire either way.
    assert_contains(
        &code,
        concat!(
            "pub struct Node {\n",
            "    #[serde(rename = \"self\")]\n",
            "    pub self_: String,\n",
            "    #[serde(rename = \"crate\")]\n",
            "    pub crate_: i64,\n",
            "    #[serde(rename = \"super\")]\n",
            "    #[serde(skip_serializing_if = \"Option::is_none\")]\n",
            "    pub super_: Option<String>,\n",
            "    #[serde(rename = \"type\")]\n",
            "    pub r#type: String,\n",
            "    #[serde(rename = \"try\")]\n",
            "    pub r#try: bool,\n",
            "    #[serde(rename = \"gen\")]\n",
            "    #[serde(skip_serializing_if = \"Option::is_none\")]\n",
            "    pub r#gen: Option<String>,\n",
            "}\n",
        ),
    );
}

#[test]
fn keyword_params_and_outputs() {
    let code = fixture_code("names.idl");

    // The parameters are renamed back, the raw identifiers as well as the ones with an underscore.
    assert_contains(
        &code,
        concat!(
            "async fn get_uuid(&mut self, #[zlink(rename = \"self\")] self_: &str, ",
            "#[zlink(rename = \"crate\")] crate_: i64) -> ",
            "zlink::Result<Result<GetUuidOutput<'_>, NamesError>>;\n",
        ),
    );

    // The same goes for the outputs, except for the raw identifiers: serde strips their `r#`, so
    // they need no rename.
    assert_contains(
        &code,
        concat!(
            "pub struct GetUuidOutput<'a> {\n",
            "    #[serde(borrow)]\n",
            "    #[serde(rename = \"super\")]\n",
            "    pub super_: &'a str,\n",
            "}\n",
        ),
    );
    let idl = r#"
interface org.example.outputs

method Get() -> (type: string, super: int, try: bool)
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();
    assert_contains(
        &code,
        concat!(
            "pub struct GetOutput<'a> {\n",
            "    #[serde(borrow)]\n",
            "    pub r#type: &'a str,\n",
            "    #[serde(rename = \"super\")]\n",
            "    pub super_: i64,\n",
            "    pub r#try: bool,\n",
            "}\n",
        ),
    );
}

#[test]
fn keyword_error_fields() {
    let code = fixture_code("names.idl");

    assert_contains(
        &code,
        concat!(
            "    HttpError {\n",
            "        #[zlink(rename = \"self\")]\n",
            "        self_: String,\n",
            "    },\n",
        ),
    );

    let idl = r#"
interface org.example.errors

error Failed(type: string, crate: int)
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();
    assert_contains(
        &code,
        concat!(
            "    Failed {\n",
            "        #[zlink(rename = \"type\")]\n",
            "        r#type: String,\n",
            "        #[zlink(rename = \"crate\")]\n",
            "        crate_: i64,\n",
            "    },\n",
        ),
    );
}

#[test]
fn keyword_method_names() {
    let code = fixture_code("names.idl");
    assert_contains(
        &code,
        "    async fn self_(&mut self) -> zlink::Result<Result<(), NamesError>>;\n",
    );

    let idl = r#"
interface org.example.keywords

method Super() -> ()
method Crate() -> ()
method Type() -> ()
method Try() -> ()

# [Supports 'more' flag]
method Self() -> ()
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // The names are only made identifiers after the suffix of a flag is added to them.
    assert_contains(
        &code,
        concat!(
            "    async fn super_(&mut self) -> zlink::Result<()>;\n",
            "    async fn crate_(&mut self) -> zlink::Result<()>;\n",
            "    async fn r#type(&mut self) -> zlink::Result<()>;\n",
            "    async fn r#try(&mut self) -> zlink::Result<()>;\n",
            "    async fn self_(&mut self) -> zlink::Result<()>;\n",
            "    /// Calls the method with the `more` flag, streaming its replies.\n",
            "    #[zlink(more, rename = \"Self\")]\n",
            "    async fn self_more(&mut self) -> ",
        ),
    );
}

#[test]
fn keyword_type_names() {
    let idl = r#"
interface org.example.keywords

type Self (value: int)

type Kind (Self, other)

error Self(self: string)

method Make(value: Self, values: []Self) -> (value: ?Self)
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // The definitions and the references to the type agree on its name.
    assert_contains(&code, "pub struct Self_ {\n    pub value: i64,\n}\n");
    assert_contains(
        &code,
        concat!(
            "async fn make(&mut self, value: &Self_, values: &[Self_]) -> ",
            "zlink::Result<Result<MakeOutput, KeywordsError>>;\n",
        ),
    );
    assert_contains(
        &code,
        "pub struct MakeOutput {\n    pub value: Option<Self_>,\n}\n",
    );

    // The variants are renamed back to the names that they have in the IDL.
    assert_contains(
        &code,
        concat!(
            "pub enum Kind {\n",
            "    #[serde(rename = \"Self\")]\n",
            "    Self_,\n",
            "    Other,\n",
            "}\n",
        ),
    );
    assert_contains(
        &code,
        concat!(
            "    #[zlink(rename = \"Self\")]\n",
            "    Self_ {\n",
            "        #[zlink(rename = \"self\")]\n",
            "        self_: String,\n",
            "    },\n",
        ),
    );
}

#[test]
fn keyword_trait_name() {
    let idl = r#"
interface org.example.Self

error Failed()

method Ping() -> ()
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    assert_contains(&code, "#[proxy(\"org.example.Self\")]\npub trait Self_ {\n");
    // The name of the error type is made of the name of the interface, not of the trait.
    assert_contains(&code, "pub enum SelfError {\n");
    assert_contains(&code, "zlink::Result<Result<(), SelfError>>;\n");
}

#[test]
fn reserved_keywords() {
    let reserved = [
        "abstract", "become", "box", "do", "final", "gen", "macro", "override", "priv", "try",
        "typeof", "unsized", "virtual", "yield",
    ];
    // The contextual keywords are valid identifiers as they are.
    let contextual = ["union", "macro_rules", "safe", "raw"];
    let fields: Vec<_> = reserved
        .iter()
        .chain(&contextual)
        .map(|name| format!("{name}: int"))
        .collect();
    let idl = format!(
        "interface org.example.reserved\n\ntype Names ({})\n",
        fields.join(", ")
    );
    let interface = Interface::try_from(idl.as_str()).unwrap();
    let code = generate_interface(&interface).unwrap();

    for name in reserved {
        assert_contains(
            &code,
            &format!("    #[serde(rename = \"{name}\")]\n    pub r#{name}: i64,\n"),
        );
    }
    for name in contextual {
        assert_contains(&code, &format!("    pub {name}: i64,\n"));
    }
}

#[test]
fn method_names_that_map_back() {
    let code = fixture_code("names.idl");

    // The proxy macro would make `GetUuid` of `get_uuid`, so it's told which method it is.
    assert_contains(
        &code,
        concat!(
            "    #[zlink(rename = \"GetUUID\")]\n",
            "    async fn get_uuid(&mut self, #[zlink(rename = \"self\")] self_: &str, ",
            "#[zlink(rename = \"crate\")] crate_: i64) -> ",
            "zlink::Result<Result<GetUuidOutput<'_>, NamesError>>;\n",
        ),
    );

    // It makes `Self` of `self_`, so there's nothing to tell.
    assert_contains(
        &code,
        concat!(
            "    /// A method that is named after a keyword.\n",
            "    async fn self_(&mut self) -> zlink::Result<Result<(), NamesError>>;\n",
        ),
    );

    // What matters is what the macro makes of the identifier, not what the name looks like.
    let idl = r#"
interface org.example.methods

method GetUuid() -> ()
method HTTPGet() -> ()
method IPv4Address() -> ()
method ListUUIDs() -> ()
method Get2Things() -> ()
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();
    assert_contains(
        &code,
        concat!(
            "    async fn get_uuid(&mut self) -> zlink::Result<()>;\n",
            "    #[zlink(rename = \"HTTPGet\")]\n",
            "    async fn http_get(&mut self) -> zlink::Result<()>;\n",
            "    async fn i_pv4_address(&mut self) -> zlink::Result<()>;\n",
            "    #[zlink(rename = \"ListUUIDs\")]\n",
            "    async fn list_uui_ds(&mut self) -> zlink::Result<()>;\n",
            "    async fn get2_things(&mut self) -> zlink::Result<()>;\n",
        ),
    );
}

#[test]
fn method_names_of_keywords_in_other_case() {
    let idl = r#"
interface org.example.methods

method TYPE() -> ()
method SELF() -> ()
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // The macro makes `Type` and `Self` of `r#type` and `self_`, not `TYPE` and `SELF`.
    assert_contains(
        &code,
        concat!(
            "    #[zlink(rename = \"TYPE\")]\n",
            "    async fn r#type(&mut self) -> zlink::Result<()>;\n",
            "    #[zlink(rename = \"SELF\")]\n",
            "    async fn self_(&mut self) -> zlink::Result<()>;\n",
        ),
    );
}

#[test]
fn method_names_with_flags_that_map_back() {
    let idl = r#"
interface org.example.methods

# [Supports 'more' flag]
method GetUUID() -> ()

# [Requires 'upgrade' flag]
method OpenFD() -> ()
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();

    // The attribute of the method that is renamed back anyway has the flag too.
    assert_contains(
        &code,
        concat!(
            "    #[zlink(rename = \"GetUUID\")]\n",
            "    async fn get_uuid(&mut self) -> zlink::Result<()>;\n",
            "    /// Calls the method with the `more` flag, streaming its replies.\n",
            "    #[zlink(more, rename = \"GetUUID\")]\n",
            "    async fn get_uuid_more(&mut self) -> ",
            "zlink::Result<impl zlink::futures_util::Stream<",
            "Item = zlink::Result<()>>>;\n",
            "    #[zlink(upgrade, rename = \"OpenFD\")]\n",
            "    async fn open_fd(&mut self) -> zlink::Result<()>;\n",
        ),
    );
}

#[test]
fn error_names_that_map_back() {
    let code = fixture_code("names.idl");

    // The `ReplyError` derive would name the error `HttpError` after its variant, so it's told the
    // name.
    assert_contains(
        &code,
        concat!(
            "    #[zlink(rename = \"HTTPError\")]\n",
            "    HttpError {\n",
            "        #[zlink(rename = \"self\")]\n",
            "        self_: String,\n",
            "    },\n",
        ),
    );

    // Only the errors whose variants are named differently are told the names.
    let idl = r#"
interface org.example.errors

# Not found.
error NotFound()

# Bad UTF-8.
error InvalidUTF8(offset: int)
error IOError()
error HTTP2Error(code: int)
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();
    assert_contains(
        &code,
        concat!(
            "    /// Not found.\n",
            "    NotFound,\n",
            "    /// Bad UTF-8.\n",
            "    #[zlink(rename = \"InvalidUTF8\")]\n",
            "    InvalidUtf8 {\n",
            "        offset: i64,\n",
            "    },\n",
            "    #[zlink(rename = \"IOError\")]\n",
            "    IoError,\n",
            "    #[zlink(rename = \"HTTP2Error\")]\n",
            "    Http2Error {\n",
            "        code: i64,\n",
            "    },\n",
        ),
    );
}

#[test]
fn enum_values_that_map_back() {
    let code = fixture_code("names.idl");

    // Serde would make `fast` and `http` of the variants `Fast` and `Http`, so it's told the
    // values. It makes `slow_down` of `SlowDown` already.
    assert_contains(
        &code,
        concat!(
            "#[serde(rename_all = \"snake_case\")]\n",
            "pub enum Mode {\n",
            "    #[serde(rename = \"Fast\")]\n",
            "    Fast,\n",
            "    SlowDown,\n",
            "    #[serde(rename = \"HTTP\")]\n",
            "    Http,\n",
            "}\n",
        ),
    );

    // What serde makes of the variants is what decides, not how the values look.
    let idl = r#"
interface org.example.enums

type Kind (
    foo,
    foo_bar,
    # The fast one.
    Fast,
    camelCase,
    x_1,
    a1,
    UPPER
)
"#;
    let interface = Interface::try_from(idl).unwrap();
    let code = generate_interface(&interface).unwrap();
    assert_contains(
        &code,
        concat!(
            "#[serde(rename_all = \"snake_case\")]\n",
            "pub enum Kind {\n",
            "    Foo,\n",
            "    FooBar,\n",
            "    /// The fast one.\n",
            "    #[serde(rename = \"Fast\")]\n",
            "    Fast,\n",
            "    #[serde(rename = \"camelCase\")]\n",
            "    CamelCase,\n",
            "    #[serde(rename = \"x_1\")]\n",
            "    X1,\n",
            "    A1,\n",
            "    #[serde(rename = \"UPPER\")]\n",
            "    Upper,\n",
            "}\n",
        ),
    );
}

#[test]
fn interface_without_errors() {
    let code = fixture_code("counter.idl");

    // The methods can't fail, so they return their outputs alone, however they're called.
    assert_contains(
        &code,
        concat!(
            "pub trait Counter {\n",
            "    /// Counts up to the limit.\n",
            "    async fn count(&mut self, limit: i64) -> zlink::Result<CountOutput>;\n",
            "    /// Counts up to the limit.\n",
            "    ///\n",
            "    /// Calls the method with the `more` flag, streaming its replies.\n",
            "    #[zlink(more, rename = \"Count\")]\n",
            "    async fn count_more(&mut self, limit: i64) -> ",
            "zlink::Result<impl zlink::futures_util::Stream<Item = zlink::Result<CountOutput>>>;\n",
            "    /// Dumps the counts over the upgraded connection.\n",
            "    #[zlink(upgrade)]\n",
            "    async fn dump(&mut self) -> zlink::Result<DumpOutput>;\n",
            "    /// Ticks the counter.\n",
            "    async fn tick(&mut self) -> zlink::Result<()>;\n",
            "    /// Ticks the counter.\n",
            "    ///\n",
            "    /// Calls the method with the `more` flag, streaming its replies.\n",
            "    #[zlink(more, rename = \"Tick\")]\n",
            "    async fn tick_more(&mut self) -> ",
            "zlink::Result<impl zlink::futures_util::Stream<Item = zlink::Result<()>>>;\n",
            "    /// Ticks the counter.\n",
            "    ///\n",
            "    /// Calls the method with the `upgrade` flag, so a successful reply upgrades the ",
            "connection.\n",
            "    #[zlink(upgrade, rename = \"Tick\")]\n",
            "    async fn tick_upgrade(&mut self) -> zlink::Result<()>;\n",
            "}\n",
        ),
    );

    // There's no error type.
    assert!(!code.contains("enum"), "error type found in:\n{code}");
    assert!(!code.contains("Error"), "error type found in:\n{code}");
}

#[test]
fn imports() {
    let interface = |idl: &'static str| Interface::try_from(idl).unwrap();
    let a = interface("interface org.example.a\nmethod A() -> (a: int)\n");
    let b = interface("interface org.example.b\nmethod B() -> (b: int)\n");
    let c = interface("interface org.example.c\nerror Failed()\nmethod C() -> (c: int)\n");
    let imports = "\nuse serde::{Deserialize, Serialize};\nuse zlink::proxy;\n\n";
    let derive = "#[derive(Debug, Clone, PartialEq, zlink::ReplyError)]\n";

    // The code of an interface imports the same, whether it has errors or not: the derive of the
    // errors is named by its path.
    let code = generate_interface(&a).unwrap();
    assert_contains(&code, imports);
    assert!(
        !code.contains("ReplyError"),
        "`ReplyError` found in:\n{code}"
    );
    let code = generate_interface(&c).unwrap();
    assert_contains(&code, imports);
    assert_contains(&code, derive);

    // So does the code of several interfaces, whether any of them has errors or not.
    let code = generate_interfaces(&[a.clone(), b]).unwrap();
    assert_contains(&code, imports);
    assert!(
        !code.contains("ReplyError"),
        "`ReplyError` found in:\n{code}"
    );
    let code = generate_interfaces(&[a, c]).unwrap();
    assert_contains(&code, imports);
    assert_contains(&code, derive);
    let imports = code.lines().filter(|line| line.starts_with("use ")).count();
    assert_eq!(imports, 2, "unexpected imports in:\n{code}");
}

#[test]
fn custom_int_type() {
    let idl = r#"
interface org.example.ints

type Counter (
    count: int,
    optional_count: ?int,
    values: []int,
    by_name: [string]int
)

error OutOfRange(value: int)

method Update(
    delta: int,
    limit: ?int,
    batch: []int,
    map: [string]int
) -> (
    count: int,
    label: string,
    items: []int,
    scores: [string]int
)

# [Requires 'more' flag]
method Stream() -> (tick: int)
"#;
    let interface = Interface::try_from(idl).unwrap();
    let mut generator = CodeGenerator::new().with_int_type(IntType::U32);
    generator.generate_interface(&interface, false).unwrap();
    let code = generator.output();

    // Custom struct fields.
    assert_contains(&code, "pub count: u32,");
    assert_contains(&code, "pub optional_count: Option<u32>,");
    assert_contains(&code, "pub values: Vec<u32>,");
    assert_contains(
        &code,
        "pub by_name: std::collections::HashMap<String, u32>,",
    );

    // Error fields.
    assert_contains(&code, "value: u32,");

    // Proxy method parameters.
    assert_contains(&code, "delta: u32");
    assert_contains(&code, "limit: Option<u32>");
    assert_contains(&code, "batch: &[u32]");
    assert_contains(&code, "map: &std::collections::HashMap<&str, u32>");

    // Output structs (both borrowing and owned).
    assert_contains(
        &code,
        "pub scores: std::collections::HashMap<&'a str, u32>,",
    );
    assert_contains(&code, "pub tick: u32,");

    // No default i64 remains.
    assert!(!code.contains("i64"), "unexpected `i64` in:\n{code}");
}

#[test]
fn int_type_default_and_display() {
    assert_eq!(IntType::default(), IntType::I64);
    assert_eq!(IntType::I8.to_string(), "i8");
    assert_eq!(IntType::I16.to_string(), "i16");
    assert_eq!(IntType::I32.to_string(), "i32");
    assert_eq!(IntType::I64.to_string(), "i64");
    assert_eq!(IntType::I128.to_string(), "i128");
    assert_eq!(IntType::Isize.to_string(), "isize");
    assert_eq!(IntType::U8.to_string(), "u8");
    assert_eq!(IntType::U16.to_string(), "u16");
    assert_eq!(IntType::U32.to_string(), "u32");
    assert_eq!(IntType::U64.to_string(), "u64");
    assert_eq!(IntType::U128.to_string(), "u128");
    assert_eq!(IntType::Usize.to_string(), "usize");
}

#[test]
fn generate_files_uses_selected_int_type() {
    let dir = tempfile::tempdir().unwrap();
    let idl_path = dir.path().join("counter.idl");
    let out_path = dir.path().join("generated.rs");

    std::fs::write(
        &idl_path,
        "interface org.example.counter\nmethod Get() -> (value: int)\n",
    )
    .unwrap();

    generate_files(
        &CodegenOptions::new([idl_path])
            .with_output(out_path.clone())
            .with_int_type(IntType::U32),
    )
    .unwrap();

    let code = std::fs::read_to_string(&out_path).unwrap();

    assert_contains(&code, "pub value: u32,");
    assert!(!code.contains("i64"), "unexpected `i64` in:\n{code}");
}

/// Generate the code for the `file`, one of the IDL files of the integration test, which the tests
/// here read to avoid duplicating them.
fn fixture_code(file: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("test-integration")
        .join(file);
    let idl =
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("Failed to read {file}: {e}"));

    let interface = Interface::try_from(idl.as_str()).unwrap();
    generate_interface(&interface).unwrap()
}

/// Assert that the `code` contains the `expected` code.
#[track_caller]
fn assert_contains(code: &str, expected: &str) {
    assert!(
        code.contains(expected),
        "`{expected}` not found in:\n{code}"
    );
}
