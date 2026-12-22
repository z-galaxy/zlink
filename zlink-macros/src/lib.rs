#![doc(
    html_logo_url = "https://raw.githubusercontent.com/z-galaxy/zlink/3660d731d7de8f60c8d82e122b3ece15617185e4/data/logo.png"
)]
#![deny(
    missing_debug_implementations,
    nonstandard_style,
    rust_2018_idioms,
    missing_docs
)]
#![warn(unreachable_pub)]
#![cfg_attr(not(doctest), doc = include_str!("../README.md"))]

mod utils;

mod naming;

#[cfg(feature = "introspection")]
mod attr_mode;

#[cfg(feature = "introspection")]
mod introspect;

mod reply_error;

#[cfg(feature = "proxy")]
mod proxy;

#[cfg(feature = "service")]
mod service;

#[cfg(feature = "service")]
mod service_derive;

/// Derives `Type` for structs and enums, generating appropriate `Type::Object` or `Type::Enum`
/// representation.
///
/// **Requires the `introspection` feature to be enabled.**
///
/// ## Structs
///
/// For structs, this macro supports named fields and unit structs. It will generate a
/// `Type` implementation that creates a `Type::Object` containing all the fields with their
/// names and types. Tuple structs are not supported as Varlink does not support unnamed fields.
///
/// ## Enums
///
/// For enums, this macro only supports unit variants (variants without associated data). It will
/// generate a `Type` implementation that creates a `Type::Enum` containing all the variant
/// names.
///
/// # Supported Attributes
///
/// The following attributes can be used to customize the behavior of this derive macro:
///
/// * `#[zlink(crate = "path")]` - Specifies the crate path to use for zlink types. Defaults to
///   `::zlink`.
///
/// # Limitations
///
/// The following types are **not** supported by this macro:
///
/// - **Tuple structs**: Varlink does not support unnamed fields
/// - **Enums with data**: Only unit enums (variants without associated data) are supported
/// - **Unions**: Not supported by Varlink
///
/// ```rust,compile_fail
/// # use zlink::introspect::Type;
/// #[derive(Type)]  // This will fail to compile
/// struct Point(f32, f32, f32);
/// ```
///
/// ```rust,compile_fail
/// # use zlink::introspect::Type;
/// #[derive(Type)]  // This will fail to compile
/// enum Status {
///     Active(String),  // Variants with data are not supported
///     Inactive,
/// }
/// ```
///
/// # Renaming
///
/// - `#[zlink(rename = "...")]` on a field or variant sets its name in the IDL.
/// - `#[zlink(rename_all = "...")]` on a struct applies a case convention to its fields, and on an
///   enum to its variant names. An explicit `rename` on an item overrides it.
///
/// Valid `rename_all` values are `lowercase`, `UPPERCASE`, `PascalCase`, `camelCase`,
/// `snake_case`, `SCREAMING_SNAKE_CASE`, `kebab-case` and `SCREAMING-KEBAB-CASE`. They mean the
/// same as they do in serde.
///
/// These attributes do not affect serialization. On a type that also derives serde traits, state
/// the same renaming to serde, or the IDL will not describe what is actually sent:
///
/// ```rust
/// use serde::Serialize;
/// use zlink::introspect::Type;
///
/// #[derive(Serialize, Type)]
/// #[serde(rename_all = "camelCase")]
/// #[zlink(rename_all = "camelCase")]
/// struct Membership {
///     user_name: String,
///     group_name: String,
/// }
/// ```
///
/// ## Field attributes
///
/// - `#[zlink(skip)]` — omit the field (or enum variant) from the emitted IDL. Use it to mirror
///   `#[serde(skip)]` so the described shape matches what serde actually sends.
/// - `#[zlink(flatten)]` — inline the field type's members in place, mirroring `#[serde(flatten)]`.
///   The field's type must be an inline object type (a `#[derive(Type)]` struct); a named custom
///   type or a scalar is a compile-time error.
///
/// Flattening a scalar is rejected:
/// ```rust,compile_fail
/// use zlink::introspect::Type;
/// #[derive(Type)]
/// struct Bad {
///     #[zlink(flatten)]
///     n: u32,
/// }
/// let _ = Bad::TYPE;
/// ```
///
/// `skip` and `rename` together are rejected:
/// ```rust,compile_fail
/// use zlink::introspect::Type;
/// #[derive(Type)]
/// struct Bad {
///     #[zlink(skip, rename = "x")]
///     n: u32,
/// }
/// ```
///
/// `skip` and `flatten` together are rejected:
/// ```rust,compile_fail
/// use zlink::introspect::Type;
/// #[derive(Type)]
/// struct Bad {
///     #[zlink(skip, flatten)]
///     n: u32,
/// }
/// ```
///
/// `flatten` and `rename` together are rejected:
/// ```rust,compile_fail
/// use zlink::introspect::Type;
/// #[derive(Type)]
/// struct Bad {
///     #[zlink(flatten, rename = "x")]
///     n: u32,
/// }
/// ```
///
/// Flattening a named custom type is rejected — its fields live behind a name, not inline:
/// ```rust,compile_fail
/// use zlink::introspect::{CustomType, Type};
/// #[derive(CustomType)]
/// struct Named {
///     a: u32,
/// }
/// #[derive(Type)]
/// struct Bad {
///     #[zlink(flatten)]
///     named: Named,
/// }
/// let _ = Bad::TYPE;
/// ```
///
/// `flatten` on an enum variant is rejected:
/// ```rust,compile_fail
/// use zlink::introspect::Type;
/// #[derive(Type)]
/// enum Bad {
///     #[zlink(flatten)]
///     Variant,
/// }
/// ```
///
/// # Examples
///
/// ## Named Structs
///
/// ```rust
/// use zlink::introspect::Type;
/// use zlink::idl;
///
/// #[derive(Type)]
/// struct Person {
///     name: String,
///     age: i32,
///     active: bool,
/// }
///
/// // Access the generated type information
/// match Person::TYPE {
///     idl::Type::Object(fields) => {
///         let field_vec: Vec<_> = fields.iter().collect();
///         assert_eq!(field_vec.len(), 3);
///
///         assert_eq!(field_vec[0].name(), "name");
///         assert_eq!(field_vec[0].ty(), &idl::Type::String);
///
///         assert_eq!(field_vec[1].name(), "age");
///         assert_eq!(field_vec[1].ty(), &idl::Type::Int);
///
///         assert_eq!(field_vec[2].name(), "active");
///         assert_eq!(field_vec[2].ty(), &idl::Type::Bool);
///     }
///     _ => panic!("Expected struct type"),
/// }
/// ```
///
/// ## Unit Structs
///
/// ```rust
/// # use zlink::introspect::Type;
/// # use zlink::idl;
/// #[derive(Type)]
/// struct Unit;
///
/// // Unit structs generate empty field lists
/// match Unit::TYPE {
///     idl::Type::Object(fields) => {
///         assert_eq!(fields.len(), 0);
///     }
///     _ => panic!("Expected struct type"),
/// }
/// ```
///
/// ## Complex Types
///
/// ```rust
/// # use zlink::introspect::Type;
/// # use zlink::idl;
/// #[derive(Type)]
/// struct Complex {
///     id: u64,
///     description: Option<String>,
///     tags: Vec<String>,
/// }
///
/// // The macro handles nested types like Option<T> and Vec<T>
/// match Complex::TYPE {
///     idl::Type::Object(fields) => {
///         let field_vec: Vec<_> = fields.iter().collect();
///
///         // Optional field becomes Type::Optional
///         match field_vec[1].ty() {
///             idl::Type::Optional(inner) => assert_eq!(inner.inner(), &idl::Type::String),
///             _ => panic!("Expected optional type"),
///         }
///
///         // Vec field becomes Type::Array
///         match field_vec[2].ty() {
///             idl::Type::Array(inner) => assert_eq!(inner.inner(), &idl::Type::String),
///             _ => panic!("Expected array type"),
///         }
///     }
///     _ => panic!("Expected struct type"),
/// }
/// ```
///
/// ## Unit Enums
///
/// ```rust
/// # use zlink::introspect::Type;
/// # use zlink::idl;
/// #[derive(Type)]
/// enum Status {
///     Active,
///     Inactive,
///     Pending,
/// }
///
/// // Unit enums generate variant lists
/// match Status::TYPE {
///     idl::Type::Enum(variants) => {
///         let variant_vec: Vec<_> = variants.iter().collect();
///         assert_eq!(variant_vec.len(), 3);
///         assert_eq!(variant_vec[0].name(), "Active");
///         assert_eq!(variant_vec[1].name(), "Inactive");
///         assert_eq!(variant_vec[2].name(), "Pending");
///     }
///     _ => panic!("Expected enum type"),
/// }
/// ```
#[cfg(feature = "introspection")]
#[proc_macro_derive(IntrospectType, attributes(zlink))]
pub fn derive_introspect_type(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    introspect::r#type::derive_type(input)
}

/// Derives `Type` for structs and enums, generating named custom type definitions.
///
/// **Requires the `introspection` feature to be enabled.**
///
/// This macro generates implementations of the `CustomType` trait, which provides named
/// custom type definitions suitable for IDL generation. It also generates a `Type` implementation
/// and therefore is mutually exclusive to `zlink::introspect::Type` derive macro.
///
/// ## Structs
///
/// For structs, this macro generates a `custom::Type::Object` containing the struct name and
/// all fields with their names and types.
///
/// ## Enums
///
/// For enums, this macro only supports unit variants and generates a `custom::Type::Enum`
/// containing the enum name and all variant names.
///
/// # Supported Attributes
///
/// The following attributes can be used to customize the behavior of this derive macro:
///
/// * `#[zlink(crate = "path")]` - Specifies the crate path to use for zlink types. Defaults to
///   `::zlink`.
///
/// # Renaming
///
/// - `#[zlink(rename = "...")]` on a field or variant sets its name in the IDL.
/// - `#[zlink(rename_all = "...")]` on a struct applies a case convention to its fields, and on an
///   enum to its variant names. An explicit `rename` on an item overrides it.
/// - `#[zlink(rename = "...")]` on the type itself sets the name of the custom type in the IDL.
///
/// Valid `rename_all` values are `lowercase`, `UPPERCASE`, `PascalCase`, `camelCase`,
/// `snake_case`, `SCREAMING_SNAKE_CASE`, `kebab-case` and `SCREAMING-KEBAB-CASE`. They mean the
/// same as they do in serde.
///
/// These attributes do not affect serialization. On a type that also derives serde traits, state
/// the same renaming to serde, or the IDL will not describe what is actually sent:
///
/// ```rust
/// use serde::Serialize;
/// use zlink::introspect::CustomType;
///
/// #[derive(Serialize, CustomType)]
/// #[serde(rename_all = "camelCase")]
/// #[zlink(rename_all = "camelCase")]
/// struct Membership {
///     user_name: String,
///     group_name: String,
/// }
/// ```
///
/// ## Field attributes
///
/// - `#[zlink(skip)]` — omit the field (or enum variant) from the emitted IDL. Use it to mirror
///   `#[serde(skip)]` so the described shape matches what serde actually sends.
/// - `#[zlink(flatten)]` — inline the field type's members in place, mirroring `#[serde(flatten)]`.
///   The field's type must be an inline object type (a `#[derive(Type)]` struct); a named custom
///   type or a scalar is a compile-time error.
///
/// Flattening a scalar is rejected:
/// ```rust,compile_fail
/// use zlink::introspect::CustomType;
/// #[derive(CustomType)]
/// struct Bad {
///     #[zlink(flatten)]
///     n: u32,
/// }
/// let _ = Bad::CUSTOM_TYPE;
/// ```
///
/// `skip` and `rename` together are rejected:
/// ```rust,compile_fail
/// use zlink::introspect::CustomType;
/// #[derive(CustomType)]
/// struct Bad {
///     #[zlink(skip, rename = "x")]
///     n: u32,
/// }
/// ```
///
/// # Examples
///
/// ## Named Structs
///
/// ```rust
/// use zlink::introspect::{CustomType, Type};
/// use zlink::idl;
///
/// #[derive(CustomType)]
/// struct Point {
///     x: f64,
///     y: f64,
/// }
///
/// // Access the generated custom type information
/// match Point::CUSTOM_TYPE {
///     idl::CustomType::Object(obj) => {
///         assert_eq!(obj.name(), "Point");
///         let fields: Vec<_> = obj.fields().collect();
///         assert_eq!(fields.len(), 2);
///         assert_eq!(fields[0].name(), "x");
///         assert_eq!(fields[1].name(), "y");
///     }
///     _ => panic!("Expected custom object type"),
/// }
///
/// match Point::TYPE {
///     idl::Type::Custom(name) => {
///         assert_eq!(*name, "Point");
///     }
///     _ => panic!("Expected custom type"),
/// }
/// ```
///
/// ## Unit Enums
///
/// ```rust
/// # use zlink::introspect::{CustomType, Type};
/// # use zlink::idl;
/// #[derive(CustomType)]
/// enum Status {
///     Active,
///     Inactive,
///     Pending,
/// }
///
/// // Access the generated custom enum type information
/// match Status::CUSTOM_TYPE {
///     idl::CustomType::Enum(enm) => {
///         assert_eq!(enm.name(), "Status");
///         let variants: Vec<_> = enm.variants().collect();
///         assert_eq!(variants.len(), 3);
///         assert_eq!(variants[0].name(), "Active");
///         assert_eq!(variants[1].name(), "Inactive");
///         assert_eq!(variants[2].name(), "Pending");
///     }
///     _ => panic!("Expected custom enum type"),
/// }
///
/// match Status::TYPE {
///     idl::Type::Custom(name) => {
///         assert_eq!(*name, "Status");
///     }
///     _ => panic!("Expected custom type"),
/// }
/// ```
#[cfg(feature = "introspection")]
#[proc_macro_derive(IntrospectCustomType, attributes(zlink))]
pub fn derive_introspect_custom_type(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    introspect::custom_type::derive_custom_type(input)
}

