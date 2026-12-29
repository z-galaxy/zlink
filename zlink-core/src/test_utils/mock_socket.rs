//! Mock socket implementations for testing.
//!
//! This module provides a full-featured mock socket implementation that can be
//! used in tests to simulate socket behavior without requiring actual network
//! connections.

#[cfg(feature = "std")]
use crate::connection;
use crate::connection::socket::{ReadHalf, ReadResult, Socket, WriteHalf};
use alloc::{sync::Arc, vec::Vec};
#[cfg(feature = "std")]
use core::cell::RefCell;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
#[cfg(feature = "std")]
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};

/// Mock socket implementation for testing.
///
/// This socket pre-loads response data and allows tests to verify what was written.
/// Each message is stored separately and returned one at a time per read() call,
/// simulating non-pipelined socket behavior where each write is read separately.
///
/// In std mode, also supports file descriptor passing for testing FD-based IPC.
#[derive(Debug)]
#[doc(hidden)]
pub struct MockSocket {
    read: MockReadHalf,
    write: MockWriteHalf,
}

impl MockSocket {
    /// Create a new mock socket with pre-configured responses.
    ///
    /// Each response string will be null-terminated. Messages are stored separately and
    /// returned one at a time.
    ///
    /// In std mode, the `fds` parameter specifies which FDs to return with each message.
    /// The i-th FD vec is returned with the i-th message.
    pub fn new(responses: &[&str], #[cfg(feature = "std")] fds: Vec<Vec<OwnedFd>>) -> Self {
        let messages = responses
            .iter()
            .map(|r| {
                let mut msg = r.as_bytes().to_vec();
                msg.push(b'\0');
                msg
            })
            .collect();

        Self::with_messages(
            messages,
            #[cfg(feature = "std")]
            fds,
        )
    }

    /// Create a mock socket whose read half returns each of `reads` verbatim, in a read of its own.
    ///
    /// Unlike [`MockSocket::new`], nothing is added to the data, so the reads can be split at any
    /// point and end with anything.
    ///
    /// In std mode, the i-th FD vec is returned with the i-th read.
    pub fn with_reads(reads: &[&[u8]], #[cfg(feature = "std")] fds: Vec<Vec<OwnedFd>>) -> Self {
        Self::with_messages(
            reads.iter().map(|r| r.to_vec()).collect(),
            #[cfg(feature = "std")]
            fds,
        )
    }

    /// Create a mock socket with responses and no file descriptors.
    ///
    /// This is a convenience method for tests that don't use FDs, working
    /// uniformly in both std and no_std modes.
    pub fn with_responses(responses: &[&str]) -> Self {
        Self::new(
            responses,
            #[cfg(feature = "std")]
            Vec::new(),
        )
    }

    /// A mock socket whose read half returns each of `messages` in a read of its own, along with
    /// the FDs at its index in `fds`, in std mode.
    fn with_messages(
        messages: Vec<Vec<u8>>,
        #[cfg(feature = "std")] fds: Vec<Vec<OwnedFd>>,
    ) -> Self {
        Self {
            read: MockReadHalf {
                messages,
                msg_index: 0,
                pos_in_msg: 0,
                #[cfg(feature = "std")]
                fds,
                reads: 0,
                #[cfg(feature = "std")]
                reads_without_fds: Vec::new(),
                waits: false,
                stays_open: false,
                #[cfg(feature = "std")]
                peer_uid: None,
            },
            write: MockWriteHalf::new(),
        }
    }

    /// Have each read wait for data first, waking its task at once, as one does of a socket whose
    /// peer takes its time to write.
    pub fn waiting_before_reads(mut self) -> Self {
        self.read.waits = true;

        self
    }

    /// Have the reads after the last message wait forever, as those of a socket do whose peer sends
    /// nothing more, rather than report that the peer closed it.
    pub fn staying_open(mut self) -> Self {
        self.read.stays_open = true;

        self
    }

    /// Have the credentials of the peer name `uid` as its user (std only). By default, they name
    /// the user of the current process.
    #[cfg(feature = "std")]
    pub fn with_peer_uid(mut self, uid: connection::Uid) -> Self {
        self.read.peer_uid = Some(uid);

        self
    }

    /// Have the write half write in chunks of `chunk` bytes (see
    /// [`MockWriteHalf::writing_in_chunks`]).
    pub fn writing_in_chunks(mut self, chunk: usize) -> Self {
        self.write = self.write.writing_in_chunks(chunk);

        self
    }

