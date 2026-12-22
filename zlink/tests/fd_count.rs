//! Test that a call that comes with more or fewer file descriptors than its method expects gets
//! `InvalidParameter`, which names the parameter that references them, and that the file
//! descriptors that it came with are closed: a method that takes a fixed number of them, as an
//! array, is called with exactly as many, and one that takes a `Vec` returns the error itself.

#![cfg(feature = "service")]

use std::{
    error::Error,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream as StdUnixStream,
    },
};

use futures_util::stream;
use serde::{Deserialize, Serialize};
use zlink::{
    Connection, Reply, Server, connection::PeerInfo, introspect, test_utils::fds::peer_closed,
    unix_utils, varlink_service,
};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix::{Stream, bind};
#[cfg(feature = "tokio")]
use zlink::tokio::unix::{Stream, bind};
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix::bind;
// The shared flavour of zruntime's, as a std socket becomes a stream of either.
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
type Stream = zlink::zruntime::unix::Stream;

/// Both kinds of methods, those that the macro calls and those whose bodies it inlines, as it does
/// those with a `#[zlink(peer_info)]` parameter, name the first parameter that they mark with
/// `#[zlink(fd_index)]`, as it's named on the wire, which `rename` sets, whether they take an array
/// or an alias of one. The methods that take a `Vec` return the error through their error type, one
/// of them as the item of its stream, and the client receives it like any other error of
/// `org.varlink.service`. The calls are valid but for the number of file descriptors that they come
/// with. The connection is served on after a refused call.
#[test_log::test(tokio::test)]
async fn calls_with_another_number_of_fds_get_invalid_parameter() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let (ours, theirs) = StdUnixStream::pair()?;
    let mut client = Connection::new(Stream::try_from(ours)?);
    let theirs = Connection::new(Stream::try_from(theirs)?);
    let server =
        Server::new(bind(dir.path().join("unused.sock"))?, Fixed(Pairs)).with_connections([theirs]);

    tokio::select! {
        biased;
        res = server.run() => res?,
        res = async {
            for (method, parameters, parameter) in [
                ("Pair", r#"{"first":0,"second":1}"#, "first"),
                ("PairFrom", r#"{"first":0,"pairedWith":1}"#, "pairedWith"),
                ("PairList", r#"{"indexes":[0,1]}"#, "indexes"),
                ("PairStream", r#"{"indexes":[0,1]}"#, "indexes"),
            ] {
                for count in [0, 1, 3] {
                    let kept = send_call(&client, method, parameters, count)?;
                    let error = client.receive_reply::<Paired, PairError>().await.unwrap_err();
                    let zlink::Error::VarlinkService(error) = error else {
                        panic!("unexpected error: {error:?}");
                    };
                    let varlink_service::Error::InvalidParameter { parameter: p } = error.inner()
                    else {
                        panic!("unexpected error: {error:?}");
                    };
                    assert_eq!(p, parameter);
                    assert!(kept.iter().all(peer_closed));
                }

                send_call(&client, method, parameters, 2)?;
                let (reply, _) = client.receive_reply::<Paired, PairError>().await?;
                let paired = reply.unwrap().into_parameters().unwrap();
                assert_eq!(
                    paired,
                    Paired {
                        count: 2,
                        first: 0,
                        second: 1,
                    }
                );
            }

            Ok::<_, Box<dyn Error>>(())
        } => res?,
    }

    Ok(())
}

/// Send a call of `method`, with `parameters`, over `conn` along with `count` file descriptors,
/// each one end of a pair of sockets, and return the other ends, whose peers are closed once every
/// copy of the ends that were sent is (see [`peer_closed`]).
fn send_call(
    conn: &Connection<Stream>,
    method: &str,
    parameters: &str,
    count: usize,
) -> Result<Vec<StdUnixStream>, Box<dyn Error>> {
    let call = format!(r#"{{"method":"org.example.pairs.{method}","parameters":{parameters}}}"#);
    let call = [call.as_bytes(), b"\0"].concat();
    let pairs = (0..count)
        .map(|_| StdUnixStream::pair())
        .collect::<Result<Vec<_>, _>>()?;
    let (sent, kept): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
    let fds: Vec<_> = sent.iter().map(AsFd::as_fd).collect();
    unix_utils::sendmsg(
        conn.write().write_half(),
        &call,
        &fds,
        #[cfg(target_os = "linux")]
        None,
    )?;

    Ok(kept)
}

#[derive(zlink::Service)]
struct Fixed(Pairs);

/// Counts the file descriptors of a call that comes with two of them, which its parameters
/// reference by their indexes, and replies with the indexes.
struct Pairs;

#[zlink::interface("org.example.pairs")]
impl<Sock> Pairs {
    async fn pair(
        &self,
        #[zlink(fd_index)] first: u32,
        #[zlink(fd_index)] second: u32,
        #[zlink(fds)] fds: [OwnedFd; 2],
    ) -> Paired {
        Paired {
            count: fds.len() as u32,
            first,
            second,
        }
    }

    async fn pair_from(
        &self,
        #[zlink(peer_info)] _peer: PeerInfo<'_, Sock>,
        first: u32,
        #[zlink(fd_index, rename = "pairedWith")] second: u32,
        #[zlink(fds)] files: Pair,
    ) -> Paired {
        Paired {
            count: files.len() as u32,
            first,
            second,
        }
    }

    async fn pair_list(
        &self,
        indexes: Vec<u32>,
        #[zlink(fds)] fds: Vec<OwnedFd>,
    ) -> Result<Paired, PairError> {
        Paired::with_indexes(&indexes, &fds)
    }

    #[zlink(more)]
    async fn pair_stream(
        &self,
        _more: bool,
        indexes: Vec<u32>,
        #[zlink(fds)] fds: Vec<OwnedFd>,
    ) -> impl stream::Stream<Item = Result<Reply<Paired>, PairError>> + Unpin {
        let paired = Paired::with_indexes(&indexes, &fds);

        stream::iter([paired.map(|paired| Reply::new(Some(paired)).set_continues(Some(false)))])
    }
}

/// The file descriptors of a call to a method that takes two of them.
type Pair = [OwnedFd; 2];

#[derive(Debug, PartialEq, Serialize, Deserialize, introspect::Type)]
struct Paired {
    count: u32,
    first: u32,
    second: u32,
}

impl Paired {
    /// The reply to a call that comes with a file descriptor for each of the two `indexes`.
    fn with_indexes(indexes: &[u32], fds: &[OwnedFd]) -> Result<Self, PairError> {
        if fds.len() != indexes.len() {
            let parameter = "indexes".into();
            return Err(varlink_service::Error::InvalidParameter { parameter }.into());
        }

        Ok(Self {
            count: fds.len() as u32,
            first: indexes[0],
            second: indexes[1],
        })
    }
}

#[derive(Debug, zlink::ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.example.pairs")]
enum PairError {
    #[zlink(varlink_service)]
    Service(varlink_service::Error<'static>),
}