/// Derives `ReplyError` for enums, generating error definitions for Varlink service errors.
///
/// **Requires the `introspection` feature to be enabled.**
///
/// This macro generates implementations of the `ReplyError` trait, which provides a list of
/// error variants that can be returned by a Varlink service method. It supports unit variants,
/// variants with named fields, and single-field tuple variants (where the field type implements
/// `Type` and has a `Type::Object`).
///
/// # Supported Attributes
///
/// The following attributes can be used to customize the behavior of this derive macro:
///
/// * `#[zlink(interface = "...")]` - Specifies the interface that the errors belong to, as it does
///   for [`macro@ReplyError`]. The descriptions of other interfaces leave the errors out. Without
///   it, the description of any interface whose methods return the errors lists them.
/// * `#[zlink(crate = "path")]` - Specifies the crate path to use for zlink types. Defaults to
///   `::zlink`.
/// * `#[zlink(varlink_service)]` - On a variant, leaves it out of the definitions, as it holds an
///   error of the `org.varlink.service` interface (see
///   [`ReplyError`](derive@ReplyError#errors-of-orgvarlinkservice)).
///
/// # Renaming
///
/// - `#[zlink(rename = "...")]` on a field or variant sets its name in the IDL.
/// - `#[zlink(rename_all = "...")]` on the enum applies to error names, and on a variant to that
///   variant's fields. An explicit `rename` on an item overrides it. Error names in the IDL are
///   unqualified; the interface comes from `#[zlink(interface)]`.
///
/// Valid `rename_all` values are `lowercase`, `UPPERCASE`, `PascalCase`, `camelCase`,
/// `snake_case`, `SCREAMING_SNAKE_CASE`, `kebab-case` and `SCREAMING-KEBAB-CASE`. They mean the
/// same as they do in serde.
///
/// These attributes do not affect serialization on their own. [`macro@ReplyError`] reads the same
/// `#[zlink(rename)]` and `#[zlink(rename_all)]` attributes, so deriving both on the same enum
/// (the usual pairing) keeps the wire format and the IDL in sync automatically. Any other type
/// that separately derives serde traits still needs the same renaming stated to serde, or the IDL
/// will not describe what is actually sent:
///
/// ```rust
/// use zlink::{ReplyError, introspect};
///
/// // `UPPERCASE`, not `SCREAMING_SNAKE_CASE`: an error name has no place for underscores
/// // (`[A-Z][A-Za-z0-9]*`), so the screaming-snake form would not be expressible in Varlink.
/// #[derive(ReplyError, introspect::ReplyError)]
/// #[zlink(interface = "org.example.Test", rename_all = "UPPERCASE")]
/// enum ServiceError {
///     NotFound,
/// }
/// ```
///
/// # Example
///
/// ```rust
/// use zlink::introspect::ReplyError;
///
/// #[derive(ReplyError)]
/// enum ServiceError {
///     // Unit variant - no parameters
///     NotFound,
///
///     // Named field variant - multiple parameters
///     InvalidQuery {
///         message: String,
///         line: u32,
///     },
///
///     // Single tuple variant - uses fields from the wrapped type
///     ValidationFailed(ValidationDetails),
/// }
///
/// // Example struct for tuple variant
/// #[derive(zlink::introspect::Type)]
/// struct ValidationDetails {
///     field_name: String,
///     expected: String,
/// }
///
/// // Access the generated error variants
/// assert_eq!(ServiceError::VARIANTS.len(), 3);
/// assert_eq!(ServiceError::VARIANTS[0].name(), "NotFound");
/// assert!(ServiceError::VARIANTS[0].has_no_fields());
///
/// assert_eq!(ServiceError::VARIANTS[1].name(), "InvalidQuery");
/// assert!(!ServiceError::VARIANTS[1].has_no_fields());
/// ```
///
/// `#[zlink(skip)]` and `#[zlink(flatten)]` are not supported on error fields; they only apply to
/// `Type`/`CustomType`, where they mirror a `#[serde(..)]` attribute.
#[cfg(feature = "introspection")]
#[proc_macro_derive(IntrospectReplyError, attributes(zlink))]
pub fn derive_introspect_reply_error(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    introspect::reply_error::derive_reply_error(input)
}

