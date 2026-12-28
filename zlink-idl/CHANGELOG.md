# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## 0.11.1 - 2026-12-29

### 🔒️ Security
- Refuse to parse interface descriptions with types that are nested more than 64 levels deep. They could use up the whole stack and crash the program. Each array, map and inline type is one level.

## 0.11.0 - 2026-12-27

### ✨ Added
- Make names and enum variants readable in constants. The `name` methods of the definitions are now `const`, as is the new `CustomEnum::variants_as_slice`.
- Make error definitions readable in constants, through the new `Error::fields_as_slice`.

### 💥 Breaking
- Let `Type::Custom` lead to the definition. It now holds a `CustomTypeRef` rather than a `TypeName`, and `Type::as_custom` returns one.

### 📦 Dependencies
- Bump the MSRV to 1.89.
- Update winnow to 1.0.

### ⚡️ Performance
- Write types and variant names straight to the given formatter.

## 0.10.0 - 2026-12-10

### 📝 Documentation
- Refer to the 0.10 releases.

## 0.9.0 - 2026-11-13

### ✨ Added
- Make Interface::name a const fn.

### 📝 Documentation
- Document the byte_stream module. #357
- Document connections over any byte stream.
- Write services as interfaces that a struct holds.
- Drive the examples of the README with zlink::zruntime::block_on.
- Document all three runtime features.
- Document the zruntime runtime support.

## 0.8.0 - 2026-10-29

### 💥 Breaking
- Name fields and enum variants with FieldName.
- Name types, methods and errors with TypeName.
- Name interfaces with InterfaceName.

### ♻️ Changed
- Move the Varlink name grammar out of zlink-idl.

### 📦 Dependencies
- Depend on zlink-names.

### 📝 Documentation
- List zlink-names among the project's crates.
- Link to the file descriptor passing docs.

### 🐛 Fixed
- Fix validating of field name. #309

### ⚙️ Other
- 💸 Add CodSpeed as a sponsor in the README.

## 0.7.1 - 2026-09-09

### 🐛 Fixed
- Reject trailing hyphens in interface name segments.
- Comma-separate variants of multi-line inline enums.

## 0.7.0 - 2026-07-19

### Added
- ✨ Add const field-list helpers for flatten codegen.

### Changed
- 🏗️ Split the IDL types and parser into their own crate. #78

