//! Test that file descriptors reach a service only if it takes them: its server has the sockets of
//! a service that takes none refuse them, where the kernel can, and the connections of a service
//! that takes some receive them.

#![cfg(all(feature = "service", feature = "proxy"))]

use std::{
    error::Error,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream as StdUnixStream,
    },
};

use serde::{Deserialize, Serialize};
#[cfg(target_os = "linux")]
use zlink::test_utils::fds::check_refused;
use zlink::{
    Call, Connection, MultiServer, Server, introspect,
    test_utils::fds::{fd, peer_closed},
    unix_utils,
};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix::{Stream, bind, connect};
#[cfg(feature = "tokio")]
use zlink::tokio::unix::{Stream, bind, connect};
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix::{bind, connect};
// The shared flavour of zruntime's, as a std socket becomes a stream of either.
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
type Stream = zlink::zruntime::unix::Stream;

/// The listener of a service that takes no file descriptors refuses them: so do the sockets of the
/// connections that it accepts.
#[test_log::test(tokio::test)]
async fn listener_of_a_service_that_takes_none_refuses_them() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("refuses.sock");
    let server = Server::new(bind(&path)?, Refuses(NoFds));

    tokio::select! {
        // The server sets its listener up as it starts, so it starts before the client connects.
        biased;
        res = server.run() => res?,
        res = async { send_refused_fd(&mut connect(&path).await?).await } => res?,
    }

    Ok(())
}

/// So does a connection that the server is given, which may come from a server whose service took
/// some.
#[test_log::test(tokio::test)]
async fn given_connection_of_a_service_that_takes_none_refuses_them() -> Result<(), Box<dyn Error>>
{
    let dir = tempfile::tempdir()?;
    let (ours, theirs) = StdUnixStream::pair()?;
    let mut client = Connection::new(Stream::try_from(ours)?);
    let theirs = Connection::new(Stream::try_from(theirs)?);
    let server = Server::new(bind(dir.path().join("unused.sock"))?, Refuses(NoFds))
        .with_connections([theirs]);

    tokio::select! {
        biased;
        res = server.run() => res?,
        res = send_refused_fd(&mut client) => res?,
    }

    Ok(())
}

/// A connection that a server is given receives file descriptors if its service takes them,
/// whatever it was set to.
#[test_log::test(tokio::test)]
async fn given_connection_of_a_service_that_takes_some_receives_them() -> Result<(), Box<dyn Error>>
{
    let dir = tempfile::tempdir()?;
    let (ours, theirs) = StdUnixStream::pair()?;
    let mut client = Connection::new(Stream::try_from(ours)?);
    let theirs = Connection::new(Stream::try_from(theirs)?);
    assert!(!theirs.read().receives_fds());
    let server = Server::new(bind(dir.path().join("unused.sock"))?, Takes(SomeFds))
        .with_connections([theirs]);

    tokio::select! {
        biased;
        res = server.run() => res?,
        res = client.count(vec![fd(), fd()]) => assert_eq!(res?.unwrap().count, 2),
    }

    Ok(())
}

/// The connections of a server that serves each with a service of its own are set up the same way.
#[test_log::test(tokio::test)]
async fn multi_server_sets_its_connections_up_as_its_service_takes_fds()
-> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("refuses.sock");
    let server = MultiServer::new(bind(&path)?, |_: &mut Connection<Stream>| Refuses(NoFds));

    tokio::select! {
        biased;
        res = server.run() => res?,
        res = async { send_refused_fd(&mut connect(&path).await?).await } => res?,
    }

    let (ours, theirs) = StdUnixStream::pair()?;
    let mut client = Connection::new(Stream::try_from(ours)?);
    let theirs = Connection::new(Stream::try_from(theirs)?);
    let server = MultiServer::new(bind(dir.path().join("takes.sock"))?, |_: &mut _| {
        Takes(SomeFds)
    })
    .with_connections([(theirs, Takes(SomeFds))]);

    tokio::select! {
        biased;
        res = server.run() => res?,
        res = client.count(vec![fd()]) => assert_eq!(res?.unwrap().count, 1),
    }

    Ok(())
}

/// Send `count` along with a file descriptor over `conn`, whose peer refuses it where the kernel
/// can, and without one then: the call is served either way, and the file descriptor doesn't stay
/// open in the server.
async fn send_refused_fd(conn: &mut Connection<Stream>) -> Result<(), Box<dyn Error>> {
    let call = [&br#"{"method":"org.example.fds.Count"}"#[..], b"\0"].concat();
    // Only the end of the pair that was sent is closed with the scope.
    let (kept, refused) = {
        let (sent, kept) = StdUnixStream::pair()?;
        let result = unix_utils::sendmsg(
            conn.write().write_half(),
            &call,
            &[sent.as_fd()],
            #[cfg(target_os = "linux")]
            None,
        );
        #[cfg(target_os = "linux")]
        let refused = result.is_err();
        #[cfg(target_os = "linux")]
        check_refused(result);
        #[cfg(not(target_os = "linux"))]
        let refused = {
            result?;
            false
        };

        (kept, refused)
    };
    if refused {
        conn.send_call(&Call::new(Methods::Count), vec![]).await?;
    }
    let (reply, fds) = conn.receive_reply::<Counted, CountError>().await?;
    assert_eq!(reply.unwrap().into_parameters().unwrap().count, 0);
    assert!(fds.is_empty());
    assert!(peer_closed(&kept));

    Ok(())
}

#[derive(zlink::Service)]
struct Refuses(NoFds);

#[derive(zlink::Service)]
struct Takes(SomeFds);

/// Counts the file descriptors of a call, which it takes none of.
struct NoFds;

#[zlink::interface("org.example.fds")]
impl NoFds {
    async fn count(&self) -> Counted {
        Counted { count: 0 }
    }
}

/// Counts the file descriptors of a call.
struct SomeFds;

#[zlink::interface("org.example.fds")]
impl SomeFds {
    async fn count(&self, #[zlink(fds)] fds: Vec<OwnedFd>) -> Counted {
        Counted {
            count: fds.len() as u32,
        }
    }
}

#[zlink::proxy("org.example.fds")]
trait FdsProxy {
    async fn count(
        &mut self,
        #[zlink(fds)] fds: Vec<OwnedFd>,
    ) -> zlink::Result<Result<Counted, CountError>>;
}

#[derive(Debug, Serialize)]
#[serde(tag = "method")]
enum Methods {
    #[serde(rename = "org.example.fds.Count")]
    Count,
}

#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct Counted {
    count: u32,
}

#[derive(Debug, zlink::ReplyError)]
#[zlink(interface = "org.example.fds")]
enum CountError {}