/// Creates a client-side proxy for calling Varlink methods on a connection.
///
/// **Requires the `proxy` feature to be enabled.**
///
/// This attribute macro generates an implementation of the provided trait for `Connection<S>`,
/// automatically handling the serialization of method calls and deserialization of responses.
/// Each proxy trait targets a single Varlink interface.
///
/// The macro also generates a chain extension trait that allows you to chain multiple method
/// calls together for efficient batching across multiple interfaces.
///
/// # Supported Attributes
///
/// The following attributes can be used to customize the behavior of this macro:
///
/// * `interface` (required) - The Varlink interface name (e.g., `"org.varlink.service"`). It can
///   also be the only argument: `#[proxy("org.varlink.service")]`. It must be a valid Varlink
///   interface name, in reverse-domain notation, or the macro fails to compile.
/// * `crate` - Specifies the crate path to use for zlink types. Defaults to `::zlink`.
/// * `chain_name` - Custom name for the generated chain extension trait. Defaults to
///   `{TraitName}Chain`.
/// * `rename_all_arguments` - Applies a case convention to all method argument names. Valid values
///   are `lowercase`, `UPPERCASE`, `PascalCase`, `camelCase`, `snake_case`, `SCREAMING_SNAKE_CASE`,
///   `kebab-case`, `SCREAMING-KEBAB-CASE`. systemd's Varlink APIs, for instance, use `camelCase`
///   argument names (with `PascalCase` where a name mirrors a documented option name), so a proxy
///   for one typically wants `rename_all_arguments = "camelCase"`. Per-argument `#[zlink(rename =
///   "...")]` takes precedence over `rename_all_arguments`. Every argument name -- whether a
///   convention produced it, a rename gave it, or it is just the Rust identifier -- must fit the
///   Varlink field-name grammar (`[A-Za-z](_?[A-Za-z0-9])*`), so a name that steps outside it is
///   rejected at compile time. That is the case for `kebab-case` on a multi-word argument, say:
///
/// ```rust,compile_fail
/// # use zlink::proxy;
/// #[proxy(interface = "org.example.Config", rename_all_arguments = "kebab-case")]
/// trait ConfigProxy {
///     // `dry_run` would become `dry-run`, which Varlink cannot express.
///     async fn set_config(&mut self, dry_run: bool) -> zlink::Result<Result<(), MyError>>;
/// }
/// # #[derive(Debug, serde::Serialize, serde::Deserialize)]
/// # enum MyError {}
/// ```
///
/// It is also the case for a Rust identifier that the grammar doesn't allow, such as one with a
/// leading underscore, unless you give the argument a name with `#[zlink(rename = "...")]`:
///
/// ```rust,compile_fail
/// # use zlink::proxy;
/// #[proxy("org.example.Config")]
/// trait ConfigProxy {
///     // `_dry_run` is a fine Rust identifier, but not a name Varlink can express.
///     async fn set_config(&mut self, _dry_run: bool) -> zlink::Result<Result<(), MyError>>;
/// }
/// # #[derive(Debug, serde::Serialize, serde::Deserialize)]
/// # enum MyError {}
/// ```
///
/// An interface name that is not in reverse-domain notation is rejected at compile time as well:
///
/// ```rust,compile_fail
/// # use zlink::proxy;
/// #[proxy("Calculator")]
/// trait CalculatorProxy {
///     async fn add(&mut self, a: i64, b: i64) -> zlink::Result<Result<i64, MyError>>;
/// }
/// # #[derive(Debug, serde::Serialize, serde::Deserialize)]
/// # enum MyError {}
/// ```
///
/// # Example
///
/// ```rust
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// use zlink::proxy;
/// use serde::{Deserialize, Serialize};
/// use serde_prefix_all::prefix_all;
/// use futures_util::stream::Stream;
///
/// #[proxy("org.example.MyService")]
/// trait MyServiceProxy {
///     // Non-streaming methods can use borrowed types.
///     async fn get_status(&mut self) -> zlink::Result<Result<Status<'_>, MyError<'_>>>;
///     async fn set_value(
///         &mut self,
///         key: &str,
///         value: i32,
///     ) -> zlink::Result<Result<(), MyError<'_>>>;
///     #[zlink(rename = "ListMachines")]
///     async fn list_machines(&mut self) -> zlink::Result<Result<Vec<Machine<'_>>, MyError<'_>>>;
///     // Streaming methods must use owned types (DeserializeOwned) because the internal buffer may
///     // be reused between stream iterations.
///     #[zlink(rename = "GetStatus", more)]
///     async fn stream_status(
///         &mut self,
///     ) -> zlink::Result<
///         impl Stream<Item = zlink::Result<Result<OwnedStatus, OwnedMyError>>>,
///     >;
/// }
///
/// // The macro generates:
/// // impl<S: Socket> MyServiceProxy for Connection<S> { ... }
///
/// // Borrowed types for non-streaming methods.
/// #[derive(Debug, Serialize, Deserialize)]
/// struct Status<'m> {
///     active: bool,
///     message: &'m str,
/// }
///
/// #[derive(Debug, Serialize, Deserialize)]
/// struct Machine<'m> { name: &'m str }
///
/// #[prefix_all("org.example.MyService.")]
/// #[derive(Debug, Serialize, Deserialize)]
/// #[serde(tag = "error", content = "parameters")]
/// enum MyError<'a> {
///     NotFound,
///     InvalidRequest,
///     // Parameters must be named.
///     CodedError { code: u32, message: &'a str },
/// }
///
/// // Owned types for streaming methods (required by the `more` attribute).
/// #[derive(Debug, Serialize, Deserialize)]
/// struct OwnedStatus {
///     active: bool,
///     message: String,
/// }
///
/// #[prefix_all("org.example.MyService.")]
/// #[derive(Debug, Serialize, Deserialize)]
/// #[serde(tag = "error", content = "parameters")]
/// enum OwnedMyError {
///     NotFound,
///     InvalidRequest,
///     CodedError { code: u32, message: String },
/// }
///
/// // Example usage:
/// # use zlink::test_utils::mock_socket::MockSocket;
/// # let responses = vec![
/// #     r#"{"parameters":{"active":true,"message":"System running"}}"#,
/// # ];
/// # let socket = MockSocket::with_responses(&responses);
/// # let mut conn = zlink::Connection::new(socket);
/// let result = conn.get_status().await?.unwrap();
/// assert_eq!(result.active, true);
/// assert_eq!(result.message, "System running");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
/// ```
///
/// # Chaining Method Calls
///
/// The proxy macro generates chain extension traits that allow you to batch multiple method calls
/// together. This is useful for reducing round trips and efficiently calling methods across
/// multiple interfaces. Each method gets a `chain_` prefixed variant that starts a chain.
///
/// **Important**: Chain methods are only generated for proxy methods that use owned types
/// (`DeserializeOwned`) in their return type. Methods with borrowed types (non-static lifetimes)
/// don't get chain variants since the internal buffer may be reused between stream iterations.
/// Input arguments can still use borrowed types.
///
/// ## Example: Chaining Method Calls
///
/// ```rust
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// # use zlink::proxy;
/// # use serde::{Deserialize, Serialize};
/// # use futures_util::{pin_mut, TryStreamExt};
/// #
/// // Owned reply types for chain API.
/// # #[derive(Debug, Serialize, Deserialize)]
/// # struct User { id: u64, name: String }
/// # #[derive(Debug, Serialize, Deserialize)]
/// # struct Post { id: u64, user_id: u64, content: String }
/// # #[derive(Debug, Serialize, Deserialize)]
/// # #[serde(untagged)]
/// # enum BlogReply {
/// #     User(User),
/// #     Post(Post),
/// #     Posts(Vec<Post>)
/// # }
/// # #[derive(Debug, Serialize, Deserialize)]
/// # #[serde(tag = "error")]
/// # enum BlogError { NotFound, InvalidInput }
/// # impl std::fmt::Display for BlogError {
/// #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
/// #         match self {
/// #             Self::NotFound => write!(f, "Not found"),
/// #             Self::InvalidInput => write!(f, "Invalid input")
/// #         }
/// #     }
/// # }
/// # impl std::error::Error for BlogError {}
/// #
/// // Define proxies with owned return types - chain methods are generated.
/// #[proxy("org.example.blog.Users")]
/// trait UsersProxy {
///     async fn get_user(&mut self, id: u64)
///         -> zlink::Result<Result<BlogReply, BlogError>>;
///     async fn create_user(&mut self, name: &str)
///         -> zlink::Result<Result<BlogReply, BlogError>>;
/// }
///
/// #[proxy("org.example.blog.Posts")]
/// trait PostsProxy {
///     async fn get_posts_by_user(&mut self, user_id: u64)
///         -> zlink::Result<Result<BlogReply, BlogError>>;
///     async fn create_post(&mut self, user_id: u64, content: &str)
///         -> zlink::Result<Result<BlogReply, BlogError>>;
/// }
///
/// # use zlink::test_utils::mock_socket::MockSocket;
/// # let responses = vec![
/// #     r#"{"parameters":{"id":1,"name":"Alice"}}"#,
/// #     r#"{"parameters":{"id":1,"user_id":1,"content":"My first post!"}}"#,
/// #     r#"{"parameters":[{"id":1,"user_id":1,"content":"My first post!"}]}"#,
/// #     r#"{"parameters":{"id":1,"name":"Alice"}}"#,
/// # ];
/// # let socket = MockSocket::with_responses(&responses);
/// # let mut conn = zlink::Connection::new(socket);
/// let chain = conn
///     .chain_create_user("Alice")?
///     .create_post(1, "My first post!")?
///     .get_posts_by_user(1)?
///     .get_user(1)?;
///
/// // Send all calls in a single batch.
/// let replies = chain.send::<BlogReply, BlogError>().await?;
/// pin_mut!(replies);
///
/// // Process replies in order.
/// let mut reply_count = 0;
/// while let Some((reply, _fds)) = replies.try_next().await? {
///     reply_count += 1;
///     if let Ok(response) = reply {
///         match response.parameters() {
///             Some(BlogReply::User(user)) => assert_eq!(user.name, "Alice"),
///             Some(BlogReply::Post(post)) => assert_eq!(post.content, "My first post!"),
///             Some(BlogReply::Posts(posts)) => assert_eq!(posts.len(), 1),
///             None => {} // set_value returns empty response
///         }
///     }
/// }
/// assert_eq!(reply_count, 4); // We made 4 calls
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
/// ```
///
/// ## Combining Multiple Services
///
/// You can chain calls across multiple custom services. Define a combined reply type that can
/// deserialize responses from all interfaces:
///
/// ```rust
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// # use zlink::proxy;
/// # use serde::{Deserialize, Serialize};
/// # use futures_util::{pin_mut, TryStreamExt};
/// #
/// # #[derive(Debug, Serialize, Deserialize)]
/// # struct Status { active: bool, message: String }
/// # #[derive(Debug, Serialize, Deserialize)]
/// # struct HealthInfo { healthy: bool, uptime: u64 }
/// # #[derive(Debug, Serialize, Deserialize)]
/// # #[serde(tag = "error")]
/// # enum ServiceError { NotFound, InvalidRequest }
/// # impl std::fmt::Display for ServiceError {
/// #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
/// #         match self {
/// #             Self::NotFound => write!(f, "Not found"),
/// #             Self::InvalidRequest => write!(f, "Invalid input")
/// #         }
/// #     }
/// # }
/// # impl std::error::Error for ServiceError {}
/// #
/// // Multiple proxies with owned return types.
/// #[proxy("com.example.StatusService")]
/// trait StatusProxy {
///     async fn get_status(&mut self) -> zlink::Result<Result<Status, ServiceError>>;
/// }
///
/// #[proxy("com.example.HealthService")]
/// trait HealthProxy {
///     async fn get_health(&mut self) -> zlink::Result<Result<HealthInfo, ServiceError>>;
/// }
///
/// // Combined reply type for cross-interface chaining.
/// #[derive(Debug, Deserialize)]
/// #[serde(untagged)]
/// enum CombinedReply {
///     Status(Status),
///     Health(HealthInfo),
/// }
///
/// # use zlink::test_utils::mock_socket::MockSocket;
/// # let responses = vec![
/// #     r#"{"parameters":{"active":true,"message":"Running"}}"#,
/// #     r#"{"parameters":{"healthy":true,"uptime":12345}}"#,
/// # ];
/// # let socket = MockSocket::with_responses(&responses);
/// # let mut conn = zlink::Connection::new(socket);
/// // Chain calls across both services.
/// let chain = conn
///     .chain_get_status()?
///     .get_health()?;
///
/// let replies = chain.send::<CombinedReply, ServiceError>().await?;
/// pin_mut!(replies);
///
/// let mut count = 0;
/// while let Some((reply, _fds)) = replies.try_next().await? {
///     count += 1;
///     if let Ok(response) = reply {
///         match response.parameters() {
///             Some(CombinedReply::Status(s)) => println!("Status: {}", s.message),
///             Some(CombinedReply::Health(h)) => println!("Uptime: {}", h.uptime),
///             None => {}
///         }
///     }
/// }
/// assert_eq!(count, 2);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
/// ```
///
/// ## Replies Without Parameters
///
/// A chain receives all of its replies as the reply type passed to `send`, so that type has to
/// take the parameters of each of them. A service can send the parameters of a reply that has none
/// as an empty object, which `()` doesn't take. So for a chain of methods that return `()`, use an
/// empty struct such as `#[derive(Debug, serde::Deserialize)] struct Empty {}` as the reply type: a
/// reply without parameters gives `None` for them, and one with an empty object of them gives
/// `Some(Empty {})`. In a chain of methods that return `()` and ones that don't, make it the last
/// variant of an untagged enum like `CombinedReply` above: it ignores the fields that it doesn't
/// know, so it would take the replies to the other methods too if it came before their variants.
///
/// ## Chain Extension Traits
///
/// For each proxy trait, the macro generates a corresponding chain extension trait. For example,
/// `FtlProxy` gets `FtlProxyChain`. This trait is automatically implemented for `Chain` types,
/// allowing seamless method chaining across interfaces.
///
/// # Method Requirements
///
/// Proxy methods must:
/// - Take `&mut self` as the first parameter
/// - Can be either `async fn` or return `impl Future`
/// - Return `zlink::Result<Result<ReplyType, ErrorType>>` (outer Result for connection errors,
///   `org.varlink.service` errors and errors that `ErrorType` doesn't know, inner for method
///   errors), or `zlink::Result<ReplyType>` if they [cannot fail](#methods-that-cannot-fail)
/// - The arguments, except a [`#[zlink(fds)]`](#sending-file-descriptors) one, can be any type that
///   implements `serde::Serialize` and `Debug`
/// - The reply type (`Ok` case of the inner `Result`, or of the only one of a method that cannot
///   fail) must be a type that implements `serde::Deserialize` and `Debug`, and deserializes itself
///   from a JSON object, or `()` for a method whose replies have no parameters. Typically you'd
///   just use a struct that derives `serde::Deserialize` and `Debug`.
/// - The reply error type (`Err` case of the inner `Result`) must be a type that implements
///   `serde::Deserialize` and `Debug`, and deserializes itself from a JSON object with two fields:
///   - `error`: a string containing the fully qualified error name
///   - `parameters`: an optional object containing all the fields of the error
///
/// # Methods That Cannot Fail
///
/// A method that cannot fail returns `zlink::Result<ReplyType>`, without the inner `Result` and so
/// without an error type for it. Any error reply to it becomes a `zlink::Error`: an error of the
/// `org.varlink.service` interface that zlink can decode becomes `zlink::Error::VarlinkService`,
/// and any other error reply becomes `zlink::Error::UnknownErrorReply`.
///
/// ```rust
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// use serde::Deserialize;
/// use zlink::proxy;
///
/// #[proxy("org.example.Counter")]
/// trait CounterProxy {
///     async fn get_count(&mut self) -> zlink::Result<Count>;
/// }
///
/// #[derive(Debug, Deserialize)]
/// struct Count {
///     count: u64,
/// }
///
/// # use zlink::test_utils::mock_socket::MockSocket;
/// # let responses = [r#"{"parameters":{"count":42}}"#];
/// # let mut conn = zlink::Connection::new(MockSocket::with_responses(&responses));
/// let count = conn.get_count().await?;
/// assert_eq!(count.count, 42);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
/// ```
///
/// The macro tells a method that can fail from one that cannot by the name of the type that the
/// `zlink::Result` holds: a `Result` holds the reply and error types, and any other type is the
/// reply type. So write out the `Result<ReplyType, ErrorType>` of a method that can fail, rather
/// than use an alias of another name for it. With `type Fallible<T> = Result<T, MyError>`, a method
/// that returns `zlink::Result<Fallible<Reply>>` would be taken for one that cannot fail, whose
/// reply type is `Fallible<Reply>`: the code would build all the same, but the method would fail to
/// read its replies, as it would read their parameters as a `Result`.
///
/// Calls of methods that cannot fail can be chained like those of other methods (see [Chaining
/// Method Calls](#chaining-method-calls)), and the replies of a chain of them can be received with
/// `zlink::reply::Infallible` as the error type:
/// `chain.send::<ReplyParams, zlink::reply::Infallible>()`. A chain decodes the error replies to
/// all of its calls with the error type passed to `send`, though, as a method that can fail decodes
/// those to it with its own: an error of the `org.varlink.service` interface that zlink can decode
/// becomes `zlink::Error::VarlinkService`, any other error that the error type knows becomes an
/// inner `Err`, even one to a method that cannot fail, and the rest become
/// `zlink::Error::UnknownErrorReply`.
///
/// # Method Names
///
/// By default, method names are converted from snake_case to PascalCase for the Varlink call.
/// To specify a different Varlink method name, use the `#[zlink(rename = "...")]` attribute. See
/// `list_machines` in the example above.
///
/// Either way, the name must be a valid Varlink method name (`[A-Z][A-Za-z0-9]*`), which is checked
/// at compile time:
///
/// ```rust,compile_fail
/// # use zlink::proxy;
/// #[proxy("org.example.Status")]
/// trait StatusProxy {
///     // `get-status` is not a name Varlink can express.
///     #[zlink(rename = "get-status")]
///     async fn status(&mut self) -> zlink::Result<Result<(), MyError>>;
/// }
/// # #[derive(Debug, serde::Serialize, serde::Deserialize)]
/// # enum MyError {}
/// ```
///
/// # Streaming Methods
///
/// For methods that support streaming (the 'more' flag), use the `#[zlink(more)]` attribute.
/// Streaming methods must return `Result<impl Stream<Item = Result<Result<ReplyType,
/// ErrorType>>>>`, or `Result<impl Stream<Item = Result<ReplyType>>>` if they cannot fail. The
/// proxy will automatically set the 'more' flag on the call and return a stream of replies.
///
/// The reply and error types must be owned (`DeserializeOwned`), as the replies can't borrow from
/// the buffer that the connection reads into, which the next reply reuses.
///
/// The stream isn't `Unpin`, so it needs to be pinned to be polled, e.g. with `std::pin::pin!`,
/// or boxed with [`StreamExt::boxed`], or [`StreamExt::boxed_local`] if it isn't `Send`, which
/// also gives it a type that can be named. It's `Send` if the connection and the futures of its
/// socket are, so that a task that holds it across an `.await` can run on a multi-threaded runtime.
///
/// The stream also implements `Debug`, which code that calls the method on a connection can rely
/// on. For code that is generic over the trait to rely on it too, the method can declare it, as in
/// `impl Stream<Item = ...> + Debug`.
///
/// [`StreamExt::boxed`]: https://docs.rs/futures-util/latest/futures_util/stream/trait.StreamExt.html#method.boxed
/// [`StreamExt::boxed_local`]: https://docs.rs/futures-util/latest/futures_util/stream/trait.StreamExt.html#method.boxed_local
///
/// # One-way Methods
///
/// For fire-and-forget methods that don't expect a reply, use the `#[zlink(oneway)]` attribute.
/// One-way methods send the call and return immediately without waiting for a response. The method
/// must return `zlink::Result<()>` (just the outer Result for connection errors, no inner Result
/// since there's no reply to process). Without the attribute, a method that returns
/// `zlink::Result<()>` is a regular method that cannot fail, which waits for its reply.
///
/// One-way methods cannot be combined with `#[zlink(more)]`, `#[zlink(upgrade)]` or
/// `#[zlink(return_fds)]`.
///
/// This attribute is particularly useful in combination with chaining method calls. When you chain
/// oneway methods with regular methods, the oneway calls are sent but don't contribute to the reply
/// stream. For example, if you chain 4 calls where 2 are regular and 2 are oneway, you'll only
/// receive 2 replies. This allows you to efficiently batch side-effect operations (like resets or
/// notifications) alongside queries in a single round-trip.
///
/// ```rust
/// # use zlink::proxy;
/// # use serde::{Deserialize, Serialize};
/// #[proxy("org.example.Notifications")]
/// trait NotificationsProxy {
///     /// Fire-and-forget notification - returns immediately without waiting for a reply.
///     #[zlink(oneway)]
///     async fn notify(&mut self, message: &str) -> zlink::Result<()>;
///
///     /// Another one-way method with multiple parameters.
///     #[zlink(oneway)]
///     async fn log_event(&mut self, level: &str, message: &str, timestamp: u64)
///         -> zlink::Result<()>;
/// }
/// ```
///
/// # Upgrade Methods
///
/// A method call can ask for its connection to be upgraded to another protocol, typically a binary
/// one, e.g. to transfer large amounts of data or to pass file descriptors. Use the
/// `#[zlink(upgrade)]` attribute for such methods. Other than the `upgrade` flag the proxy sets on
/// the call, they are like regular methods: they take `&mut self` and return
/// `zlink::Result<Result<ReplyType, ErrorType>>`, or `zlink::Result<ReplyType>` if they cannot
/// fail.
///
/// The service confirms the upgrade with a single successful reply, after which neither side speaks
/// Varlink on the connection anymore. So if the method returns `Ok(Ok(_))` (`Ok(_)` for a method
/// that cannot fail), take the socket out of the connection using `Connection::split`,
/// `ReadConnection::into_read_half` and `WriteConnection::into_write_half`. The data that the
/// service sent after its reply may have been read along with it already, in which case the read
/// half that `into_read_half` returns, returns that data first.
///
/// If the service replies with an error instead, it has refused the upgrade and the connection is
/// still a Varlink one. Therefore, don't send any data of the new protocol before the reply
/// confirms the upgrade.
///
/// File descriptors that arrive along with the reply are returned by the method if it's also marked
/// with `#[zlink(return_fds)]`, and closed otherwise. The ones that arrive after the reply are
/// returned by that read half, along with the data they arrived with.
///
/// Upgrade methods cannot be combined with `#[zlink(more)]` since a single reply confirms an
/// upgrade, nor with `#[zlink(oneway)]` since an upgrade needs a reply. They don't get a `chain_`
/// variant either.
///
/// ```rust
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// use serde::{Deserialize, Serialize};
/// use zlink::{connection::socket::ReadHalf, proxy};
///
/// #[proxy("org.example.Blobs")]
/// trait BlobsProxy {
///     /// Ask for the blob to be sent over the connection once the service replies.
///     #[zlink(upgrade)]
///     async fn download(&mut self, name: &str) -> zlink::Result<Result<Download, BlobError>>;
/// }
///
/// #[derive(Debug, Serialize, Deserialize)]
/// struct Download {
///     size: usize,
/// }
///
/// #[derive(Debug, Serialize, Deserialize)]
/// #[serde(tag = "error")]
/// enum BlobError {
///     NotFound,
/// }
///
/// # use zlink::test_utils::mock_socket::MockSocket;
/// # // The service starts sending the blob right after its reply.
/// # let reads = [b"{\"parameters\":{\"size\":4}}\0blob".as_slice()];
/// # let mut conn = zlink::Connection::new(MockSocket::with_reads(&reads, vec![]));
/// let download = conn.download("blob").await?.unwrap();
///
/// // The upgrade is confirmed so the connection doesn't speak Varlink anymore.
/// let (read, _write) = conn.split();
/// let mut read = read.into_read_half();
/// let mut blob = Vec::new();
/// let mut buf = [0; 1024];
/// while blob.len() < download.size {
///     let result = read.read(&mut buf).await?;
///     if result.bytes_read() == 0 {
///         break;
///     }
///     blob.extend_from_slice(&buf[..result.bytes_read()]);
/// }
/// assert_eq!(blob, b"blob");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
/// ```
///
/// # File Descriptor Passing
///
/// **Requires the `std` feature to be enabled.**
///
/// Methods can send and receive file descriptors using the following attributes:
///
/// ## Sending File Descriptors
///
/// Use `#[zlink(fds)]` on a parameter to send file descriptors with the method call. Its type can
/// be any collection (`IntoIterator`) of things that convert into `zlink::Fd`: owned
/// file descriptors (`Vec<OwnedFd>`), shared ones (`Vec<Arc<File>>`), borrowed ones
/// (`[BorrowedFd<'_>; 2]`), or a mix of them (`Vec<Fd<'_>>`). Only one FD parameter is allowed per
/// method.
///
/// ## Receiving File Descriptors
///
/// Use `#[zlink(return_fds)]` on a method to indicate it returns file descriptors. The method's
/// return type must be `Result<(Result<ReplyType, ErrorType>, Vec<OwnedFd>)>` - a tuple containing
/// both the method result and the received file descriptors - or `Result<(ReplyType,
/// Vec<OwnedFd>)>` for a method that cannot fail. The FDs are available regardless of whether the
/// method succeeded or failed, unless it failed with the outer error.
///
/// As the Varlink specification has it, the connection receives file descriptors only for the
/// methods marked so: those that come with the replies to the other methods are closed.
///
/// ## Example: File Descriptor Passing
///
/// File descriptors are passed out-of-band from the encoded JSON parameters. The typical pattern
/// is to include integer indexes in your JSON parameters that reference positions in the FD
/// vector. This is similar to how D-Bus handles FD passing.
///
/// ```rust
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// use zlink::proxy;
/// use serde::{Deserialize, Serialize};
/// use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
///
/// #[proxy("org.example.FileService")]
/// trait FileServiceProxy {
///     // Send file descriptors to the service, borrowed, so the caller keeps them
///     // The stdin/stdout parameters are indexes into the FDs array
///     async fn spawn_process(
///         &mut self,
///         command: String,
///         stdin_fd: u32,
///         stdout_fd: u32,
///         #[zlink(fds)] fds: [BorrowedFd<'_>; 2],
///     ) -> zlink::Result<Result<ProcessInfo, FileError>>;
///
///     // Receive file descriptors from the service
///     // Returns metadata with FD indexes and the actual FDs
///     #[zlink(return_fds)]
///     async fn open_files(
///         &mut self,
///         paths: Vec<String>,
///     ) -> zlink::Result<(Result<Vec<FileInfo>, FileError>, Vec<OwnedFd>)>;
/// }
///
/// #[derive(Debug, Serialize, Deserialize)]
/// struct ProcessInfo {
///     pid: u32,
/// }
///
/// // Response contains FD indexes referencing the FD vector
/// #[derive(Debug, Serialize, Deserialize)]
/// struct FileInfo {
///     path: String,
///     fd: u32,  // Index into the FD vector (0, 1, 2, etc.)
/// }
///
/// #[derive(Debug, Serialize, Deserialize)]
/// #[serde(tag = "error")]
/// enum FileError {
///     NotFound { path: String },
///     PermissionDenied { path: String },
/// }
/// # impl std::error::Error for FileError {}
/// # impl std::fmt::Display for FileError {
/// #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
/// #         match self {
/// #             FileError::NotFound { path } => write!(f, "File not found: {}", path),
/// #             FileError::PermissionDenied { path } =>
/// #                 write!(f, "Permission denied: {}", path),
/// #         }
/// #     }
/// # }
///
/// // Example usage:
/// # use std::os::unix::net::UnixStream;
/// # use zlink::test_utils::mock_socket::MockSocket;
/// // Sending FDs: Pass indexes as regular parameters
/// # let (stdin_pipe, _w1) = UnixStream::pair()?;
/// # let (stdout_pipe, _w2) = UnixStream::pair()?;
/// # let send_response = r#"{"parameters":{"pid":1234}}"#;
/// # let send_socket = MockSocket::with_responses(&[send_response]);
/// # let mut send_conn = zlink::Connection::new(send_socket);
/// let fds = [stdin_pipe.as_fd(), stdout_pipe.as_fd()];
/// // Parameters reference FD indexes: stdin_fd=0, stdout_fd=1
/// let result = send_conn.spawn_process("/bin/cat".to_string(), 0, 1, fds).await?;
/// let process_info = result?;
/// assert_eq!(process_info.pid, 1234);
///
/// // Receiving FDs: Response contains indexes that reference the FD vector
/// # let (file1, _w3) = UnixStream::pair()?;
/// # let (file2, _w4) = UnixStream::pair()?;
/// # let recv_response = r#"{
/// #   "parameters": [
/// #     {"path": "/etc/config.txt", "fd": 0},
/// #     {"path": "/var/data.bin", "fd": 1}
/// #   ]
/// # }"#;
/// # let recv_fds = vec![vec![file1.into(), file2.into()]];
/// # let recv_socket = MockSocket::new(&[recv_response], recv_fds);
/// # let mut recv_conn = zlink::Connection::new(recv_socket);
/// let (result, received_fds) = recv_conn
///     .open_files(vec!["/etc/config.txt".to_string(), "/var/data.bin".to_string()])
///     .await?;
/// let file_list = result?;
/// assert_eq!(file_list.len(), 2);
/// assert_eq!(received_fds.len(), 2);
/// // Use the fd field to match file info with actual FDs
/// for file_info in &file_list {
///     let fd = &received_fds[file_info.fd as usize];
///     println!("File {} has FD at index {}", file_info.path, file_info.fd);
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
/// ```
///
/// ## Parameter Renaming
///
/// Use `#[zlink(rename = "name")]` on parameters to customize their serialized names in the
/// Varlink protocol. This is useful when the Rust parameter name doesn't match the expected
/// Varlink parameter name.
///
/// ```rust
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// # use zlink::proxy;
/// # use serde::{Deserialize, Serialize};
/// #[proxy("org.example.Users")]
/// trait UsersProxy {
///     async fn create_user(
///         &mut self,
///         #[zlink(rename = "user_name")] name: String,
///         #[zlink(rename = "user_email")] email: String,
///     ) -> zlink::Result<Result<UserId, UserError>>;
/// }
/// # #[derive(Debug, Serialize, Deserialize)]
/// # struct UserId { id: u32 }
/// # #[derive(Debug, Serialize, Deserialize)]
/// # #[serde(tag = "error")]
/// # enum UserError { InvalidInput }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
/// ```
///
/// Like every argument name, the new name must fit the Varlink field-name grammar:
///
/// ```rust,compile_fail
/// # use zlink::proxy;
/// #[proxy("org.example.Config")]
/// trait ConfigProxy {
///     // `dry-run` is not a name Varlink can express.
///     async fn set_config(
///         &mut self,
///         #[zlink(rename = "dry-run")] dry_run: bool,
///     ) -> zlink::Result<Result<(), MyError>>;
/// }
/// # #[derive(Debug, serde::Serialize, serde::Deserialize)]
/// # enum MyError {}
/// ```
///
/// # Generic Parameters
///
/// The proxy macro supports generic type parameters on individual methods. Note that generic
/// parameters on the trait itself are not currently supported.
///
/// ```rust
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// # use zlink::proxy;
/// # use serde::{Deserialize, Serialize};
/// # #[derive(Debug, Serialize, Deserialize)]
/// # struct StoredValue<T> { data: T }
/// # #[derive(Debug, Serialize, Deserialize)]
/// # struct ProcessReply<'a> { result: &'a str }
/// # #[derive(Debug, Serialize, Deserialize)]
/// # #[serde(tag = "error")]
/// # enum StorageError { NotFound }
/// # impl std::fmt::Display for StorageError {
/// #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
/// #         write!(f, "Storage error")
/// #     }
/// # }
/// # impl std::error::Error for StorageError {}
/// #
/// #[proxy("org.example.Storage")]
/// trait StorageProxy {
///     // Method-level generics with trait bounds
///     async fn store<'a, T: Serialize + std::fmt::Debug>(
///         &mut self,
///         key: &'a str,
///         value: T,
///     ) -> zlink::Result<Result<(), StorageError>>;
///
///     // Generic methods with where clauses
///     async fn process<T>(&mut self, data: T)
///         -> zlink::Result<Result<ProcessReply<'_>, StorageError>>
///     where
///         T: Serialize + std::fmt::Debug;
///
///     // Methods can use generic type parameters in both input and output
///     async fn store_and_return<'a, T>(&mut self, key: &'a str, value: T)
///         -> zlink::Result<Result<StoredValue<T>, StorageError>>
///     where
///         T: Serialize + for<'de> Deserialize<'de> + std::fmt::Debug;
/// }
///
/// // Example usage:
/// # use zlink::test_utils::mock_socket::MockSocket;
/// # let responses = vec![
/// #     r#"{"parameters":null}"#, // store returns empty Ok
/// # ];
/// # let socket = MockSocket::with_responses(&responses);
/// # let mut conn = zlink::Connection::new(socket);
/// // Store a value with generic type
/// let result = conn.store("my-key", 42i32).await?;
/// assert!(result.is_ok());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
/// ```
#[cfg(feature = "proxy")]
#[proc_macro_attribute]
pub fn proxy(
    attr: proc_macro::TokenStream,
    input: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    proxy::proxy(attr.into(), input.into()).into()
}

