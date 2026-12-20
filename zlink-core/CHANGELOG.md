# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## 0.10.2 - 2026-12-20

### 📝 Documentation
- Hide the `crate` attribute in the `ReplyError` doc examples.

### 🐛 Fixed
- Accept parameter objects for unit `ReplyError` variants. Without the `zlink` crate, add `#[zlink(crate = "zlink_core")]` to `ReplyError` enums with unit variants.

## 0.10.1 - 2026-12-19

### ✨ Added
- Let proxy methods that cannot fail omit the error type. #408
- Allow `Infallible`, now in the `reply` module too, as the reply error type of method calls.

### 🐛 Fixed
- Accept `{}` parameters in replies to `()` methods.

## 0.10.0 - 2026-12-10

### ✨ Added
- Tell the process ID of the peer on FreeBSD.
- Add `Unsaved` to hand over a `MultiServer` made with a closure.
- Hand a `MultiServer`'s services' state over with its connections. #381
- Hand a `Server`'s service state over along with its connections.
- Add a server with a service per connection. #369
- Make the streams of `more` methods implement `Debug`.

### 💥 Breaking
- Take `Uid`, `Gid` and `Pid` from zocket rather than rustix.
- Send borrowed and shared FDs along with messages. #373
- Give services a `PeerInfo` rather than the connection.
- Make `Chain::send` return an `impl Stream`, which can be `Send`. #374
- Make the PID optional in `Credentials` and `PassedCredentials`.

### 📦 Dependencies
- Pass file descriptors and credentials through zocket 0.2.
- Drop the dependency on rustix. #385

### 📝 Documentation
- Refer to the 0.10 releases.

### 🐛 Fixed
- Receive none of a message's FDs if the kernel drops any.
- Fail the credentials of sockets with no peer on Linux.
- Tell the credentials of a closed peer on macOS and iOS.
- Report a connection reset as the end of the input on Linux.
- Send with MSG_NOSIGNAL, so that a write to a peer that's gone fails rather than raise SIGPIPE.
- Receive file descriptors close-on-exec.
- Fix a use-after-free when server connections move while reads are pending.
- Handle unavailable peer pidfds.
- Fetch peer credentials across PID namespaces.
- Return peer credentials on Linux before 4.13, without groups.
- Don't hang on a peer with more than 128 supplementary groups.

### ⚡️ Performance
- Allocate once, if at all, for a peer's supplementary groups.

### ✅ Testing
- Test that a chain's replies stream keeps its read in flight.
- Test that a chain's replies stream ends at a malformed reply.

## 0.9.1 - 2026-11-19

### ✨ Added
- Add Error::Handover for zoter errors, so `?` works on them.

### 💥 Breaking
- Move the `handover` feature to zoter 0.2, so a service that calls zoter itself needs 0.2 too.

### 🐛 Fixed
- Fix the build with defmt 1.1 and later.

## 0.9.0 - 2026-11-13

### ✨ Added
- Add into_inner to the halves of the byte stream socket.
- Add the ByteStream trait and a Socket over it.
- Add `WriteHalf::flush` for sockets that buffer.
- Add the interface attribute and Service derive macros. #349
- Add Rewind::into_parts().
- Allow shutdown to interrupt blocked reply writes.
- Hand a connection over to another process.
- Add IntoStd, to give a socket up as a Unix socket.
- Stop a server gracefully, giving back what it served.

### 💥 Breaking
- Return bytes written from WriteHalf::write.
- Add Socket::join, the opposite of split.
- Bound the listener of Server, which breaks code naming a Server of a type that isn't a listener.

### 📦 Dependencies
- Depend on zoter 0.1, for the `handover` feature.

### 🗑️ Deprecated
- Deprecate the service attribute macro.

### 📝 Documentation
- Document the byte_stream module. #357
- Document connections over any byte stream.
- Write services as interfaces that a struct holds.
- Drive the examples of the README with zlink::zruntime::block_on.
- Document all three runtime features.
- Document the zruntime runtime support.

### 🐛 Fixed
- Enable the alloc feature of futures-util.
- Improve error report in mismatched reply.

### ⚡️ Performance
- Double the write buffer when a message doesn't fit.

### ✅ Testing
- Run the benchmarked server in a task of its own.

## 0.8.0 - 2026-10-29

### ✨ Added
- Add the `ExpectedUpgrade` error of `org.varlink.service`.
- Add methods to take the socket halves out of connections.
- Expose the Varlink name types.

### 💥 Breaking
- Make `MethodReply` non-exhaustive.
- Make `varlink_service::Error` non-exhaustive.
- Hand upgraded connections over to services.
- Use InterfaceName in the org.varlink.service API.
- Name fields and enum variants with FieldName.
- Name types, methods and errors with TypeName.
- Name interfaces with InterfaceName.

### 👷 CI
- Measure the server's benchmarks by CPU simulation.

### ♻️ Changed
- Tie received FDs to the bytes they came with.

### 📦 Dependencies
- Depend on zlink-names.

### 📝 Documentation
- List zlink-names among the project's crates.
- Link to the file descriptor passing docs.
- Document the file descriptor passing convention.

### 🐛 Fixed
- Fix the defmt message of `UnexpectedEof` errors.
- Don't take unknown error replies for successful ones.
- Keep receiving chain replies after `org.varlink.service` errors.
- Probe socket xattr support on a stream socket.
- Cache socket xattr probe failures that would recur. #332
- Don't assume received messages are valid UTF-8.
- Accept omitted and empty method call parameters.
- Hand received FDs to the message they came with.