    /// Have the write half take `len` bytes and then no more (see
    /// [`MockWriteHalf::stalling_after`]).
    pub fn stalling_after(mut self, len: usize) -> Self {
        self.write = self.write.stalling_after(len);

        self
    }

    /// The number of bytes written so far. A test can still read it once a server has closed the
    /// connection.
    pub fn num_written(&self) -> Arc<AtomicUsize> {
        self.write.num_written.clone()
    }

    /// Have the peer take its time to read what is written (std only). Each wait for it to do so
    /// waits once, waking its task at once (see [`WriteHalf::wait_until_read`]).
    #[cfg(feature = "std")]
    pub fn read_late(mut self) -> Self {
        self.write.peer = Peer::ReadsLate;

        self
    }

    /// Have the peer never read what is written (std only). Each wait for it to do so waits
    /// forever, without ever waking its task (see [`WriteHalf::wait_until_read`]).
    #[cfg(feature = "std")]
    pub fn never_read(mut self) -> Self {
        self.write.peer = Peer::NeverReads;

        self
    }

    /// Have each write wait once before it starts, waking its task at once. Some runtimes do that
    /// to a task that did a lot of I/O, so that other tasks can run. [`WriteHalf::try_write`]
    /// doesn't wait.
    pub fn waiting_for_other_tasks(mut self) -> Self {
        self.write.waits_for_other_tasks = true;

        self
    }

    /// Have each flush but the first wait, waking its task at once, as one can over a transport
    /// that checks whether it can write even if there is nothing to flush.
    pub fn waiting_to_flush_again(mut self) -> Self {
        self.write.waits_to_flush_again = true;

        self
    }
}

impl Socket for MockSocket {
    type ReadHalf = MockReadHalf;
    type WriteHalf = MockWriteHalf;

    fn split(self) -> (Self::ReadHalf, Self::WriteHalf) {
        (self.read, self.write)
    }

    fn join(read: Self::ReadHalf, write: Self::WriteHalf) -> crate::Result<Self> {
        Ok(Self { read, write })
    }
}

/// Mock read half implementation.
#[derive(Debug)]
#[doc(hidden)]
pub struct MockReadHalf {
    messages: Vec<Vec<u8>>,
    msg_index: usize,
    pos_in_msg: usize,
    #[cfg(feature = "std")]
    fds: Vec<Vec<OwnedFd>>,
    reads: usize,
    #[cfg(feature = "std")]
    reads_without_fds: Vec<usize>,
    /// Whether each read waits for data first.
    waits: bool,
    /// Whether the reads after the last message wait forever.
    stays_open: bool,
    #[cfg(feature = "std")]
    peer_uid: Option<connection::Uid>,
}

impl MockReadHalf {
    /// Get the number of messages (or reads, see [`MockSocket::with_reads`]) remaining.
    pub fn messages_remaining(&self) -> usize {
        self.messages.len().saturating_sub(self.msg_index)
    }

    /// The number of reads made so far, those that wait or were cut short included.
    pub fn num_reads(&self) -> usize {
        self.reads
    }

    /// Get the number of FD sets that have been consumed (std only).
    #[cfg(feature = "std")]
    pub fn fds_consumed(&self) -> usize {
        self.msg_index
    }

    /// The indices of the reads made without room for file descriptors, which closed those that
    /// came along, counting from 0 (std only, see [`ReadHalf::read_without_fds`]).
    #[cfg(feature = "std")]
    pub fn reads_without_fds(&self) -> &[usize] {
        &self.reads_without_fds
    }
}

impl ReadHalf for MockReadHalf {
    async fn read(&mut self, buf: &mut [u8]) -> crate::Result<ReadResult> {
        self.reads += 1;
        if self.waits {
            wait_once().await;
        }
        // No more messages - EOF.
        if self.msg_index >= self.messages.len() {
            if self.stays_open {
                return core::future::pending().await;
            }

            return Ok(ReadResult::new(0));
        }

        let msg = &self.messages[self.msg_index];
        let remaining = msg.len() - self.pos_in_msg;
        let to_read = remaining.min(buf.len());
        buf[..to_read].copy_from_slice(&msg[self.pos_in_msg..self.pos_in_msg + to_read]);
        self.pos_in_msg += to_read;

        let result = ReadResult::new(to_read);
        // Return FDs only when message is fully read.
        #[cfg(feature = "std")]
        let result = if self.pos_in_msg >= msg.len() && self.msg_index < self.fds.len() {
            result.set_fds(core::mem::take(&mut self.fds[self.msg_index]))
        } else {
            result
        };
        // Move to next message when current is fully read.
        if self.pos_in_msg >= msg.len() {
            self.msg_index += 1;
            self.pos_in_msg = 0;
        }

        Ok(result)
    }

