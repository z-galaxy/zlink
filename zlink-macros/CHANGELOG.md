# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## 0.11.1 - 2026-12-29

No changes since 0.11.0: released alongside zlink 0.11.1, as the two are kept at the same version.

## 0.11.0 - 2026-12-27

### ✨ Added
- Point errors about arguments of proxy methods at the method.
- Let `#[interface]` find the custom types itself. `types = [...]` is now only needed for types that no method uses.
- Have the derive of `introspect::ReplyError` set the new `INTERFACE`.
- Let service methods return `org.varlink.service` errors, through a variant of their error type that holds a `varlink_service::Error`, marked with `#[zlink(varlink_service)]`.
- Let service methods take a fixed number of file descriptors, as an array such as `[OwnedFd; 2]`. Mark at least one parameter that refers to them by index with `#[zlink(fd_index)]`. #395

### 💥 Breaking
- Drop the deprecated `service` attribute macro. Use `interface` and the `Service` derive instead.
- Let `idl::Type::Custom` lead to the definition.
- Make receiving file descriptors opt-in. The macros opt in for the methods that take or return some. #395
- Require `introspect::ReplyError` of every error type of an interface, as its description now lists all errors.

### 📦 Dependencies
- Bump the MSRV to 1.89.

### 📝 Documentation
- Name the methods in the docs of those that extend chains.

### 🐛 Fixed
- Describe types that have a field named `refs`.
- Accept types that `macro_rules` macros pass on in interfaces, and as those of optional parameters in proxies.
- Let service methods take types such as `Cow<'static, str>`.
- Let methods spell an error type in different ways.
- Let methods that take the peer info have mutable parameters.
- Reply without parameters from methods that return `()`.
- Let proxy methods take arguments of any type and name.
- Accept errors that have fields named `map` or `serializer`, or empty braces.
- Accept `Self` in the fields of custom types.
- Accept streaming methods whose reply types share a name.
- Remove the extra space after `#` in interface comments.
- Stop breaking descriptions with multi-line doc comments.
- Stop method-level `types` from replacing interface-level ones. #356
- Stop leaving errors out of interface descriptions.
- Stop listing errors of other interfaces in descriptions.
- Refuse interfaces with duplicate names, or with conflicting definitions of an error or a custom type.
- Refuse unknown and malformed `#[zlink]` attributes on the parameters of interface methods, and ones without arguments on the methods.
- Refuse duplicate `#[zlink]` attributes in the derives.
- Answer invalid and unknown parameters with `InvalidParameter`. #392
- Leave `None` parameters out of chained calls.
- Reply `InterfaceNotFound` for unknown interfaces. #394

### ⚡️ Performance
- Share one call type across proxy methods, so that crates with many of them compile faster.

### 🔥 Removed
- Don't take `#[doc("...")]` for a doc comment.

## 0.10.2 - 2026-12-20

### 📝 Documentation
- Correct the `ReplyError` docs on the JSON it reads.

### 🐛 Fixed
- Accept parameter objects for unit `ReplyError` variants. Without the `zlink` crate, add `#[zlink(crate = "zlink_core")]` to `ReplyError` enums with unit variants.

## 0.10.1 - 2026-12-19

### ✨ Added
- Let proxy methods that cannot fail omit the error type. #408

### 📝 Documentation
- Document that proxy method types must implement `Debug`.

### 🐛 Fixed
- Accept proxy return types that `macro_rules` macros pass on.
- Accept several `zlink` attributes on proxy methods.
- Reject unknown or duplicate keys and non-string `rename` values in a proxy's `zlink` attributes.
- Accept `rename` values that `macro_rules` macros pass on.
- Recognize `()` reply types from `macro_rules` macros.
- Accept `{}` parameters in replies to `()` methods.

## 0.10.0 - 2026-12-10

### ✨ Added
- Make the streams of `more` methods implement `Debug`.

