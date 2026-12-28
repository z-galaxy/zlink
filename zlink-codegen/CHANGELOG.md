# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## 0.13.0 - 2026-12-29

### ✨ Added
- Let callers choose the integer type of the generated code. Use `--int-type`, or pass an `IntType` to `CodegenOptions::with_int_type` or `CodeGenerator::with_int_type`. The default is still `i64`. #109

### 💥 Breaking
- Make the fields of `CodegenOptions` private. Pass the input files to `CodegenOptions::new`, and set the other options with the `with_*` methods. There's a getter for each of them. `CodegenOptions` no longer implements `Default`.

### 📦 Dependencies
- Depend on zlink 0.11.1. Interface files with types that are nested more than 64 levels deep now fail to parse.

## 0.12.0 - 2026-12-27

### 💥 Breaking
- Depend on zlink 0.11.

### 📦 Dependencies
- Bump the MSRV to 1.89.

### 🐛 Fixed
- Generate valid code for outputs such as `[][]string`.
- Don't send `None` fields as `null`. #396

## 0.11.0 - 2026-12-19

### 💥 Breaking
- Omit the empty error enum of interfaces without errors, and the inner `Result` of their replies.

### 📦 Dependencies
- Depend on zlink 0.10.1, which the code generated for interfaces without errors needs.

## 0.10.0 - 2026-12-10

### 💥 Breaking
- Depend on zlink 0.10.

### 📝 Documentation
- Refer to the 0.10 releases.

## 0.9.0 - 2026-11-13

### 💥 Breaking
- Depend on zlink 0.9.

### 📝 Documentation
- Document the byte_stream module. #357
- Document connections over any byte stream.
- Write services as interfaces that a struct holds.
- Drive the examples of the README with zlink::zruntime::block_on.
- Document all three runtime features.
- Document the zruntime runtime support.

## 0.8.0 - 2026-10-29

### ✨ Added
- Generate streaming and upgrade proxy methods.

### 💥 Breaking
- Name fields and enum variants with FieldName.

### 📝 Documentation
- List zlink-names among the project's crates.
- Link to the file descriptor passing docs.

### 🐛 Fixed
- Keep the Varlink names of errors and enum values.
- Rename the methods whose names don't map back.
- Escape the keywords that can't be raw identifiers.

### ⚙️ Other
- 💸 Add CodSpeed as a sponsor in the README.

## 0.7.0 - 2026-07-19

### Breaking
- 💥 Give IDL parsing its own error type.

### Changed
- 🏗️ Make the runtime features additive.

### Documentation
- 📝 Mention the book in the README.
- 📝 Link to the examples directory instead of duplicating it.
- 📝 Remove obsolete USB transport note and document smol crate.
- 📝 Fix 0.6.0 changelogs: drop entries mis-attributed by shallow clone.

### Testing
- ✅ Test the book examples as doctests.

## 0.6.0 - 2026-07-11

### Added
- ✨ Add --rustfmt to zlink-codegen.
- ✨ Introduce generate_files() function.
- ✨ Introduce an error.rs.

### Other
- 🚨 Fix clippy warnings from latest stable Rust.
- ♻ Refactor main.rs to use generate_files().

### Testing
- ✅ Update test-integration to use generate_files().

## 0.5.0 - 2026-05-03

### Fixed
- 🐛 Make sure methods return objects in tests.

## 0.4.2 - 2026-04-26

### Documentation
- 📝 Configure docs.rs to build for all supported targets.

## 0.4.1 - 2026-03-28

### Other
- Updated the following local packages: zlink.

## 0.4.0 - 2026-02-22

### Added
- ✨ add support for ANY type.
- ✨ Support FDs in Service impls.

### Breaking
- 💥 Move `Sock` from `handle` to the trait in Service. #207

## 0.3.0 - 2026-01-12

### Breaking
- 💥 chain::ReplyStream's items now owned. #185

### Changed
- 🏗️ Move reply types from Chain to send method.
- ♻️ Rename service handle lifetime to 'service.

### Documentation
- 📝 List forgotten `smol` feature.
- 📝 Drop now incorrect `no_std` claims.

### Other
- ✏️ Fix a typo.
- ✏️  Add missing `.` at the end of sentences.

### Performance
- ⚡️ Allow service to return borrowed data from call.

### Removed
- 🔥 `proxy` only generate chain methods for owned types ret.