    #[cfg(feature = "std")]
    async fn read_without_fds(&mut self, buf: &mut [u8]) -> crate::Result<ReadResult> {
        self.reads_without_fds.push(self.reads);
        let mut result = self.read(buf).await?;
        let _ = result.take_fds();

        Ok(result)
    }
}

#[cfg(feature = "std")]
impl connection::socket::FetchPeerCredentials for MockReadHalf {
    async fn fetch_peer_credentials(&self) -> std::io::Result<connection::Credentials> {
        // For mock sockets, return credentials of the current process. The test may set another
        // user.
        let uid = self.peer_uid.unwrap_or_else(|| {
            // SAFETY: The call takes nothing, and always succeeds.
            connection::Uid::from_raw(unsafe { libc::getuid() })
        });
        let pid = connection::Pid::from_raw(std::process::id());
        // SAFETY: The call takes nothing, and always succeeds.
        let gid = connection::Gid::from_raw(unsafe { libc::getgid() });

        #[cfg(target_os = "linux")]
        {
            Ok(connection::Credentials::new(
                connection::PassedCredentials::new(uid, gid, pid),
                vec![],
                None,
            ))
        }

        #[cfg(not(target_os = "linux"))]
        {
            Ok(connection::Credentials::new(
                connection::PassedCredentials::new(uid, gid, pid),
            ))
        }
    }
}

/// Mock write half implementation.
#[derive(Debug)]
#[doc(hidden)]
pub struct MockWriteHalf {
    written: Vec<u8>,
    num_written: Arc<AtomicUsize>,
    /// How much a write takes before the next one waits for room, if it ever does.
    chunk: Option<usize>,
    /// How much the next write takes before it waits for room.
    room: usize,
    /// Whether a write that waits for room waits forever.
    stalls: bool,
    /// Whether each write waits once before it starts.
    waits_for_other_tasks: bool,
    /// Whether a flush waits once `flushed` is set.
    waits_to_flush_again: bool,
    flushed: bool,
    #[cfg(feature = "std")]
    peer: Peer,
    #[cfg(feature = "std")]
    fds_written: RefCell<Vec<Vec<OwnedFd>>>,
    /// The numbers of the file descriptors of each list of `fds_written`, as they were written.
    #[cfg(feature = "std")]
    raw_fds_written: Vec<Vec<RawFd>>,
    /// Where each list of `fds_written` went, in `written`.
    #[cfg(feature = "std")]
    fd_positions: Vec<usize>,
    #[cfg(all(feature = "std", target_os = "linux"))]
    credentials_written: Vec<crate::connection::PassedCredentials>,
}

impl MockWriteHalf {
    /// Create a new mock write half.
    pub fn new() -> Self {
        Self {
            written: Vec::new(),
            num_written: Arc::default(),
            chunk: None,
            room: 0,
            stalls: false,
            waits_for_other_tasks: false,
            waits_to_flush_again: false,
            flushed: false,
            #[cfg(feature = "std")]
            peer: Peer::ReadsAtOnce,
            #[cfg(feature = "std")]
            fds_written: RefCell::new(Vec::new()),
            #[cfg(feature = "std")]
            raw_fds_written: Vec::new(),
            #[cfg(feature = "std")]
            fd_positions: Vec::new(),
            #[cfg(all(feature = "std", target_os = "linux"))]
            credentials_written: Vec::new(),
        }
    }

    /// Have the write half write in chunks of `chunk` bytes, as a socket does whose peer reads
    /// slowly: it takes `chunk` bytes, and then has the write after them wait for room, waking its
    /// task at once, before it takes `chunk` more.
    pub fn writing_in_chunks(mut self, chunk: usize) -> Self {
        self.chunk = Some(chunk);
        self.room = chunk;

        self
    }

    /// Have the write half take `len` bytes and then no more, as a socket does whose peer stops
    /// reading: the write after them waits for room forever, without ever waking its task.
    pub fn stalling_after(mut self, len: usize) -> Self {
        self.chunk = Some(len);
        self.room = len;
        self.stalls = true;

        self
    }