### 💥 Breaking
- Send borrowed and shared FDs along with messages. #373
- Give services a `PeerInfo` rather than the connection.
- Replace `#[zlink(connection)]` parameters of interface methods with `#[zlink(peer_info)]` ones.
- Make `Chain::send` return an `impl Stream`, which can be `Send`. #374

### 📝 Documentation
- Refer to the 0.10 releases.
- Document that `more` methods need owned reply and error types.

### 🐛 Fixed
- Reject `#[zlink(...)]` on parameters not named by an ident.
- Keep the `mut` and types of inlined methods' parameters.

## 0.9.1 - 2026-11-19

### 📦 Dependencies
- Update syn to 3.

## 0.9.0 - 2026-11-13

### ✨ Added
- Add the interface attribute and Service derive macros. #349

### 🗑️ Deprecated
- Deprecate the service attribute macro.

### 📝 Documentation
- Document the byte_stream module. #357
- Document connections over any byte stream.
- Write services as interfaces that a struct holds.
- Drive the examples of the README with zlink::zruntime::block_on.
- Use zlink::zruntime in the example of the service macro.
- Document all three runtime features.
- Document the zruntime runtime support.

## 0.8.0 - 2026-10-29

### ✨ Added
- Mark the flags of service methods in descriptions.
- Support upgrade methods in services.
- Support upgrade methods in proxies.

### 💥 Breaking
- Hand upgraded connections over to services.
- Use InterfaceName in the org.varlink.service API.
- Name fields and enum variants with FieldName.
- Name types, methods and errors with TypeName.
- Name interfaces with InterfaceName.

### ♻️ Changed
- Move the Varlink name grammar out of zlink-idl.

### 📦 Dependencies
- Drop the zlink-idl dependency.
- Depend on zlink-names.

### 📝 Documentation
- List zlink-names among the project's crates.
- Link to the file descriptor passing docs.

### 🐛 Fixed
- Set the `more` flag on the chain calls of streaming methods.
- Don't take unknown error replies for successful ones.
- Refuse protocol upgrade requests in services.
- Accept omitted and empty parameters in service calls.
- Fix validating of field name. #309

### ⚙️ Other
- 🦺 Validate all proxy parameter names.
- 🦺 Validate proxy method names.
- 🦺 Validate the shorthand proxy interface name.
- 🚨 Build attr_mode only with the introspection feature.
- 💸 Add CodSpeed as a sponsor in the README.

### ✅ Testing
- Test how service methods get their parameters.

## 0.7.1 - 2026-09-09

### 🐛 Fixed
- Test interface names with a hyphen. #304
- Change deriving of interface idents to use indices. #315

## 0.7.0 - 2026-07-19

### Added
- ✨ Support skip and flatten in Type/CustomType.
- ✨ Support `rename_all_arguments` on the proxy macro. #170

### Changed
- 🏗️ Make the runtime features additive.
- 🚚 Support renaming ReplyError variants.
- 🎨 Collapse nested ifs into let-chains.

### Dependencies
- ➕ Depend on zlink-idl for name validation.

### Documentation
- 📝 Mention the book in the README.
- 📝 Document the rename attributes.
- 📝 Link to the examples directory instead of duplicating it.
- 📝 Remove obsolete USB transport note and document smol crate.

### Fixed
- 🚑️ Unraw idents in the service macro. #292
- 🚑️ Unraw idents when deriving names. #290
- 🩹 Don't abort attr parsing on valueless keys.

### Other
- 🦺 Validate emitted names against the Varlink grammar. #296
- 💣 Unraw idents in the proxy macro.
- 🚨 Allow non-camel-case variants in ReplyError's helper. #293
- 🏷️ Honor renaming in Type and CustomType derives.

### Testing
- ✅ Use valid Varlink names in the tests and doc examples.

## 0.6.0 - 2026-07-11

### Added
- ✨ Support custom types per interface in introspection.