/// Implements `serde::{Serialize, Deserialize}` for service error enums.
///
/// This macro automatically generates both `Serialize` and `Deserialize` implementations for error
/// types that are used in Varlink service replies.
///
/// The macro works in both `std` and `no_std` environments.
///
/// # Supported Enum Variants
///
/// The macro supports:
/// - **Unit variants**: Variants without any data
/// - **Named field variants**: Variants with named fields
///
/// Tuple variants are **not** supported, except for one that holds an error of the
/// `org.varlink.service` interface (see [below](#errors-of-orgvarlinkservice)).
///
/// # Attributes
///
/// ## Enum-level attributes
///
/// - `interface` - This mandatory attribute specifies the Varlink interface name (e.g.,
///   "org.varlink.service")
/// - `rename_all = "..."` - Applies a case convention to every variant name
/// - `crate = "path"` - Specifies the crate path to use for zlink types. Defaults to `::zlink`.
///
/// ## Variant-level attributes
///
/// - `rename = "..."` - Specifies a custom name for the variant in the serialized error name
/// - `rename_all = "..."` - Applies a case convention to this variant's fields
/// - `varlink_service` - Marks the variant that holds an error of the `org.varlink.service`
///   interface (see [below](#errors-of-orgvarlinkservice))
///
/// ## Field-level attributes
///
/// - `rename = "..."` - Specifies a custom name for the field in the JSON representation
/// - `borrow` - Enables zero-copy deserialization for types like `Cow<'_, str>`
///
/// # Example
///
/// ```rust
/// use std::borrow::Cow;
/// use zlink::ReplyError;
///
/// #[derive(ReplyError)]
/// #[zlink(interface = "com.example.MyService")]
/// enum ServiceError<'a> {
///     // Unit variant - no parameters
///     NotFound,
///     PermissionDenied,
///
///     // Named field variant - multiple parameters
///     InvalidInput {
///         field: String,
///         reason: String,
///     },
///
///     // Variant with zero-copy deserialization using borrow
///     CustomError {
///         #[zlink(borrow)]
///         message: Cow<'a, str>,
///     },
///
///     // Variant with a renamed error name: serialized as
///     // "com.example.MyService.TimedOut".
///     #[zlink(rename = "TimedOut")]
///     Timeout {
///         #[zlink(rename = "timeoutSeconds")]
///         seconds: u32,
///     },
/// }
///
/// // The macro generates:
/// // - `Serialize` impl that creates properly tagged enum format
/// // - `Deserialize` impl that handles the tagged enum format efficiently
/// ```
///
/// # Serialization Format
///
/// The generated serialization uses a tagged enum format:
///
/// ```json
/// // Unit variant:
/// {"error": "com.example.MyService.NotFound"}
/// // which deserializes from these too, as services send them for errors without parameters:
/// {"error": "com.example.MyService.NotFound", "parameters": null}
/// {"error": "com.example.MyService.NotFound", "parameters": {}}
///
/// // Variant with fields:
/// {
///   "error": "com.example.MyService.InvalidInput",
///   "parameters": {
///     "field": "username",
///     "reason": "too short"
///   }
/// }
/// ```
///
/// # Errors of `org.varlink.service`
///
/// The `org.varlink.service` interface defines generic errors, which the methods of any interface
/// can return, such as `InvalidParameter`, `PermissionDenied` and `ExpectedMore`. An error enum
/// covers them with a variant that holds a `zlink::varlink_service::Error`, marked with
/// `#[zlink(varlink_service)]`, which is sent as the error that it holds:
///
/// ```rust
/// use zlink::{ReplyError, varlink_service};
///
/// #[derive(Debug, ReplyError)]
/// #[zlink(interface = "com.example.MyService")]
/// enum ServiceError {
///     NotFound,
///     #[zlink(varlink_service)]
///     Service(varlink_service::Error<'static>),
/// }
///
/// fn check_name(name: &str) -> Result<(), ServiceError> {
///     if name.is_empty() {
///         let parameter = "name".into();
///         return Err(varlink_service::Error::InvalidParameter { parameter }.into());
///     }
///
///     Ok(())
/// }
///
/// assert_eq!(
///     serde_json::to_string(&check_name("").unwrap_err())?,
///     r#"{"error":"org.varlink.service.InvalidParameter","parameters":{"parameter":"name"}}"#,
/// );
/// # Ok::<_, serde_json::Error>(())
/// ```
///
/// The macro implements `From` for the type of the error, so `into` and `?` convert it into the
/// enum. An enum has at most one such variant, which holds no error of another interface:
///
/// ```rust,compile_fail,E0308
/// use zlink::ReplyError;
///
/// #[derive(Debug, ReplyError)]
/// #[zlink(interface = "com.example.OtherService")]
/// enum OtherError {
///     NotFound,
/// }
///
/// #[derive(Debug, ReplyError)]
/// #[zlink(interface = "com.example.MyService")]
/// enum ServiceError {
///     // error: expected `Error<'_>`, found `OtherError`
///     #[zlink(varlink_service)]
///     Other(OtherError),
/// }
/// ```
///
/// Only a service needs the variant: a client receives the errors of `org.varlink.service` as
/// `zlink::Error::VarlinkService`, whatever the error type of the method, so the enum never
/// deserializes from them.
#[proc_macro_derive(ReplyError, attributes(zlink))]
pub fn derive_reply_error(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    reply_error::derive_reply_error(input)
}