    /// Get all data that has been written to this mock.
    pub fn written_data(&self) -> &[u8] {
        &self.written
    }

    /// Get all file descriptors that have been written (std only).
    #[cfg(feature = "std")]
    pub fn fds_written(&self) -> core::cell::Ref<'_, Vec<Vec<OwnedFd>>> {
        self.fds_written.borrow()
    }

    /// Get the number of times FDs were written (std only).
    #[cfg(feature = "std")]
    pub fn fd_write_count(&self) -> usize {
        self.fds_written.borrow().len()
    }

    /// The numbers of the file descriptors that were written, as they were written: those of
    /// [`MockWriteHalf::fds_written`] are of duplicates (std only).
    #[cfg(feature = "std")]
    pub fn raw_fds_written(&self) -> &[Vec<RawFd>] {
        &self.raw_fds_written
    }

    /// Where each list of [`MockWriteHalf::fds_written`] went: the position of the byte that it
    /// was written with, in [`MockWriteHalf::written_data`] (std only).
    #[cfg(feature = "std")]
    pub fn fd_positions(&self) -> &[usize] {
        &self.fd_positions
    }

    /// All credentials that have been written.
    #[cfg(all(feature = "std", target_os = "linux"))]
    pub fn credentials_written(&self) -> &[crate::connection::PassedCredentials] {
        &self.credentials_written
    }
}

impl Default for MockWriteHalf {
    fn default() -> Self {
        Self::new()
    }
}

impl WriteHalf for MockWriteHalf {
    async fn write(
        &mut self,
        buf: &[u8],
        #[cfg(feature = "std")] fds: &[impl std::os::fd::AsFd],
        #[cfg(all(feature = "std", target_os = "linux"))] credentials: Option<
            &crate::connection::PassedCredentials,
        >,
    ) -> crate::Result<usize> {
        if self.waits_for_other_tasks {
            wait_once().await;
        }
        if let Some(chunk) = self.chunk
            && self.room == 0
        {
            if self.stalls {
                core::future::pending::<()>().await;
            }
            wait_once().await;
            self.room = chunk;
        }
        let written = self.try_write(
            buf,
            #[cfg(feature = "std")]
            fds,
            #[cfg(all(feature = "std", target_os = "linux"))]
            credentials,
        )?;

        Ok(written.expect("the socket has room now"))
    }

    fn try_write(
        &mut self,
        buf: &[u8],
        #[cfg(feature = "std")] fds: &[impl std::os::fd::AsFd],
        #[cfg(all(feature = "std", target_os = "linux"))] credentials: Option<
            &crate::connection::PassedCredentials,
        >,
    ) -> crate::Result<Option<usize>> {
        let len = match self.chunk {
            Some(_) if self.room == 0 => return Ok(None),
            Some(_) => {
                let len = buf.len().min(self.room);
                self.room -= len;

                len
            }
            None => buf.len(),
        };

        #[cfg(feature = "std")]
        {
            let borrowed_fds: Vec<BorrowedFd<'_>> = fds.iter().map(|f| f.as_fd()).collect();

            if !borrowed_fds.is_empty() {
                // For testing, we duplicate the FDs to take ownership.
                // In real implementation, the OS would transfer them.
                let owned_fds: Vec<OwnedFd> = borrowed_fds
                    .iter()
                    .map(|fd| fd.try_clone_to_owned().map_err(crate::Error::Io))
                    .collect::<crate::Result<Vec<_>>>()?;
                self.fds_written.borrow_mut().push(owned_fds);
                self.raw_fds_written
                    .push(borrowed_fds.iter().map(AsRawFd::as_raw_fd).collect());
                self.fd_positions.push(self.written.len());
            }

            #[cfg(target_os = "linux")]
            if let Some(credentials) = credentials {
                // `PassedCredentials` doesn't implement `Clone`, so reconstruct from its fields.
                // This is fine for test-only code.
                self.credentials_written
                    .push(crate::connection::PassedCredentials::new(
                        credentials.unix_user_id(),
                        credentials.unix_primary_group_id(),
                        credentials.process_id(),
                    ));
            }
        }
        self.written.extend_from_slice(&buf[..len]);
        self.num_written.fetch_add(len, Relaxed);

        Ok(Some(len))
    }

