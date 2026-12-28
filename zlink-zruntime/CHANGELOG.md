# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## 0.11.1 - 2026-12-29

### ✨ Added
- Implement `WriteHalf::try_write` for Unix domain sockets.

### 📦 Dependencies
- Depend on zlink-core 0.11.1.

### 🔒️ Security
- Fetch the credentials of each client that a Unix domain socket listener accepts. The servers need them to limit each user's share.

## 0.11.0 - 2026-12-27

### ✨ Added
- Let sockets refuse file descriptors, on Linux 6.16 and later.
- Read sockets without file descriptors.

### 💥 Breaking
- Depend on zlink-core 0.11.
- Move to zruntime 0.3, so a program that uses zruntime along with this crate needs 0.3 too.

### 📦 Dependencies
- Bump the MSRV to 1.89.
- Drop futures-core and pin-project-lite.

### 🐛 Fixed
- Touch the inode of a socket bound to an absolute path once it listens on Linux, for clients that watch it. #389

## 0.10.2 - 2026-12-20

### 📦 Dependencies
- Depend on zlink-core 0.10.2.

## 0.10.1 - 2026-12-19

### 📦 Dependencies
- Depend on zlink-core 0.10.1.

## 0.10.0 - 2026-12-10

### 💥 Breaking
- Depend on zlink-core 0.10.

### 📝 Documentation
- Refer to the 0.10 releases.

## 0.9.1 - 2026-11-19

### 📦 Dependencies
- Depend on zlink-core 0.9.1.

## 0.9.0 - 2026-11-13

### ✨ Added
- Add the `byte_stream` module, for connections over any byte stream.
- Add block_on, to drive zruntime on the calling thread.
- Turn std sockets into streams on local runtimes too.
- Implement IntoStd for the Unix stream.
- Add the notified state.
- Add the Unix domain socket transport.
- Add a crate for zruntime integration.

### 📦 Dependencies
- Depend on zruntime 0.2.3.
- Depend on futures-util.

### 📝 Documentation
- Document the byte_stream module. #357