/// Implements `Interface` for the type of an `impl` block: one Varlink interface of a service.
///
/// **Requires the `service` feature to be enabled.** The `service` feature automatically enables
/// the `introspection` feature, allowing the macro to generate interface descriptions.
///
/// A Varlink service is made up of interfaces, and is written in two parts:
///
/// * Each interface is a type, whose `impl` block this attribute macro is applied to. The methods
///   of the block are the methods of the interface, and the macro implements the
///   `zlink::service::Interface` trait for the type, which handles the calls to them.
/// * The service is a struct whose fields are the interfaces, and which derives
///   [`Service`](derive@Service). The derived `Service` implementation hands each call over to the
///   interface it is for, and implements the standard `org.varlink.service` interface for all of
///   them. The struct also gives the metadata of the service (vendor, product, version and URL),
///   and can keep a state that the interfaces share (see [Shared State](#shared-state)).
///
/// A service of a single interface is a struct with a single field:
///
/// ```rust
/// use serde::Serialize;
/// use zlink::{introspect, test_utils::mock_socket::MockSocket};
///
/// #[derive(Debug, Serialize, introspect::Type)]
/// struct Greeting {
///     greeting: String,
/// }
///
/// struct Greeter;
///
/// #[zlink::interface("org.example.greeter")]
/// impl Greeter {
///     async fn greet(&self, name: &str) -> Greeting {
///         Greeting { greeting: format!("Hello {name}!") }
///     }
/// }
///
/// #[derive(zlink::Service)]
/// #[zlink(vendor = "Example", product = "Greeter", version = "1.0")]
/// struct GreeterService(Greeter);
///
/// // The service is what a server serves, e.g. `Server::new(listener, GreeterService(Greeter))`.
/// fn is_service<S>(_: &S)
/// where
///     S: zlink::Service<MockSocket>,
/// {
/// }
/// is_service(&GreeterService(Greeter));
/// ```
///
/// # Automatic Introspection Support
///
/// The service that an interface is part of automatically handles the `org.varlink.service`
/// interface:
///
/// - **`GetInfo`**: Returns the metadata of the service and a list of all its interfaces.
/// - **`GetInterfaceDescription`**: Returns the IDL description of any of its interfaces, which
///   this macro generates at compile time from the method signatures and types.
/// - **Unknown methods**: Return a `MethodNotFound` error naming the method, or an
///   `InterfaceNotFound` error naming its interface, if the service has no such interface.
/// - **Unknown interfaces** (in `GetInterfaceDescription`): Return an `InterfaceNotFound` error.
/// - **Invalid parameters**: Calls that pass a parameter that the method doesn't have, or a value
///   that doesn't fit one that it has, or that leave out one that it needs, get an
///   `InvalidParameter` error naming the parameter.
/// - **Protocol upgrades**: Calls asking for their connection to be upgraded to another protocol
///   (the `upgrade` flag) get an `InvalidParameter` error naming `upgrade`, unless they are to a
///   method marked with `#[zlink(upgrade)]`. Calls to those that don't ask for an upgrade get an
///   `ExpectedUpgrade` error (see [Protocol Upgrades](#protocol-upgrades)).
///
/// # Supported Attributes
///
/// ## On the impl block:
///
/// * The name of the interface (required), e.g. `#[interface("org.example.bank")]`. It can also be
///   given by key, as `interface = "org.example.bank"`. All the methods of the block belong to it:
///   a block implements one interface, and a service of several interfaces has a type, and a block,
///   for each.
/// * `types = [Type1, Type2, ...]` - Custom types to include in the interface description. These
///   types must implement `CustomType` (typically via `#[derive(CustomType)]`). Write a type the
///   same way in all the lists and as the type of a reply: `Book` and `self::Book` count as two
///   types.
/// * `crate = "path"` - Specifies the crate path to use for zlink types. Defaults to `::zlink`.
///
/// The metadata of the service goes on the struct that derives [`Service`](derive@Service), as
/// `#[zlink(vendor = .., product = .., version = .., url = ..)]`.
///
/// ## On methods:
///
/// * `#[zlink(rename = "MethodName")]` - Custom Varlink method name.
/// * `#[zlink(types = [Type1, ...])]` - Custom types to include in the interface description, as
///   `types` on the impl block does.
/// * `#[zlink(more)]` - Mark a method that can send multiple replies. See [Streaming
///   Methods](#streaming-methods).
/// * `#[zlink(return_fds)]` - Mark a method that returns file descriptors along with its reply. See
///   [File Descriptors](#file-descriptors).
/// * `#[zlink(upgrade)]` - Mark a method that upgrades its connection to another protocol. The
///   method returns the state that takes the upgraded connection over along with its reply. See
///   [Protocol Upgrades](#protocol-upgrades).
///
/// ## On parameters:
///
/// * `#[zlink(rename = "paramName")]` - Custom serialized parameter name. **Required** for
///   parameter names starting with `_` (the Rust convention for unused parameters), since such
///   names are not valid in the Varlink IDL.
/// * `#[zlink(fds)]` - Mark this parameter, of type `Vec<OwnedFd>`, or `[OwnedFd; N]` for exactly
///   `N`, to receive the file descriptors sent along with the call. See [File
///   Descriptors](#file-descriptors).
/// * `#[zlink(fd_index)]` - Mark this parameter, of a method that takes an array of file
///   descriptors, as one that references them by their index. See [File
///   Descriptors](#file-descriptors).
/// * `#[zlink(peer_info)]` - Mark this parameter, of type `PeerInfo<'_, Sock>`, to receive what is
///   known of the peer that made the call, such as its credentials. See [Peer Info
///   Parameter](#peer-info-parameter). **Requires an explicit generic socket type parameter**
///   (e.g., `impl<Sock> MyInterface`).
/// * `#[zlink(state)]` - Mark this parameter, of type `&T` or `&mut T`, to borrow the state that
///   the interfaces of the service share. See [Shared State](#shared-state).
///
/// # Compile-time Type Checking
///
/// The macro verifies at compile time that any custom type referenced in a method's input *or*
/// output parameters is declared in `types = [...]`. If you forget to list a type, you'll get
/// a compile error:
///
/// ```rust,compile_fail
/// use serde::{Deserialize, Serialize};
/// use zlink::{interface, introspect::CustomType};
///
/// #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, CustomType)]
/// struct Book { title: String }
///
/// #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, CustomType)]
/// struct BookList { books: Vec<Book> }
///
/// struct Library;
///
/// // Missing `BookList` in `types = [...]` even though it's returned by `list_books`.
/// #[interface("org.example.library", types = [Book])]
/// impl Library {
///     async fn list_books(&self) -> BookList {
///         BookList { books: vec![] }
///     }
/// }
/// ```
///
/// The same goes for custom types inside other types, such as a listed one:
///
/// ```rust,compile_fail,E0080
/// use serde::{Deserialize, Serialize};
/// use zlink::{interface, introspect::CustomType};
///
/// #[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
/// struct Book { title: String }
///
/// #[derive(Debug, Clone, Serialize, Deserialize, CustomType)]
/// struct Shelf { books: Vec<Book> }
///
/// struct Library;
///
/// // Missing `Book` in `types = [...]` even though `Shelf` holds some.
/// #[interface("org.example.library", types = [Shelf])]
/// impl Library {
///     async fn add(&self, shelf: Shelf) {}
/// }
/// ```
///
/// And for those that the errors of the interface reference:
///
/// ```rust,compile_fail,E0080
/// use serde::{Deserialize, Serialize};
/// use zlink::{ReplyError, interface, introspect};
///
/// #[derive(Debug, Serialize, Deserialize, introspect::CustomType)]
/// struct Loan { borrower: String }
///
/// #[derive(Debug, ReplyError, introspect::ReplyError)]
/// #[zlink(interface = "org.example.library")]
/// enum LibraryError {
///     AlreadyLent { loan: Loan },
/// }
///
/// struct Library;
///
/// // Missing `types = [Loan]` even though `AlreadyLent` holds one.
/// #[interface("org.example.library")]
/// impl Library {
///     async fn lend(&self, title: String) -> Result<(), LibraryError> {
///         Ok(())
///     }
/// }
/// ```
///
/// The types, methods and errors of an interface share one namespace, so it's also a compile error
/// if two of them have the same name, such as a method and the custom type that it returns:
///
/// ```rust,compile_fail,E0080
/// use serde::{Deserialize, Serialize};
/// use zlink::{interface, introspect::CustomType};
///
/// #[derive(Debug, Serialize, Deserialize, CustomType)]
/// struct Count { count: u64 }
///
/// struct Counter;
///
/// #[interface("org.example.counter", types = [Count])]
/// impl Counter {
///     async fn count(&self) -> Count {
///         Count { count: 1 }
///     }
/// }
/// ```
///
/// Rename one of them with `#[zlink(rename = "...")]`. If the type is only used for replies, you
/// can also derive `introspect::Type` for it, rather than `introspect::CustomType`, and not list
/// it.
///
/// Similarly, parameter names starting with `_` are rejected because they are not valid in the
/// Varlink IDL. Specify the wire name explicitly with `#[zlink(rename = "...")]`.
///
/// # Generated Code
///
/// The macro generates an `impl<Sock: Socket, State> Interface<Sock, State> for YourType`, whose
/// `handle` method calls the method that a call is for, along with the hidden types that the calls
/// and replies are (de)serialized through. If there are [upgrade methods](#protocol-upgrades), the
/// impl sets `Interface::Upgrade` to the type of the state that they return, and requires it to
/// implement `TakeOver<Sock>`, which it can do for only some sockets.
///
/// The methods remain regular methods of the type, which can be called directly, except for those
/// with a [peer info parameter](#peer-info-parameter) (see there).
///
/// # Shared State
///
/// The interfaces of a service are separate values, so the methods of one can't reach the data of
/// another. The data that they share is kept by the struct that derives
/// [`Service`](derive@Service), in a field marked with `#[zlink(state)]`, and lent to the interface
/// that handles a call. A method borrows it through a parameter marked with `#[zlink(state)]`, of
/// type `&T` or `&mut T`, where `T` is the type of the state. Like the peer info, the state isn't a
/// parameter of the method on the wire, nor in the interface description. A method has at most
/// one state parameter, and all the state parameters of a block borrow the same type of state.
///
/// A block with state parameters implements `Interface` for its type of state only. A block without
/// any implements `Interface` for every type of state, so that its type fits into any service.
///
/// ```rust
/// use serde::Serialize;
/// use zlink::{connection::Socket, interface, introspect, service::Interface};
///
/// #[derive(Debug, Serialize, introspect::Type)]
/// struct Count {
///     count: u64,
/// }
///
/// /// The interface that counts, whose count is shared by the interfaces of the service.
/// struct Counter;
///
/// #[interface("org.example.counter")]
/// impl Counter {
///     async fn increment(&self, by: u64, #[zlink(state)] count: &mut u64) -> Count {
///         *count += by;
///
///         Count { count: *count }
///     }
/// }
///
/// /// The interface that greets, which shares nothing.
/// struct Greeter;
///
/// #[interface("org.example.greeter")]
/// impl Greeter {
///     async fn greet(&self) {}
/// }
///
/// /// The service, which keeps the count.
/// #[derive(zlink::Service)]
/// struct CountingGreeter {
///     #[zlink(state)]
///     count: u64,
///     counter: Counter,
///     greeter: Greeter,
/// }
///
/// // Both are interfaces of a service whose state is a `u64`.
/// fn interfaces_of_counting_service<Sock>()
/// where
///     Sock: Socket,
///     Counter: Interface<Sock, u64>,
///     Greeter: Interface<Sock, u64>,
/// {
/// }
/// # interfaces_of_counting_service::<zlink::test_utils::mock_socket::MockSocket>();
/// ```
///
/// # Error Handling
///
/// Methods can return `Result<T, E>` with any error type `E` that implements `Serialize`, `Debug`
/// and `zlink::introspect::ReplyError`. Different methods can use different error types, which the
/// generated code combines, and the description of the interface lists the errors of all of them.
///
/// The errors of a type are sent under the name of the interface that it declares through
/// `#[zlink(interface = "...")]`, so the description leaves out those of a type that declares
/// another interface.
///
/// The errors of an interface have unique names, so if several types define an error of the same
/// name, it needs the same parameters in all of them, in the same order. Otherwise, rename it in
/// one of them, or you'll get a compile error:
///
/// ```rust,compile_fail,E0080
/// use zlink::{ReplyError, interface, introspect};
///
/// #[derive(Debug, ReplyError, introspect::ReplyError)]
/// #[zlink(interface = "org.example.library")]
/// enum LendError {
///     NotFound { title: String },
/// }
///
/// #[derive(Debug, ReplyError, introspect::ReplyError)]
/// #[zlink(interface = "org.example.library")]
/// enum GiveBackError {
///     // Without the `title` that `LendError::NotFound` has.
///     NotFound,
/// }
///
/// struct Library;
///
/// #[interface("org.example.library")]
/// impl Library {
///     async fn lend(&self, title: String) -> Result<(), LendError> {
///         Ok(())
///     }
///
///     async fn give_back(&self, title: String) -> Result<(), GiveBackError> {
///         Ok(())
///     }
/// }
/// ```
///
/// A method can also return the generic errors of the `org.varlink.service` interface, such as
/// `PermissionDenied`, through a variant of its error type that is marked with
/// `#[zlink(varlink_service)]` (see
/// [`ReplyError`](derive@ReplyError#errors-of-orgvarlinkservice)). The description leaves that
/// variant out.
///
/// When a method returns `Err(e)`, the call gets an error reply with `e`, and when it returns
/// `Ok(v)`, a reply with `v`, or the upgrade of its connection for an
/// [upgrade method](#protocol-upgrades).
///
/// Methods can also return plain values (not wrapped in Result) - these are always treated as
/// successful responses.
///
/// # Custom Socket Bounds
///
/// By default, the generated `Interface` impl uses a generic socket parameter with just the
/// `Socket` bound. If you need additional bounds (e.g., for peer credential checking), you can
/// provide your own generics on the impl block:
///
/// ```rust
/// use zlink::{connection::socket::FetchPeerCredentials, interface, introspect};
///
/// struct MyInterface;
///
/// #[derive(Debug, Clone, PartialEq, zlink::ReplyError, introspect::ReplyError)]
/// #[zlink(interface = "org.example.service")]
/// enum MyError {
///     ServiceError,
/// }
///
/// #[interface("org.example.service")]
/// impl<Sock> MyInterface
/// where
///     Sock::ReadHalf: FetchPeerCredentials,
/// {
///     async fn get_status(&self) -> Result<(), MyError> {
///         Ok(())
///     }
/// }
///
/// // The service is one only for the sockets that the interface is one for.
/// #[derive(zlink::Service)]
/// struct MyService(MyInterface);
/// ```
///
/// The first type parameter is used as the socket type for the generated `Interface` impl. The
/// `Socket` bound is automatically added, so you only need to specify additional bounds.
///
/// # Peer Info Parameter
///
/// Methods can learn about the peer that made the call, such as its credentials, through a
/// `#[zlink(peer_info)]` parameter. It's a `PeerInfo` rather than the connection, as the server
/// reads and writes the messages of the connection: a method can't read or write any while it
/// handles a call. A method that fetches the credentials of the peer declares the parameter `mut`,
/// since `PeerInfo::credentials` keeps them for the next call on the connection.
///
/// ```rust
/// use zlink::{
///     connection::{PeerInfo, socket::FetchPeerCredentials},
///     interface, introspect,
/// };
///
/// struct MyInterface;
///
/// #[derive(Debug, Clone, PartialEq, zlink::ReplyError, introspect::ReplyError)]
/// #[zlink(interface = "org.example.service")]
/// enum MyError {
///     ServiceError,
/// }
///
/// #[interface("org.example.service")]
/// impl<Sock> MyInterface
/// where
///     Sock::ReadHalf: FetchPeerCredentials,
/// {
///     async fn check_credentials(
///         &self,
///         #[zlink(peer_info)] mut peer_info: PeerInfo<'_, Sock>,
///     ) -> Result<(), MyError> {
///         let _creds = peer_info.credentials().await;
///         Ok(())
///     }
/// }
/// ```
///
/// Methods with a peer info parameter are only callable through the `Interface` trait, and the
/// `Service` that the interface is part of (not directly on the type), since they require the
/// socket type to be known.
///
/// # File Descriptors
///
/// A method receives the file descriptors that a call comes with through a parameter marked with
/// `#[zlink(fds)]`, of type `Vec<OwnedFd>`, or `[OwnedFd; N]` for a method that takes exactly `N`,
/// which isn't a parameter of the method on the wire. A method marked with `#[zlink(return_fds)]`
/// returns the file descriptors to send along with its reply, as `(Reply, FDs)`, where `Reply` can
/// also be a `Result`, and `FDs` any collection (`IntoIterator`) of things that convert into
/// `zlink::Fd`. So the file descriptors can be owned (`Vec<OwnedFd>`), shared (`Vec<Arc<File>>`),
/// or borrowed (`[BorrowedFd<'_>; 1]`) from the interface or the [state](#shared-state) of the
/// service, which keeps them open:
///
/// ```rust
/// use serde::Serialize;
/// use std::{
///     fs::File,
///     io::IsTerminal,
///     os::fd::{AsFd, BorrowedFd, OwnedFd},
/// };
/// use zlink::{interface, introspect};
///
/// #[derive(Debug, Serialize, introspect::Type)]
/// struct Opened {
///     count: u32,
/// }
///
/// struct Files {
///     log: File,
/// }
///
/// #[interface("org.example.files")]
/// impl Files {
///     /// The log, which stays open.
///     #[zlink(return_fds)]
///     async fn log(&self) -> (Opened, [BorrowedFd<'_>; 1]) {
///         (Opened { count: 1 }, [self.log.as_fd()])
///     }
///
///     /// Opens a file for each of the paths, in their order.
///     #[zlink(return_fds)]
///     async fn open(&self, paths: Vec<String>) -> (Opened, Vec<OwnedFd>) {
///         let fds: Vec<OwnedFd> = paths
///             .iter()
///             .filter_map(|path| File::open(path).ok().map(OwnedFd::from))
///             .collect();
///
///         (Opened { count: fds.len() as u32 }, fds)
///     }
///
///     /// The number of file descriptors sent along with the call.
///     async fn count(&self, #[zlink(fds)] fds: Vec<OwnedFd>) -> Opened {
///         Opened { count: fds.len() as u32 }
///     }
///
///     /// The number of terminals among the files that `input` and `output` reference, by their
///     /// index among the file descriptors of the call, which comes with exactly two.
///     async fn count_terminals(
///         &self,
///         #[zlink(fd_index)] input: u32,
///         #[zlink(fd_index)] output: u32,
///         #[zlink(fds)] fds: [OwnedFd; 2],
///     ) -> Opened {
///         let terminals = [input, output]
///             .into_iter()
///             .filter_map(|index| fds.get(index as usize))
///             .filter(|fd| fd.is_terminal())
///             .count();
///
///         Opened { count: terminals as u32 }
///     }
/// }
/// ```
///
/// As the Varlink specification has it, a service receives file descriptors only if one of its
/// interfaces has a method that takes them (see `Service::RECEIVES_FDS`): the server of any other
/// service has its connections read without them, and their sockets refuse them where the kernel
/// can. The parameters of a call reference the file descriptors that it comes with by their index
/// among them, as the specification has it. A method that takes an array of file descriptors is
/// called only with as many as the array holds: a call that comes with more or fewer gets the
/// `org.varlink.service.InvalidParameter` error, as the specification recommends, and the method
/// isn't called. The file descriptors aren't a parameter on the wire, so the error names one that
/// references them by their index, marked with `#[zlink(fd_index)]`, as it's named on the wire: the
/// first, if several are. A method that takes an array has to mark one, and only such a method can.
/// Only the number of file descriptors is checked: the method still has to check that each index
/// that it's called with is within the array, as `count_terminals` does with `get`.
///
/// When a method takes a `Vec`, only the method knows how many file descriptors to expect. zlink
/// can't check their number then, so the method can't mark a parameter with `#[zlink(fd_index)]`:
///
/// ```rust,compile_fail,E0277
/// use std::os::fd::OwnedFd;
///
/// struct Files;
///
/// #[zlink::interface("org.example.files")]
/// impl Files {
///     // error: `Vec<OwnedFd>` isn't an array of file descriptors
///     async fn close(&self, #[zlink(fd_index)] file: u32, #[zlink(fds)] fds: Vec<OwnedFd>) {}
/// }
/// ```
///
/// Instead, the method checks their number itself, and returns `InvalidParameter` if it's wrong,
/// through its error type (see [above](#error-handling)):
///
/// ```rust
/// use std::os::fd::OwnedFd;
/// use zlink::{ReplyError, introspect, varlink_service};
///
/// #[derive(Debug, ReplyError, introspect::ReplyError)]
/// #[zlink(interface = "org.example.files")]
/// enum FilesError {
///     // Any errors of the interface itself that the method returns go here too.
///     #[zlink(varlink_service)]
///     Service(varlink_service::Error<'static>),
/// }
///
/// struct Files;
///
/// #[zlink::interface("org.example.files")]
/// impl Files {
///     /// Closes `files`, each given as its index among the file descriptors of the call.
///     async fn close(
///         &self,
///         files: Vec<u32>,
///         #[zlink(fds)] fds: Vec<OwnedFd>,
///     ) -> Result<(), FilesError> {
///         if fds.len() != files.len() || files.iter().any(|&index| index as usize >= fds.len()) {
///             let parameter = "files".into();
///             return Err(varlink_service::Error::InvalidParameter { parameter }.into());
///         }
///
///         Ok(())
///     }
/// }
/// ```
///
/// # Streaming Methods
///
/// Methods that send multiple replies (the Varlink `more` flag) are marked with `#[zlink(more)]`.
/// Such a method must:
///
/// - Take `more: bool` as the first parameter after `self`. This receives the value of the call's
///   `more` flag, allowing the method to behave differently when the client only wants a single
///   reply.
/// - Return `impl Stream<Item = Reply<T>>` (or `impl Stream<Item = (Reply<T>, FDs)>` when combined
///   with `#[zlink(return_fds)]`, where the file descriptors can't be borrowed, since the stream
///   outlives `&self`, but can be shared). A concrete stream type is also accepted; in that case
///   the macro infers `Reply<T>` from the type's first generic parameter.
/// - Set `Reply::set_continues(Some(true))` on every intermediate item and `Some(false)` on the
///   final one so that the client knows when the stream ends.
///
/// The server sends the items of the stream up to the final one, and drops the stream then. A
/// call that didn't set `more` gets the first item alone, without `continues`, and a `oneway` call
/// gets none. A stream that ends before its final item leaves the client waiting for it, so the
/// server closes the connection then.
///
/// Like systemd does, the interface description marks such a method with a
/// `[Supports 'more' flag]` comment right before it.
///
/// ## Returning Method Errors From Streams
///
/// Streaming methods can also opt in to emitting Varlink error replies as stream items. To do so,
/// return a stream whose item is `Result<Reply<T>, E>` (or `(Result<Reply<T>, E>, FDs)` for
/// `#[zlink(return_fds)]`). When the stream yields `Err(e)`, the server sends an error reply
/// to the client. The error type `E` must implement `serde::Serialize`, `Debug` and
/// `zlink::introspect::ReplyError`, just like for non-streaming methods, and (because the stream
/// outlives `&self`) cannot borrow from the interface. Different streaming methods may use
/// different error types; the macro combines them into a single type,
/// `Interface::ReplyStreamError`.
///
/// An error reply is final, as the Varlink specification has it: the server sends no item of the
/// stream after it.
///
/// ## Example
///
/// ```rust
/// use futures_util::Stream;
/// use serde::{Deserialize, Serialize};
/// use zlink::{interface, introspect::Type, Reply};
///
/// #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Type)]
/// struct Tick {
///     value: u32,
/// }
///
/// struct Counter;
///
/// #[interface("org.example.counter")]
/// impl Counter {
///     // Streams `Tick` values from 1 to `to`. If the caller did not set the `more` flag, only a
///     // single tick is emitted.
///     #[zlink(more)]
///     async fn count(
///         &self,
///         more: bool,
///         to: u32,
///     ) -> impl Stream<Item = Reply<Tick>> + Unpin {
///         let to = if more { to.max(1) } else { 1 };
///         futures_util::stream::iter((1..=to).map(move |value| {
///             Reply::new(Some(Tick { value })).set_continues(Some(value < to))
///         }))
///     }
/// }
/// ```
///
/// ## Streaming With Errors
///
/// ```rust
/// use futures_util::Stream;
/// use serde::{Deserialize, Serialize};
/// use zlink::{interface, introspect, Reply};
///
/// #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, introspect::Type)]
/// struct Tick { value: u32 }
///
/// #[derive(Debug, Clone, PartialEq, zlink::ReplyError, introspect::ReplyError)]
/// #[zlink(interface = "org.example.counter")]
/// enum CountError {
///     AtZero,
/// }
///
/// struct Counter;
///
/// #[interface("org.example.counter")]
/// impl Counter {
///     #[zlink(more)]
///     async fn count(
///         &self,
///         _more: bool,
///         to: u32,
///     ) -> impl Stream<Item = Result<Reply<Tick>, CountError>> + Unpin {
///         if to == 0 {
///             return futures_util::stream::iter(vec![Err(CountError::AtZero)]);
///         }
///         let last = to;
///         let items: Vec<Result<Reply<Tick>, CountError>> = (1..=to)
///             .map(move |value| {
///                 Ok(Reply::new(Some(Tick { value })).set_continues(Some(value < last)))
///             })
///             .collect();
///         futures_util::stream::iter(items)
///     }
/// }
/// ```
///
/// # Protocol Upgrades
///
/// A call can ask for its connection to be upgraded to another protocol (the Varlink `upgrade`
/// flag), typically a binary one to transfer large amounts of data or to pass file descriptors.
/// The service confirms the upgrade by replying with a single successful reply, after which the
/// connection doesn't speak Varlink anymore: the server stops serving it and hands its socket over
/// to the new protocol. An error reply refuses the upgrade and the connection remains a Varlink
/// one.
///
/// Methods that upgrade their connections are marked with `#[zlink(upgrade)]`. Such a method
/// returns its reply (which can be `()`) along with the state that takes the upgraded connection
/// over, as `(Reply, State)` or `Result<(Reply, State), Error>`, where `State` implements
/// `TakeOver<Sock>`. Only the reply is part of the interface description. Upgrade methods are
/// otherwise like regular ones, and they don't need an explicit generic socket type parameter
/// unless they have a [peer info parameter](#peer-info-parameter). They can't be combined with
/// `#[zlink(more)]` since a single reply confirms an upgrade, nor with `#[zlink(return_fds)]`: pass
/// file descriptors over the upgraded connection instead.
///
/// Calls to an upgrade method that don't ask for an upgrade get an `ExpectedUpgrade` error, without
/// the method being called. One-way calls to it aren't served either, since they can't get the
/// reply confirming the upgrade. Calls to any other method (including those of
/// `org.varlink.service`) that do ask for an upgrade get an `InvalidParameter` error naming
/// `upgrade`. Like systemd does, the interface description marks an upgrade method with a
/// `[Requires 'upgrade' flag]` comment right before it.
///
/// Once the reply is sent, the server calls `TakeOver::take_over` on the state, so each protocol
/// takes its connections over in its own way:
///
/// * The state carries what the new protocol needs from the call (e.g. its parameters), which the
///   method moves into it.
/// * `take_over` takes the socket of the upgraded connection, an `Upgraded<Sock>`, and returns the
///   future that speaks the new protocol over it. The server polls the future along with its other
///   connections until it completes, so it doesn't need a task of its own. The future can't borrow
///   the service, which the server keeps calling into.
/// * An `Upgraded<Sock>` is a `Socket`, so `split` gives the halves to read from and write to. The
///   client doesn't have to wait for the reply before it starts talking the new protocol, so the
///   read half first returns the data that the client sent after the call, if the server has read
///   any of it already. If the upgrade is refused instead, such data breaks the Varlink connection.
/// * The future is `Send` whenever the state and the futures of the socket are, so a server with
///   upgrade methods can be `Send` (see the caveats of `Server::run` for why it can't be yet).
/// * All the upgrade methods of an interface return the same type of state. To upgrade to several
///   protocols, they can share one state type, e.g. an enum whose `take_over` matches on itself.
/// * The state can't refuse the upgrade, since the reply that confirms it is sent before the state
///   takes the connection over. Do the checks that the upgrade depends on, e.g. of the credentials
///   of the peer, in the upgrade method instead, using a `#[zlink(peer_info)]` parameter, and
///   return an error to refuse the upgrade.
/// * The socket of the upgraded connection refuses file descriptors where the kernel can, unless
///   the service receives them. A protocol that takes them has it pass them first, through
///   `set_pass_fds` on its read half (see the documentation of `TakeOver`).
///
/// ```rust
/// use serde::Serialize;
/// use std::{collections::HashMap, os::fd::OwnedFd};
/// use zlink::{
///     connection::socket::{Socket, WriteHalf},
///     interface, introspect,
///     service::{TakeOver, Upgraded},
/// };
///
/// #[derive(Debug, Serialize, introspect::Type)]
/// struct Download {
///     size: u64,
/// }
///
/// #[derive(Debug, zlink::ReplyError, introspect::ReplyError)]
/// #[zlink(interface = "org.example.blobs")]
/// enum BlobError {
///     NotFound,
/// }
///
/// struct Blobs {
///     blobs: HashMap<String, Vec<u8>>,
/// }
///
/// #[interface("org.example.blobs")]
/// impl Blobs {
///     /// Replies with the size of the blob, which is then sent over the upgraded connection.
///     #[zlink(upgrade)]
///     async fn download(&self, name: String) -> Result<(Download, SendBlob), BlobError> {
///         // The error reply refuses the upgrade.
///         let blob = self.blobs.get(&name).ok_or(BlobError::NotFound)?.clone();
///
///         Ok((Download { size: blob.len() as u64 }, SendBlob(blob)))
///     }
/// }
///
/// // The state that takes the upgraded connection over, for any type of socket.
/// struct SendBlob(Vec<u8>);
///
/// impl<Sock> TakeOver<Sock> for SendBlob
/// where
///     Sock: Socket,
/// {
///     async fn take_over(self, socket: Upgraded<Sock>) {
///         let (_read, mut write) = socket.split();
///         let fds = &[] as &[OwnedFd];
///         let _ = write
///             .write_all(&self.0, fds, #[cfg(target_os = "linux")] None)
///             .await;
///     }
/// }
///
/// // The service, which upgrades the connections that its interface does.
/// #[derive(zlink::Service)]
/// struct BlobService(Blobs);
/// ```
///
/// # Example
///
/// ```rust
/// use zlink::{
///     interface,
///     introspect::{self, Type},
///     zruntime::unix::{bind, connect},
///     Server,
/// };
/// use serde::{Deserialize, Serialize};
///
/// // Response type for balance operations.
/// #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Type)]
/// struct Balance {
///     amount: i64,
/// }
///
/// // Error type - must derive zlink::ReplyError for proper serialization.
/// #[derive(Debug, Clone, PartialEq, zlink::ReplyError, introspect::ReplyError)]
/// #[zlink(interface = "org.example.bank")]
/// enum BankError {
///     InsufficientFunds { available: i64, requested: i64 },
///     InvalidAmount { amount: i64 },
///     AccountLocked,
/// }
///
/// struct BankAccount {
///     balance: i64,
///     locked: bool,
/// }
///
/// impl BankAccount {
///     fn new(initial_balance: i64) -> Self {
///         Self { balance: initial_balance, locked: false }
///     }
/// }
///
/// // Interface implementation with error handling.
/// #[interface("org.example.bank")]
/// impl BankAccount {
///     // Method that returns a plain value (not Result) - always succeeds.
///     async fn get_balance(&self) -> Balance {
///         Balance { amount: self.balance }
///     }
///
///     // Method that can fail - returns Result<Balance, BankError>.
///     async fn deposit(&mut self, amount: i64) -> Result<Balance, BankError> {
///         if self.locked {
///             return Err(BankError::AccountLocked);
///         }
///         if amount <= 0 {
///             return Err(BankError::InvalidAmount { amount });
///         }
///         self.balance += amount;
///         Ok(Balance { amount: self.balance })
///     }
///
///     async fn withdraw(&mut self, amount: i64) -> Result<Balance, BankError> {
///         if self.locked {
///             return Err(BankError::AccountLocked);
///         }
///         if amount <= 0 {
///             return Err(BankError::InvalidAmount { amount });
///         }
///         if amount > self.balance {
///             return Err(BankError::InsufficientFunds {
///                 available: self.balance,
///                 requested: amount,
///             });
///         }
///         self.balance -= amount;
///         Ok(Balance { amount: self.balance })
///     }
///
///     // Method returning Result<(), E> - void success, can fail.
///     async fn lock_account(&mut self) -> Result<(), BankError> {
///         if self.locked {
///             return Err(BankError::AccountLocked);
///         }
///         self.locked = true;
///         Ok(())
///     }
/// }
///
/// // The service, of which the bank account is the only interface.
/// #[derive(zlink::Service)]
/// struct Bank {
///     account: BankAccount,
/// }
///
/// // Client-side proxy definition.
/// #[zlink::proxy("org.example.bank")]
/// trait BankProxy {
///     async fn get_balance(&mut self) -> zlink::Result<Result<Balance, BankError>>;
///     async fn deposit(&mut self, amount: i64) -> zlink::Result<Result<Balance, BankError>>;
///     async fn withdraw(&mut self, amount: i64) -> zlink::Result<Result<Balance, BankError>>;
///     async fn lock_account(&mut self) -> zlink::Result<Result<(), BankError>>;
/// }
///
/// # zlink::zruntime::block_on(async {
/// // Server setup.
/// let dir = tempfile::tempdir()?;
/// let socket_path = dir.path().join("interface-example.sock");
/// let listener = bind(&socket_path)?;
/// let service = Bank { account: BankAccount::new(1000) };
/// let server = Server::new(listener, service);
///
/// // Run server and client concurrently.
/// tokio::select! {
///     res = server.run() => res?,
///     res = async {
///         let mut conn = connect(&socket_path).await?;
///
///         // Check initial balance.
///         let balance = conn.get_balance().await?.unwrap();
///         assert_eq!(balance.amount, 1000);
///
///         // Successful deposit.
///         let balance = conn.deposit(500).await?.unwrap();
///         assert_eq!(balance.amount, 1500);
///
///         // Successful withdrawal.
///         let balance = conn.withdraw(200).await?.unwrap();
///         assert_eq!(balance.amount, 1300);
///
///         // Error: withdraw more than available.
///         let err = conn.withdraw(5000).await?.unwrap_err();
///         assert_eq!(err, BankError::InsufficientFunds { available: 1300, requested: 5000 });
///
///         // Error: invalid amount.
///         let err = conn.deposit(-100).await?.unwrap_err();
///         assert_eq!(err, BankError::InvalidAmount { amount: -100 });
///
///         // Lock account and verify subsequent operations fail.
///         conn.lock_account().await?.unwrap();
///         let err = conn.withdraw(100).await?.unwrap_err();
///         assert_eq!(err, BankError::AccountLocked);
///
///         Ok::<(), Box<dyn std::error::Error>>(())
///     } => res?,
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Introspection Example
///
/// The service automatically provides introspection via the `org.varlink.service` interface:
///
/// ```rust
/// use zlink::{
///     interface,
///     introspect::{self, CustomType, Type},
///     varlink_service::Proxy,
/// };
/// use serde::{Deserialize, Serialize};
///
/// // Custom type - must derive CustomType to be included in IDL.
/// #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, CustomType)]
/// struct Balance {
///     amount: i64,
/// }
///
/// #[derive(Debug, Clone, PartialEq, zlink::ReplyError, introspect::ReplyError)]
/// #[zlink(interface = "org.example.bank")]
/// enum BankError {
///     InsufficientFunds { available: i64 },
/// }
///
/// struct Bank;
///
/// // Include custom types in the interface for IDL generation.
/// #[interface("org.example.bank", types = [Balance])]
/// impl Bank {
///     async fn get_balance(&self) -> Result<Balance, BankError> {
///         Ok(Balance { amount: 1000 })
///     }
/// }
///
/// // The metadata that `GetInfo` replies with is that of the service.
/// #[derive(zlink::Service)]
/// #[zlink(
///     vendor = "Example Corp",
///     product = "Bank Service",
///     version = env!("CARGO_PKG_VERSION"),
///     url = "https://example.com/bank"
/// )]
/// struct BankService(Bank);
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// # use zlink::test_utils::mock_socket::MockSocket;
/// // GetInfo returns metadata and list of interfaces.
/// # let response = format!(
/// #     r#"{{"parameters":{{"vendor":"Example Corp","product":"Bank Service","version":"{}","url":"https://example.com/bank","interfaces":["org.example.bank","org.varlink.service"]}}}}"#,
/// #     env!("CARGO_PKG_VERSION"),
/// # );
/// # let socket = MockSocket::with_responses(&[&response]);
/// # let mut conn = zlink::Connection::new(socket);
/// let info = conn.get_info().await?.unwrap();
/// assert_eq!(info.vendor, "Example Corp");
/// let interfaces: Vec<&str> = info.interfaces.iter().map(|s| s.as_ref()).collect();
/// assert_eq!(interfaces.as_slice(), ["org.example.bank", "org.varlink.service"]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// # use zlink::test_utils::mock_socket::MockSocket;
/// // GetInterfaceDescription returns the IDL, which can be parsed to verify methods and types.
/// # let responses = [
/// #     r#"{"parameters":{"description":"interface org.example.bank\n\ntype Balance (amount: int)\n\nmethod GetBalance() -> (amount: int)\n\nerror InsufficientFunds (available: int)"}}"#,
/// # ];
/// # let socket = MockSocket::with_responses(&responses);
/// # let mut conn = zlink::Connection::new(socket);
/// let desc = conn
///     .get_interface_description("org.example.bank".try_into()?)
///     .await?
///     .unwrap();
/// let interface = desc.parse()?;
/// assert_eq!(interface.name(), "org.example.bank");
///
/// // Verify methods are present.
/// let method_names: Vec<_> = interface.methods().map(|m| m.name()).collect();
/// assert_eq!(method_names.as_slice(), ["GetBalance"]);
///
/// // Verify custom types are included.
/// let type_names: Vec<_> = interface.custom_types().map(|t| t.name()).collect();
/// assert_eq!(type_names.as_slice(), ["Balance"]);
///
/// // Verify errors are present.
/// let error_names: Vec<_> = interface.errors().map(|e| e.name()).collect();
/// assert_eq!(error_names.as_slice(), ["InsufficientFunds"]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
/// ```
///
/// # Method Name Conversion
///
/// By default, method names are converted from snake_case to PascalCase for the Varlink call.
/// For example, `get_balance` becomes `GetBalance`. Use `#[zlink(rename = "...")]` to override
/// this.
///
/// # Full Method Path
///
/// The full Varlink method path is constructed as `{interface}.{MethodName}`. For example,
/// if the interface is `org.example.bank` and the method is `GetBalance`, the full path
/// will be `org.example.bank.GetBalance`.
#[cfg(feature = "service")]
#[proc_macro_attribute]
pub fn interface(
    attr: proc_macro::TokenStream,
    input: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    service::interface(attr.into(), input.into()).into()
}

