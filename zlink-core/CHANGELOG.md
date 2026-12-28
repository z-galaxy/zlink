# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## 0.11.1 - 2026-12-29

### ✨ Added
- Add `WriteHalf::try_write`. It writes what the socket has room for right now, without waiting. By default, it polls `write` once. Implement it for a `WriteHalf` of your own that passes file descriptors, if its `write` can wait for something other than room in the socket.

### ♻️ Changed
- Log failures to write to a client at the debug level, rather than as warnings. A reply that can't be enqueued still causes a warning, for example if it fails to serialize.

### 📦 Dependencies
- Update zocket to 0.2.3.

### 🐛 Fixed
- Let the other tasks of a smol executor run while a `Server` is busy. `MultiServer` already did.
- Read large messages in steps that let other tasks run. A server could take long to get back to its other clients while one of them kept writing. Clients now receive large replies in such steps too. Reads of Unix domain sockets into a buffer of more than 256 bytes take one more system call.
- Go on to the next connection if one fails to be accepted (`std` only). The servers do that for errors of the kinds `ConnectionAborted`, `ConnectionRefused` and `ConnectionReset`. Any other error of `Listener::accept` still ends them.
- Wait for room to send file descriptors on Apple platforms and NetBSD. If the peer was slow to read, such a send failed with `EMSGSIZE`, although nothing was wrong with the connection.
- Keep the sockets that a server sent before an upgrade open on macOS until the new protocol ends. Otherwise, the system could shut them down on their way to the client.
- Build with the `idl-parse` feature if the `proxy` feature is off.