    async fn flush(&mut self) -> crate::Result<()> {
        if self.waits_to_flush_again && self.flushed {
            wait_once().await;
        }
        self.flushed = true;

        Ok(())
    }

    #[cfg(feature = "std")]
    async fn wait_until_read(&mut self) -> crate::Result<()> {
        match self.peer {
            Peer::ReadsAtOnce => (),
            Peer::ReadsLate => wait_once().await,
            Peer::NeverReads => core::future::pending().await,
        }

        Ok(())
    }
}

/// When the peer of a mock socket reads what is written.
#[cfg(feature = "std")]
#[derive(Debug)]
enum Peer {
    ReadsAtOnce,
    ReadsLate,
    NeverReads,
}

/// Wait once, waking the task at once, as a write does for room in a socket that its peer makes
/// room in as it reads, and a read for data that its peer is about to write.
async fn wait_once() {
    let mut waited = false;
    core::future::poll_fn(|cx| {
        if waited {
            return core::task::Poll::Ready(());
        }
        waited = true;
        cx.waker().wake_by_ref();

        core::task::Poll::Pending
    })
    .await
}

/// Mock write half that asserts the expected write length.
///
/// This is useful for testing that writes are exactly the expected size.
/// In std mode, can also validate expected FD count.
#[derive(Debug)]
#[doc(hidden)]
pub struct TestWriteHalf {
    expected_len: usize,
    #[cfg(feature = "std")]
    expected_fd_count: Option<usize>,
    #[cfg(feature = "std")]
    write_count: usize,
}

impl TestWriteHalf {
    /// Create a new test write half that expects writes of the given length.
    #[cfg(not(feature = "std"))]
    pub fn new(expected_len: usize) -> Self {
        Self { expected_len }
    }

    /// Create a new test write half that expects writes of the given length (std version).
    #[cfg(feature = "std")]
    pub fn new(expected_len: usize) -> Self {
        Self {
            expected_len,
            expected_fd_count: None,
            write_count: 0,
        }
    }

    /// Create a new test write half expecting specific write length and FD count (std only).
    #[cfg(feature = "std")]
    pub fn new_with_fds(expected_len: usize, expected_fd_count: usize) -> Self {
        Self {
            expected_len,
            expected_fd_count: Some(expected_fd_count),
            write_count: 0,
        }
    }

    /// Get the number of writes performed (std only).
    #[cfg(feature = "std")]
    pub fn write_count(&self) -> usize {
        self.write_count
    }
}

impl WriteHalf for TestWriteHalf {
    async fn write(
        &mut self,
        buf: &[u8],
        #[cfg(feature = "std")] fds: &[impl std::os::fd::AsFd],
        #[cfg(all(feature = "std", target_os = "linux"))] _credentials: Option<
            &crate::connection::PassedCredentials,
        >,
    ) -> crate::Result<usize> {
        assert_eq!(buf.len(), self.expected_len);

        #[cfg(feature = "std")]
        {
            let fd_count = fds.len();
            if let Some(expected_count) = self.expected_fd_count {
                assert_eq!(fd_count, expected_count);
            } else {
                assert_eq!(fd_count, 0, "Expected no FDs to be passed");
            }

            self.write_count += 1;
        }

        Ok(buf.len())
    }
}

/// Mock write half that counts the number of write operations.
///
/// This is useful for testing pipelining behavior or write frequency.
#[derive(Debug)]
#[doc(hidden)]
pub struct CountingWriteHalf {
    count: usize,
}

impl Default for CountingWriteHalf {
    fn default() -> Self {
        Self::new()
    }
}

impl CountingWriteHalf {
    /// Create a new counting write half.
    pub fn new() -> Self {
        Self { count: 0 }
    }

    /// Get the number of write operations that have been performed.
    pub fn count(&self) -> usize {
        self.count
    }
}