/// Implements `Service` for the type of an `impl` block: a whole service, of one or more
/// interfaces.
///
/// **Deprecated**: write each interface of the service as a type of its own, with the
/// [`interface`](macro@interface) attribute macro on its `impl` block, and make those types the
/// fields of a struct that derives [`Service`](derive@Service). The documentation of
/// [`interface`](macro@interface) covers what the methods of a block can be.
///
/// The arguments of the macro are those of [`interface`](macro@interface) (with the interface given
/// by key only, and optional), and the metadata of the service: `vendor`, `product`, `version` and
/// `url`, each an expression. A method can switch to another interface, for itself and the methods
/// after it, with `#[zlink(interface = "...")]`, which can also give the custom types of that
/// interface, as `#[zlink(interface = "...", types = [...])]`. `#[zlink(state)]` parameters aren't
/// supported, since such a service has no state to lend.
///
/// # Migrating
///
/// Until a service is migrated, the deprecation warning of this macro can be silenced with
/// `#![allow(deprecated)]` in the module of the `impl` block, or in an outer one. An
/// `#[allow(deprecated)]` on the `impl` block itself has no effect on the attribute macro above it.
///
/// A service written with this macro:
///
/// ```rust
/// mod before {
///     #![allow(deprecated)]
///
///     struct Bank;
///
///     #[zlink::service(vendor = "Example Corp")]
///     impl Bank {
///         #[zlink(interface = "org.example.accounts")]
///         async fn open(&mut self) {}
///
///         #[zlink(interface = "org.example.loans")]
///         async fn borrow(&mut self, amount: u64) {
///             let _ = amount;
///         }
///     }
/// }
/// ```
///
/// is written with [`interface`](macro@interface) and [`Service`](derive@Service) as:
///
/// ```rust
/// struct Accounts;
///
/// #[zlink::interface("org.example.accounts")]
/// impl Accounts {
///     async fn open(&mut self) {}
/// }
///
/// struct Loans;
///
/// #[zlink::interface("org.example.loans")]
/// impl Loans {
///     async fn borrow(&mut self, amount: u64) {
///         let _ = amount;
///     }
/// }
///
/// #[derive(zlink::Service)]
/// #[zlink(vendor = "Example Corp")]
/// struct Bank {
///     accounts: Accounts,
///     loans: Loans,
/// }
/// ```
///
/// What differs:
///
/// * The metadata of the service (`vendor`, `product`, `version` and `url`) goes on the struct, as
///   `#[zlink(...)]`.
/// * Each interface is a type, and an `impl` block, of its own, where a method of a `service` block
///   switches interfaces with `#[zlink(interface = "...")]`. The data that the methods of several
///   interfaces share goes in a `#[zlink(state)]` field of the struct, which they borrow through
///   `#[zlink(state)]` parameters.
/// * The custom types of an interface are given by `types = [...]` on its
///   [`interface`](macro@interface) attribute, or on its methods.
/// * A call to a method that the service doesn't have gets a `MethodNotFound` error that names the
///   method, or an `InterfaceNotFound` error that names its interface, if the service has no such
///   interface, where a `service` block replies `MethodNotFound` with the name `unknown`.
#[cfg(feature = "service")]
#[deprecated(
    since = "0.9.0",
    note = "use the `interface` attribute macro on the `impl` block of each interface, and derive \
            `Service` for a struct whose fields are the interfaces"
)]
#[proc_macro_attribute]
pub fn service(
    attr: proc_macro::TokenStream,
    input: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    service::service(attr.into(), input.into()).into()
}

