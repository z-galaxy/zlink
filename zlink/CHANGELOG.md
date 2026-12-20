# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## 0.10.2 - 2026-12-20

### 📝 Documentation
- Correct the `ReplyError` docs on the JSON it reads.

### 🐛 Fixed
- Accept parameter objects for unit `ReplyError` variants.

## 0.10.1 - 2026-12-19

### ✨ Added
- Let proxy methods that cannot fail omit the error type. #408
- Allow `Infallible`, now in the `reply` module too, as the reply error type of method calls.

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
- Tell the process ID of the peer on FreeBSD.
- Add `Unsaved` to hand over a `MultiServer` made with a closure.
- Hand a `MultiServer`'s services' state over with its connections. #381
- Hand a `Server`'s service state over along with its connections.
- Add a server with a service per connection. #369

### 💥 Breaking
- Take `Uid`, `Gid` and `Pid` from zocket rather than rustix.
- Send borrowed and shared FDs along with messages. #373
- Give services a `PeerInfo` rather than the connection.
- Replace `#[zlink(connection)]` parameters of interface methods with `#[zlink(peer_info)]` ones.
- Make `Chain::send` return an `impl Stream`, which can be `Send`. #374
- Make the PID optional in `Credentials` and `PassedCredentials`.

### 📝 Documentation
- Refer to the 0.10 releases.
- Say that DragonFly BSD tells no process ID of a peer.

### 🐛 Fixed
- Receive none of a message's FDs if the kernel drops any.
- Tell the credentials of a closed peer on macOS and iOS.
- Receive file descriptors close-on-exec.
- Fix a use-after-free when server connections move while reads are pending.

### ✅ Testing
- Test that a call whose FDs can't be duplicated queues nothing.
- Test handing services' state over along with their connections.
- Test serving each connection with a service of its own.

## 0.9.1 - 2026-11-19

### ✨ Added
- Add Error::Handover for zoter errors, so `?` works on them.

### 💥 Breaking
- Move the `handover` feature to zoter 0.2, so a service that calls zoter itself needs 0.2 too.

## 0.9.0 - 2026-11-13

### ✨ Added
- Re-export the `byte_stream` module of each runtime.
- Re-export the block_on of each runtime under its module.
- Add the handover feature.
- Add the `zruntime` runtime.

### 💥 Breaking
- Make zruntime the default runtime.
- Return bytes written from WriteHalf::write.
- Add Socket::join, the opposite of split.
- Bound the listener of Server, which breaks code naming a Server of a type that isn't a listener.

### 📝 Documentation
- Document the byte_stream module. #357
- Document connections over any byte stream.
- Write services as interfaces that a struct holds.
- Drive the examples of the book with zlink::zruntime::block_on.
- Drive the examples of the README with zlink::zruntime::block_on.
- Document all three runtime features.
- Tell how a service stops gracefully and restarts with clients.
- Document the zruntime runtime support.

### ✅ Testing
- Write the services of the tests as interfaces.
- Test finishing an interrupted reply after a hand-over.

## 0.8.0 - 2026-10-29

### ✨ Added
- Mark the flags of service methods in descriptions.

### 💥 Breaking
- Use InterfaceName in the org.varlink.service API.
- Name fields and enum variants with FieldName.
- Name types, methods and errors with TypeName.

### 📝 Documentation
- List zlink-names among the project's crates.
- Link to the file descriptor passing docs.

### 🐛 Fixed
- Don't take unknown error replies for successful ones.

### ⚙️ Other
- 💸 Add CodSpeed as a sponsor in the README.

### ✅ Testing
- Test protocol upgrades end to end.
- Test calls with omitted and empty parameters.
- Test that FDs arrive with their calls over a real socket.

## 0.7.1 - 2026-09-09

### ✅ Testing
- Test Listener::set_xattr.
- Test Varlink socket tagging end to end.

## 0.7.0 - 2026-07-19

### Added
- ✨ Support skip and flatten in Type/CustomType.

### Changed
- 🏗️ Make the runtime features additive.

### Documentation
- 📝 Mention the book in the README.
- 📝 Link to the examples directory instead of duplicating it.
- 📝 Document the resolved example in the examples README.
- 📝 Remove obsolete USB transport note and document smol crate.

### Testing
- ✅ Test the book examples as doctests.
- ✅ Use a valid Varlink type name in a custom-type test.

## 0.6.0 - 2026-07-11

### Breaking
- 💥 Require rename for underscore-prefixed method params. #278
- 💥 Let Listener::accept signal exhaustion.

### Changed
- 🔧 Replace hardcoded /tmp socket paths.

### Documentation
- 💡 Fix stale comment about server task in tests.

### Other
- 🚨 Fix clippy warnings from latest stable Rust.

### Security
- 🔒️ remove pidfd_open fallback.

### Testing
- ✅ Test for passing credentials over unix sockets.
- ✅ Regression test for ReadyListener-driven server exit.

## 0.5.0 - 2026-05-03

### Fixed
- 🐛 Make sure methods return objects in tests.

## 0.4.2 - 2026-04-26

### Documentation
- 📝 Configure docs.rs to build for all supported targets.

### Other
- 🚩 Feature-gate an import.

## 0.4.1 - 2026-03-28

### Added
- ✨ support (supplementary) groups in peer credentials. #238

### Dependencies
- ⬆️  Upgrade to Rust edition 2024.

### Fixed
- 🐛 `service` enables `introspection` feature. #232

## 0.4.0 - 2026-02-22

### Added
- ✨ add support for ANY type.
- ✨ Support FDs in Service impls.
- ✨ `service` methods can now return reply streams. #211
- ✨ Allow `interface` attribute on `service`.
- ✨ Implement introspection interface. #213
- ✨ Add `service` attribute macro. #76

### Breaking
- 💥 Move `Sock` from `handle` to the trait in Service. #207

### Changed
- 🚚 Move `service` tests from zlink to -macros.
- 🏗️ Provide traits for `notified` API.
- ♻️ Move local peer credentials check into a util.

### Fixed
- 🐛 Hide internal types generated by `service`.
- 🚑️ Fix a borrowing problem in service methods. #216

### Testing
- ✅ Convert tests to use `service`.
- ✅ Add credentials check in mock Machined service.

## 0.3.0 - 2026-01-12

### Breaking
- 💥 chain::ReplyStream's items now owned. #185

### Changed
- 🎨 varlink_service Owned types wrappers around borrowed siblings.
- 🏗️ Move reply types from Chain to send method.
- ♻️ Rename service handle lifetime to 'service.

### Documentation
- 📝 List forgotten `smol` feature.
- 📝 Drop now incorrect `no_std` claims.

### Other
- `proxy` to require owned return types from streaming methods.
- ✏️ Fix a typo.
- ✏️  Add missing `.` at the end of sentences.

### Performance
- ⚡️ Allow service to return borrowed data from call.

### Removed
- 🔥 `proxy` only generate chain methods for owned types ret.

### Testing
- ✅ Test oneway chained methods generated by `proxy` macro.
- ✅ Return more specific type.
- ✅ Update lowlevel-ftl to return data borrowed from the call.