impl WriteHalf for CountingWriteHalf {
    async fn write(
        &mut self,
        buf: &[u8],
        #[cfg(feature = "std")] _fds: &[impl std::os::fd::AsFd],
        #[cfg(all(feature = "std", target_os = "linux"))] _credentials: Option<
            &crate::connection::PassedCredentials,
        >,
    ) -> crate::Result<usize> {
        self.count += 1;
        Ok(buf.len())
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    #[tokio::test]
    async fn mock_socket_with_fds_basic() {
        use std::os::unix::net::UnixStream;

        let (r1, _w1) = UnixStream::pair().unwrap();
        let (r2, _w2) = UnixStream::pair().unwrap();

        let fds = vec![vec![r1.into()], vec![r2.into()]];
        let socket = MockSocket::new(&["test1", "test2"], fds);

        let (mut read, _write) = socket.split();

        let mut buf = [0u8; 10]; // Small buffer to force multiple reads
        let result = read.read(&mut buf).await.unwrap();
        assert!(result.bytes_read() > 0);
        assert_eq!(result.fds().len(), 1);

        let result = read.read(&mut buf).await.unwrap();
        assert!(result.bytes_read() > 0);
        assert_eq!(result.fds().len(), 1);
    }

    #[tokio::test]
    async fn mock_write_half_captures_fds() {
        use std::os::unix::net::UnixStream;

        let mut write = MockWriteHalf::new();

        let (r1, _w1) = UnixStream::pair().unwrap();
        let borrowed = r1.as_fd();

        write
            .write(
                b"test",
                &[borrowed],
                #[cfg(target_os = "linux")]
                None,
            )
            .await
            .unwrap();

        assert_eq!(write.written_data(), b"test");
        assert_eq!(write.fd_write_count(), 1);
        assert_eq!(write.fds_written().len(), 1);
        assert_eq!(write.fds_written()[0].len(), 1);
    }

    #[tokio::test]
    async fn write_all_writes_in_as_many_writes_as_it_takes() {
        use std::os::unix::net::UnixStream;

        let mut write = MockWriteHalf::new().writing_in_chunks(3);
        let (r1, _w1) = UnixStream::pair().unwrap();

        write
            .write_all(
                b"0123456789",
                &[r1.as_fd()],
                #[cfg(target_os = "linux")]
                None,
            )
            .await
            .unwrap();

        assert_eq!(write.written_data(), b"0123456789");
        // The file descriptors go with the first byte alone.
        assert_eq!(write.fd_positions(), [0]);
    }

    #[tokio::test]
    async fn test_write_half_validates_fd_count() {
        use std::os::unix::net::UnixStream;

        let mut write = TestWriteHalf::new_with_fds(4, 2);

        let (r1, _w1) = UnixStream::pair().unwrap();
        let (r2, _w2) = UnixStream::pair().unwrap();
        let borrowed = [r1.as_fd(), r2.as_fd()];

        write
            .write(
                b"test",
                &borrowed,
                #[cfg(target_os = "linux")]
                None,
            )
            .await
            .unwrap();

        assert_eq!(write.write_count(), 1);
    }

    #[tokio::test]
    #[should_panic(expected = "assertion `left == right` failed")]
    async fn test_write_half_panics_on_wrong_fd_count() {
        use std::os::unix::net::UnixStream;

        let mut write = TestWriteHalf::new_with_fds(4, 2);

        let (r1, _w1) = UnixStream::pair().unwrap();
        let borrowed = [r1.as_fd()];

        // This should panic because we expect 2 FDs but provide 1.
        write
            .write(
                b"test",
                &borrowed,
                #[cfg(target_os = "linux")]
                None,
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn mock_read_half_multiple_fds_per_read() {
        use std::os::unix::net::UnixStream;

        let (r1, _w1) = UnixStream::pair().unwrap();
        let (r2, _w2) = UnixStream::pair().unwrap();
        let (r3, _w3) = UnixStream::pair().unwrap();

        let fds = vec![vec![r1.into(), r2.into(), r3.into()]];
        let socket = MockSocket::new(&["test"], fds);

        let (mut read, _write) = socket.split();

        let mut buf = [0u8; 1024];
        let result = read.read(&mut buf).await.unwrap();
        assert!(result.bytes_read() > 0);
        assert_eq!(result.fds().len(), 3);
    }

    #[tokio::test]
    async fn mock_read_half_mixed_fd_and_no_fd_reads() {
        use std::os::unix::net::UnixStream;

        let (r1, _w1) = UnixStream::pair().unwrap();

        let fds = vec![vec![r1.into()], vec![]];
        let socket = MockSocket::new(&["test1", "test2"], fds);

        let (mut read, _write) = socket.split();

        let mut buf = [0u8; 10]; // Small buffer to force multiple reads

        let result = read.read(&mut buf).await.unwrap();
        assert!(result.bytes_read() > 0);
        assert!(!result.fds().is_empty());

        let result = read.read(&mut buf).await.unwrap();
        assert!(result.bytes_read() > 0);
        assert!(result.fds().is_empty());
    }
}