/// Derives `Service` for a struct whose fields are the interfaces of the service.
///
/// A service is made up of one or more interfaces, each with a type of its own that implements
/// `Interface` (which the [`interface`](macro@interface) attribute macro does for the type of the
/// `impl` block it is applied to). Make those types the fields of a struct and derive `Service`
/// for it: the derived implementation hands each method call over to the field whose interface the
/// method belongs to, and implements the `org.varlink.service` interface for all of them.
///
/// Both structs with named fields and tuple structs are supported. Enums and unions are not, nor
/// are structs with type, lifetime or const parameters, and a struct needs at least one interface
/// field.
///
/// # Supported Attributes
///
/// On the struct:
///
/// * `#[zlink(vendor = "..", product = "..", version = "..", url = "..")]` - What `GetInfo` replies
///   with. Each takes an expression and is optional, defaulting to an empty string.
/// * `#[zlink(crate = "path")]` - Specifies the crate path to use for zlink types. Defaults to
///   `::zlink`.
///
/// On a field:
///
/// * `#[zlink(state)]` - Marks the field as the state that the interfaces share, instead of an
///   interface. At most one field can be.
///
/// # Shared State
///
/// The interfaces are separate values, so the methods of one can't reach the data of another. To
/// share data, put it in a field marked with `#[zlink(state)]`: the service lends it to the
/// interface that handles a call, which has to implement `Interface<Sock, State>` for the type of
/// the field (an interface that needs no state implements it for any state, so that it fits into
/// any service). Without such a field, the state is `()`.
///
/// # Routing
///
/// A method call goes to the interface that the method's name belongs to, e.g.
/// `org.example.metrics.Get` goes to the field whose interface is `org.example.metrics`, so the
/// interfaces may have methods of the same name. A call to a method of `org.varlink.service` is
/// answered by the service itself, and one to a method that no interface has gets a
/// `MethodNotFound` error naming the method, or an `InterfaceNotFound` error naming its interface,
/// if the service has no such interface.
///
/// A call to a method of an interface with parameters that don't fit it gets an `InvalidParameter`
/// error naming the parameter, rather than being taken for a call to an unknown method.
///
/// As calls are routed by the name of their interface, the interfaces of a service must all differ
/// in name, and none can be `org.varlink.service`. That is checked at compile time, once the
/// service is used with a socket type, so by a build rather than by `cargo check`:
///
/// ```rust,compile_fail,E0080
/// struct Lights;
///
/// #[zlink::interface("org.example.home")]
/// impl Lights {
///     async fn switch(&mut self) {}
/// }
///
/// struct Heating;
///
/// // The name of the interface of `Lights`.
/// #[zlink::interface("org.example.home")]
/// impl Heating {
///     async fn warm(&mut self) {}
/// }
///
/// #[derive(zlink::Service)]
/// struct Home {
///     lights: Lights,
///     heating: Heating,
/// }
///
/// let listener = zlink::zruntime::unix::bind("/tmp/home.sock")?;
/// let home = Home { lights: Lights, heating: Heating };
/// // error: the interfaces of the fields `lights` and `heating` of `Home` have the same name
/// zlink::zruntime::block_on(zlink::Server::new(listener, home).run())?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # File Descriptors
///
/// The service receives the file descriptors that calls come with if one of its interfaces does,
/// such as one with a method that takes them (see `Service::RECEIVES_FDS`). Otherwise, its server
/// has the connections read without them, and their sockets refuse them where the kernel can.
///
/// # Introspection
///
/// `GetInfo` replies with the attributes of the struct, and the names of the interfaces of the
/// fields, in the order of the fields, followed by `org.varlink.service`.
/// `GetInterfaceDescription` replies with the description of the interface that the client asks
/// for, or `InterfaceNotFound` if there's no such interface.
///
/// # Example
///
/// Two interfaces, one of which keeps a count in the state that they share, served together:
///
/// ```rust
/// use serde::{Deserialize, Serialize};
/// use zlink::{
///     Server, interface, introspect,
///     zruntime::unix::{bind, connect},
/// };
///
/// // The interface that counts, in the state that the service lends it.
/// struct Counter;
///
/// #[interface("org.example.counter")]
/// impl Counter {
///     async fn increment(&mut self, #[zlink(state)] count: &mut u64) -> Count {
///         *count += 1;
///
///         Count { count: *count }
///     }
/// }
///
/// // The interface that greets, which needs no state.
/// struct Greeter;
///
/// #[interface("org.example.greeter")]
/// impl Greeter {
///     async fn say_hello(&self, name: &str) -> Greeting {
///         Greeting { greeting: format!("Hello {name}!") }
///     }
/// }
///
/// // The service is the struct that holds the interfaces and their state.
/// #[derive(zlink::Service)]
/// #[zlink(vendor = "Example", product = "Counting greeter", version = "1.0")]
/// struct CountingGreeter {
///     #[zlink(state)]
///     count: u64,
///     counter: Counter,
///     greeter: Greeter,
/// }
///
/// #[derive(Debug, Serialize, Deserialize, introspect::Type)]
/// struct Count {
///     count: u64,
/// }
///
/// #[derive(Debug, Serialize, Deserialize, introspect::Type)]
/// struct Greeting {
///     greeting: String,
/// }
///
/// #[zlink::proxy("org.example.counter")]
/// trait CounterProxy {
///     async fn increment(&mut self) -> zlink::Result<Result<Count, ()>>;
/// }
///
/// #[zlink::proxy("org.example.greeter")]
/// trait GreeterProxy {
///     async fn say_hello(&mut self, name: &str) -> zlink::Result<Result<Greeting, ()>>;
/// }
///
/// # zlink::zruntime::block_on(async {
/// let dir = tempfile::tempdir()?;
/// let socket_path = dir.path().join("derive-service-example.sock");
/// let service = CountingGreeter { count: 0, counter: Counter, greeter: Greeter };
/// let server = Server::new(bind(&socket_path)?, service);
///
/// // Run the server and a client that uses both interfaces on one connection.
/// tokio::select! {
///     res = server.run() => res?,
///     res = async {
///         let mut conn = connect(&socket_path).await?;
///
///         assert_eq!(conn.increment().await?.unwrap().count, 1);
///         assert_eq!(conn.say_hello("zlink").await?.unwrap().greeting, "Hello zlink!");
///         assert_eq!(conn.increment().await?.unwrap().count, 2);
///
///         Ok::<(), Box<dyn std::error::Error>>(())
///     } => res?,
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[cfg(feature = "service")]
#[proc_macro_derive(Service, attributes(zlink))]
pub fn derive_service(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    service_derive::service_derive(input.into()).into()
}