### ⚙️ Other
- 🚩 Enable the `unstable` feature of test-log.
- 💸 Add CodSpeed as a sponsor in the README.

### ⚡️ Performance
- Hand out messages as soon as they're fully read.

### ✅ Testing
- Test omitted and empty method call parameters.
- Test FDs received in reads returning several messages.
- Benchmark a server's receiving on one thread.

## 0.7.1 - 2026-09-09

### ✨ Added
- Add Listener::set_xattr for entrypoint attributes.
- Add helpers to tag Varlink sockets via xattrs.

## 0.7.0 - 2026-07-19

### Breaking
- 💥 Give IDL parsing its own error type.

### Changed
- 🏗️ Make the runtime features additive.
- 🏗️ Split the IDL types and parser into their own crate. #78
- 🎨 Collapse nested ifs into let-chains.

### Documentation
- 📝 Mention the book in the README.
- 📝 Link to the examples directory instead of duplicating it.
- 📝 Remove obsolete USB transport note and document smol crate.
- 📝 Fix 0.6.0 changelogs: drop entries mis-attributed by shallow clone.

### Testing
- ✅ Test the book examples as doctests.

## 0.6.0 - 2026-07-11

### Added
- ✨ Auto-enable SO_PASSCRED on unix sockets.
- ✨ Send credentials over unix sockets.
- ✨ Implement credentials receiving from unix sockets. #267
- ✨ API for receiving credentials.
- ✨ Add PassedCredentials.
- ✨ ReadyListener signals exhaustion after handing out its socket.
- ✨ Support custom types per interface in introspection.

### Breaking
- 💥 Socket::read now returns a named struct.
- 💥 Let Listener::accept signal exhaustion.

### Changed
- 🎨 A micro refactor.

### Documentation
- 📝 Drop redundant internal docs.

### Fixed
- 🐛 Exit Server::run when a listener signals exhaustion.

### Other
- 🚨 Fix clippy warnings from latest stable Rust.
- 🦺 add safety check to getsockopt call.

### Security
- 🔒️ remove pidfd_open fallback.

## 0.5.0 - 2026-05-03

### Added
- ✨ Add accessor to `CustomObject` fields slice.
- ✨ make `CustomType::as_object` const.
- ✨ Allow fallible reply streams in `Service`.
- ✨ Add `service::Infallible` wrapper.

### Fixed
- 🐛 Make sure methods return objects in tests.

## 0.4.2 - 2026-04-26

### Changed
- ♻️ Replace remaining manual byte loops in IDL parser.
- ♻️ Rewrite parameter list and type body with combinators. #256
- ♻️ Rewrite inline struct/enum parsers with combinators. #254
- ♻️ Dispatch inline types with `alt` instead of byte lookahead. #253

### Documentation
- 📝 Configure docs.rs to build for all supported targets.

### Fixed
- 🐛 fix missing comma in enum with comments.
- 🐛 Workaround FD-passing on the same connection on Mac.

## 0.4.1 - 2026-03-28

### Added
- ✨ support (supplementary) groups in peer credentials. #238
- 🚸 Add `ReadyListener`.

### Dependencies
- ⬆️  Upgrade to Rust edition 2024.

### Fixed
- 🐛 Don't hide `notified` mod from docs. #241
- 🚑️ Don't assume futures_util dep. #230

## 0.4.0 - 2026-02-22

### Added
- ✨ add support for ANY type.
- ✨ Support FDs in Service impls.
- ✨ Add Reply::map method.
- ✨ Add notified::State::stream_once.
- ✨ Add `service` attribute macro. #76

### Breaking
- 💥 Move `Sock` from `handle` to the trait in Service. #207

### Changed
- 🎨 Re-arrange attributes to satisfy rust-analyzer.
- 🏗️ Re-export pin-project-lite but keep it hidden.
- 🏗️ Provide traits for `notified` API.

### Other
- 🚩 Remove std requirement from introspection.
- 🚩 Feature-gate std-only introspect Type impls.
- 🚩 `service` feature now requires `introspection` feature.

### Removed
- 🔥 Drop notified::Once.

## 0.3.0 - 2026-01-12

### Added
- ✨ Allow creating chains from Iterator types. #168
- ✨ Internal MockSocket to handle pipelined messages.

### Breaking
- 💥 chain::ReplyStream's items now owned. #185

### Changed
- 🎨 varlink_service Owned types wrappers around borrowed siblings.
- 🏗️ Move reply types from Chain to send method.
- ♻️ Rename service handle lifetime to 'service.

### Documentation
- 📝 Don't hide ReplyStream from docs anymore.
- 📝 List forgotten `smol` feature.
- 📝 Drop now incorrect `no_std` claims.

### Fixed
- 🩹 Add some missing `cfg`s.
- 🐛 Add missing feature gate on a Deserialize impl.
- 🐛 Don't send reply for `oneway` methods.

### Other
- ✏️ fix docstring typos.
- 🦺 Box the Future type of the ReplyStream.
- ✏️ Fix a typo.
- 🚸 Add Chain::send_ignore_replies.
- ✏️  Add missing `.` at the end of sentences.

### Performance
- ⚡️ Reduce allocations.
- ⚡️ Allow service to return borrowed data from call.

### Removed
- 🔥 `proxy` only generate chain methods for owned types ret.
- 🔥 Remove a redundant referencing operation.

### Testing
- ✅ Rename 2 tests.