### 🔒️ Security
- Limit the file descriptors that all clients of a `Server` or `MultiServer` take up together to three quarters of `RLIMIT_NOFILE` (`std` only). 0.11.0 only limited the number of connections. File descriptors that come with a call now count until the method is done. Those of a reply count while they wait to be sent. On macOS, each socket of a reply counts until the connection ends. Each connection counts as two, for its socket and the pidfd of its client. With the 1024 that is usual on Linux, that makes room for 384 connections, or 288 of a single user. The servers close the connections that go over the limit. They still serve all connections that they take over at a restart, or that you give to them. These count too. If your service gets or returns many file descriptors at once, raise `RLIMIT_NOFILE` before you run the server, for example with `LimitNOFILE=` in its systemd unit. The [docs of `Server::run`](https://docs.rs/zlink-core/0.11.1/zlink_core/struct.Server.html#method.run) list what counts.
- Limit the share of each user (`std` only), so that a single user can't take up all that a server allows its clients. The clients of one user can now take up three quarters of what those of the other users leave. That makes 288 connections instead of 384 if there are no other users. If your service has more clients of one user at once, raise `RLIMIT_NOFILE`. The Unix domain socket listeners of the runtime crates now fetch the credentials of each client that they accept, so that the server knows its user. If you have a `Listener` of your own, or give connections to a server, call `Connection::peer_credentials` on each connection first, if its socket supports that. Connections without known credentials only count towards the limits for all clients.
- Limit the size of method calls to 16 MiB instead of 100 MiB. Services that use systemd's sd-varlink have the same limit. The servers close the connection of a client that sends a larger call. If a method takes more data than that, have it take a file descriptor or split the data over several calls. The limit applies to the connections of `Server` and `MultiServer`. Everything else that a `Connection` receives, such as the replies to a client, can still take up 100 MiB.
- Limit the memory that the messages of all clients of a server take up together to 512 MiB (`std` only). The clients of one user can take up three quarters of what those of the other users leave here too. The limit covers calls of more than 64 KiB, and replies to a client that take up more than that together. A call counts until its method returns, and a reply until the server has written it. The servers close the connections that go over the limit. If your service moves more data than that at once, pass file descriptors instead.
- Refuse to parse interface descriptions with types that are nested more than 64 levels deep. They could use up the whole stack and crash the program. Each array, map and inline type is one level.

## 0.11.0 - 2026-12-27

### ✨ Added
- Let `#[interface]` find the custom types itself. `types = [...]` is now only needed for types that no method uses.
- Add `introspect::ReplyError::INTERFACE`.
- Implement `introspect::ReplyError` for `Infallible`.
- Let service methods return `org.varlink.service` errors, through a variant of their error type that holds a `varlink_service::Error`, marked with `#[zlink(varlink_service)]`.
- Let service methods take a fixed number of file descriptors, as an array such as `[OwnedFd; 2]`. Mark at least one parameter that refers to them by index with `#[zlink(fd_index)]`. #395
- Let sockets refuse file descriptors on Linux 6.16 and later, through `Listener::set_pass_fds` and `ReadHalf::set_pass_fds`.
- Read sockets without file descriptors, through `ReadHalf::read_without_fds`.

### 💥 Breaking
- Drop the deprecated `service` attribute macro. Use `interface` and the `Service` derive instead.
- Let `idl::Type::Custom` lead to the definition. It now holds an `idl::CustomTypeRef` rather than a `TypeName`.
- Move the `handover` feature to zoter 0.3, so a service that calls zoter itself needs 0.3 too.
- Make receiving file descriptors opt-in. The macros opt in for the methods that take or return some. Services written by hand do so through `Service::RECEIVES_FDS` or `Interface::RECEIVES_FDS`, and calls made with `Connection::call_method` or in a chain through `Call::set_return_fds`. `receive_reply` and `receive_call` can't tell which messages should come with some, so call `ReadConnection::set_receive_fds` before you first use them. On Linux 6.16 and later, clients now fail to send some to a service that takes none. #395
- Require `introspect::ReplyError` of every error type of an interface, as its description now lists all errors.

### 📦 Dependencies
- Bump the MSRV to 1.89.
- Update zocket to 0.2.2.
- Depend on zcheapstr.
- Replace ryu with zmij.
- Enable serde_json's `raw_value` feature in every build.

### 📝 Documentation
- Tell the two sides of a connection apart in docs.
- Document what limits the size of a chain.

### 🐛 Fixed
- Limit the connections that each `Server` and `MultiServer` serves at once, so that clients can't use up the file descriptors of a service by connecting. The limit is three eighths of `RLIMIT_NOFILE`, which is 384 with the 1024 that is usual on Linux. At the limit, the servers now close the connections of new clients until others leave, and `MultiServer` makes no services for these. The connections that you give to a server, such as those handed over at a restart, count too, but it serves all of them. If your service has more clients at once, raise `RLIMIT_NOFILE` before you run the server.
- Let all clients of a busy `Server` or `MultiServer` take turns.
- Drop a stream of replies once its client leaves, rather than with the next reply. On Unix sockets, the server finds that out at once, unless the client sent its next call or shut down its writing half before. The server now also closes the connection if it can't receive the client's next call meanwhile. A `WriteHalf` of your own now has to accept a write of no bytes. It must not fail while the peer can still receive, but has to fail if the socket can tell that the peer closed the connection.
- Serialize maps whose keys are `Some` of a string or integer.
- Receive errors of any type, such as ones with a `u128` or a map whose keys are numbers.
- Keep the category of the errors of malformed calls.
- Refuse to send calls without a method.
- Accept other fields beside the description of an interface.
- Stop large chains of calls from hanging. `Chain::send` may now return before all calls are sent. The stream of the replies sends the rest, so poll it to its end.
- Stop mixing up replies after a cancelled call. `Connection::call_method` and proxies now wait for the replies to earlier calls, and discard them, before they send a call. Chains and streaming proxy methods still send theirs at once, and now discard those replies before they return their own. `oneway` calls leave them alone.
- Receive all replies in `Chain::send_ignore_replies` before failing with an `org.varlink.service` error.
- Stop leaking the file descriptors of calls on macOS. Only sockets now stay open once they're sent, until `Connection::call_method` next gets a reply or the connection is dropped.
- Close the connection of an upgrade answered by a stream.
- Refuse file descriptors that come in the middle of a message, when the receiver can tell.
- Stop failing calls to interfaces that borrow the method name.
- Refuse method parameters given as an array.
- Stop waiting for a reply to a oneway call in `call_method`.
- Refuse to send calls with conflicting flags.
- Stop reporting every custom serialization error as a bad key.
- Accept empty parameters in `varlink_service::OwnedError`.
- Stop leaving errors out of interface descriptions.
- Stop listing errors of other interfaces in descriptions.
- Refuse interfaces with duplicate names, or with conflicting definitions of an error or a custom type.
- Fail to send NaN and infinite floats rather than `null`. #399
- Answer invalid and unknown parameters with `InvalidParameter`. #392
- Reply `InterfaceNotFound` for unknown interfaces. #394
- Reject continuing replies to calls without `more`, in `Connection::call_method`, proxies and chains. `receive_reply` can't tell which call a reply is to, so check `Reply::continues` yourself there. #401
- Refuse to go on after a message that breaks the protocol. Later sends and receives on the `Connection` now fail with the new `Error::ProtocolViolation`, so drop it. #393
- Suppress streaming replies to oneway calls. #391
- Reply to calls without `more` once, without `continues`. #397
- Reject calls that name no method.
- Reject messages with unknown unprefixed members. #393
- Reject calls that set more than one flag. #393
- Treat `null` call flags as absent. #398
- Reject messages that aren't valid UTF-8 as a whole. #400
- Touch the inode of a socket bound to an absolute path once it listens on Linux, for clients that watch it. #389

### ⚡️ Performance
- Format floats the way serde_json does. From 1e16 on, their exponent now has a `+`.
- Search strings for characters to escape 16 bytes at a time.
- Find the ends of messages faster.
- Serialize messages in one pass.
- Inline the writes of the JSON serializer.
- Receive large messages in fewer reads.
- Deserialize error replies straight from their JSON.
- Skip the parameters of an error reply until its type is known.
- Borrow the name of a received error from its reply.
- Share one call type across proxy methods, so that crates with many of them compile faster.
- Keep the reads that wait for calls while serving others, so that idle clients cost a server less.
- Tell the interface of a call without splitting its method.

### 🔒️ Security
- Stop unread replies from holding up the other clients of a `Server`.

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