### Breaking
- 💥 Require rename for underscore-prefixed method params. #278

### Changed
- 🔧 Replace hardcoded /tmp socket paths with tempfile.

### Documentation
- 💡 Fix stale comment about server task in tests.
- 📝 Add doc-comments to BankAccount test service.

### Fixed
- 🐛 Fix introspection to include method & interface doc-comments.

### Other
- 🚨 Fix clippy warnings from latest stable Rust.

### Testing
- ✅ Add test for underscore-prefixed method params.
- ✅ Add tests for method & interface doc-comment introspection.

## 0.5.0 - 2026-05-03

### Added
- ✨ Detect `Result<Reply<T>, E>` items in streaming methods.
- ✨ Allow fallible reply streams in `Service`.

### Changed
- 🎨 Apply nightly rustfmt to streaming docs.

### Documentation
- 📝 Document streaming-method error replies on `service`.
- 📝 Frame streaming-error gap as a temporary limitation.
- 📝 Document streaming `more` methods on `service` macro.

### Fixed
- 🚑️ generate service method out params.
- 🐛 Make sure methods return objects in tests.

### Testing
- ✅ Test method in/out params in introspection.
- ✅ Round-trip test for streaming method errors.

## 0.4.2 - 2026-04-26

### Documentation
- 📝 Configure docs.rs to build for all supported targets.

## 0.4.1 - 2026-03-28

### Added
- 🚸 Allow expressions for values of `service` attributes. #237

### Dependencies
- ⬆️  Upgrade to Rust edition 2024.

### Fixed
- 🚑️ Add `+ 'static` on `impl Stream` return.
- 🐛 Allow explicit lifetimes in service method args. #231
- 🚑️ Don't assume futures_util dep. #230

## 0.4.0 - 2026-02-22

### Added
- ✨ `service` now allows returning borrowed errors.
- ✨ Support FDs in Service impls.
- ✨ `service` methods can now return reply streams. #211
- ✨ Allow `interface` attribute on `service`.
- ✨ Implement introspection interface. #213
- ✨ Add `service` attribute macro. #76

### Breaking
- 💥 Move `Sock` from `handle` to the trait in Service. #207

### Changed
- ♻️ Split `service` tests into separate files.
- 🚚 Move `service` tests from zlink to -macros.

### Documentation
- 📝 Document `service` feature.
- 📝 Use & recommend `service` macro.
- 💡 Add missing `.` in sample code comments.

### Fixed
- 🐛 Remove `_` prefix from names for introspection.
- 🐛 Hide internal types generated by `service`.
- 🚑️ Fix a borrowing problem in service methods. #216

### Other
- 🚩 Reject FD attributes in service macro without std.
- 🚩 `service` feature now requires `introspection` feature.
- ⏪️ Revert "🚩 macros: Enable needed features on zlink dev-dep".
- 🚩 Enable needed features on zlink dev-dep.

## 0.3.0 - 2026-01-12

### Breaking
- 💥 chain::ReplyStream's items now owned. #185

### Changed
- 🏗️ Move reply types from Chain to send method.
- ♻️ Rename service handle lifetime to 'service.

### Documentation
- 📝 Document `oneway` attribute of `proxy` methods.
- 📝 List forgotten `smol` feature.
- 📝 Drop now incorrect `no_std` claims.

### Fixed
- 🐛 macros shouldn't set features on zlink.

### Other
- 🦺 Box the Future type of the ReplyStream.
- `proxy` to require owned return types from streaming methods.
- ✏️ Fix a typo.
- ✏️  Add missing `.` at the end of sentences.

### Performance
- ⚡️ `proxy` generates chain methods for oneway methods.
- ⚡️ Allow service to return borrowed data from call.
- ⚡️ Re-use boxed allocations.

### Removed
- 🔥 `proxy` only generate chain methods for owned types ret.

### Testing
- ✅ Drop an unused import.
