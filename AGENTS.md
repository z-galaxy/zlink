# AGENTS.md

This file provides guidance to AI coding agents when working with code in this repository.

For contribution conventions — commit-message format, atomic commits, code layout, and
more — follow the guidelines in [`CONTRIBUTING.md`](CONTRIBUTING.md).

- **Changelog-skip trailer**: end a commit message with a `Changelog: skip` git trailer to
  keep it out of the user-facing changelog (use for AI-workflow artifacts such as design docs
  and implementation plans).
- **Commit emoji**: copy the emoji that starts a commit message byte for byte from gimoji's
  [`emojis.json`](https://raw.githubusercontent.com/zeenix/gimoji/refs/heads/main/emojis.json)
  rather than typing it: some end with an invisible variation selector (U+FE0F), and commitlint
  fails CI where the summary line doesn't start with one of them, byte for byte.

## Code Review Rules

When reviewing a pull request, follow the rules in [`.github/AI_REVIEW.md`](.github/AI_REVIEW.md).

## Development Commands

### Testing
```bash
# Run the full test suite, including doc tests and compile-tests
cargo test --all-features
# For no_std
cargo test -p zlink-core --no-default-features --features idl-parse,proxy,defmt
```

### Code Quality
```bash
# Format code (uses nightly rustfmt)
cargo +nightly fmt --all

# Run clippy with warnings as errors
cargo clippy --all-targets -- -D warnings

# Check all features compile
cargo check --all-features
# For no_std
cargo check -p zlink-core --no-default-features --features idl-parse,proxy,defmt
```

### Testing crates in isolation

We only support running tests in isolation in `zlink`, `zlink-core` and `zlink-codegen` (e.g
`cargo -p zlink-macros test` is not supported and allowed to fail).

### Benchmarks
```bash
cargo bench -p zlink-core
```

On CodSpeed, `.github/workflows/bench.yml` measures each bench target in one of two jobs: by CPU
simulation, on a GitHub-hosted runner, the targets that run on one thread and wait on no timer or
socket; by the clock, on a CodSpeed macro runner, those that wait on timers, sockets or other
threads. A target holds benchmarks of one kind only, and a new one goes in the list of its job.

### Git Hooks Setup
```bash
# Enable git hooks for automatic formatting and clippy checks
cp .githooks/* .git/hooks/
```

## Architecture Overview

This is a Rust workspace implementing an asynchronous Varlink IPC library. The architecture is modular with clear separation of concerns:

### Core Architecture
- **zlink-core**: No-std foundation providing core APIs. Not used directly.
- **zlink-macros**: Contains the attribute and derive macros. Not used directly.
- **zlink-tokio**: Tokio runtime integration and transport implementations. Not used directly.
- **zlink-smol**: smol runtime integration and transport implementations. Not used directly.
- **zlink-zruntime**: zruntime runtime integration and transport implementations. Not used
  directly.
- **zlink**: Main unified API crate that re-exports appropriate subcrates based on cargo features.

### Key Components
- **Connection**: Low-level API for message send/receive with unique IDs for read/write halves
- **Server**: Listens for connections and handles method calls via services
- **MultiServer**: A server that serves each connection with a service of its own, which a closure
  or another `MakeService` makes, all of them concurrently from one task, so a method that waits
  holds up no other connection
- **Interface**: Trait for one interface of a service, with the state that the interfaces share;
  `#[interface]` implements it for the type of an `impl` block
- **Service**: Trait defining IPC service implementations; `#[derive(Service)]` implements it for a
  struct whose fields are interface types (and at most one `#[zlink(state)]` field)
- **Call/Reply**: Core message types for IPC communication

### Feature System

#### Main Features

- `zruntime` (default): Enable zruntime runtime integration, under the `zruntime` module, and use of
  standard library.
- `tokio`: Enable tokio runtime integration, under the `tokio` module, and use of standard library.
- `smol`: Enable smol runtime integration, under the `smol` module, and use of standard library.
- `server` (default): Enable server-related functionality (Server, Listener, Service).
- `proxy` (default): Enable the `#[proxy]` macro for type-safe client code.
- `tracing` (default): Enable `tracing`-based logging.
- `defmt`:  Enable `defmt`-based logging. If both `tracing` and `defmt` is enabled, `tracing` is
  used.
- `handover`: Enable handing connections over to other processes, such as the next instance of a
  service that restarts under systemd, through zoter (`connection::Handover`). The servers hand
  their connections over themselves, along with the state of their services, and of what makes
  those of a `MultiServer` (`service::Resume`). Linux only: it builds nothing elsewhere.

Each runtime module has a `block_on`, which drives its runtime on the calling thread.

#### IDL and Introspection

- `idl`: Support for IDL type representations.
- `introspection`: Enable runtime introspection of service interfaces.
- `idl-parse`: Parse Varlink IDL at runtime (works in `no_std`).

### Development Patterns
- Uses workspace-level package metadata (edition, rust-version, license, repository)
- zlink-core supports both std and no_std environments through feature flags
- Uses pin-project-lite for async/await support
- Only enable needed features of dependencies
- For logging, use the macros from `log` module that abstract over tracing and defmt

## Testing Infrastructure

### Mock Socket API
Use consolidated mock socket utilities from `zlink-core/src/test_utils/mock_socket.rs`:
- `MockSocket::new(&responses)` - full socket with pre-configured responses
- `TestWriteHalf::new(expected_len)` - validates exact write lengths
- `CountingWriteHalf::new()` - counts write operations for pipelining tests
