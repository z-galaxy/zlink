//! Test chains of calls that don't fit the buffers of the socket, and whose replies don't either.

#![cfg(feature = "service")]

use std::{
    error::Error,
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    pin::pin,
    time::Duration,
};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::{select, time::timeout};
use zlink::{Call, Connection, Server, connection::Socket, introspect};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix::{bind, connect};
#[cfg(feature = "tokio")]
use zlink::tokio::unix::{bind, connect};
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix::{bind, connect};

/// A server reads no more calls while it waits for room for a reply, so if the client only wrote
/// its calls, it would wait for the server to read them, and the server for the client to read the
/// replies.
#[test_log::test(tokio::test)]
async fn large_chains_are_answered() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("large-chains.sock");
    let server = Server::new(bind(&path)?, EchoService(Echo));
    let client = async {
        let mut conn = connect(&path).await?;
        make_many_calls(&mut conn).await?;
        make_large_calls(&mut conn).await
    };

    select! {
        res = server.run() => res?,
        res = timeout(Duration::from_secs(60), client) => res??,
    }

    Ok(())
}

async fn make_many_calls<S>(conn: &mut Connection<S>) -> Result<(), Box<dyn Error>>
where
    S: Socket,
{
    let numbers = 0..10_000;

    let calls = numbers.clone().map(|n| Methods::Echo { n, text: "" });
    let mut replies = pin!(conn.chain_from_iter(calls)?.send::<Echoed, ()>().await?);
    for n in numbers {
        let (reply, _fds) = replies.next().await.unwrap()?;
        assert_eq!(reply.unwrap().into_parameters().unwrap().n, n);
    }

    Ok(())
}

/// Makes calls that are large, and whose replies are too, and come with a file descriptor each.
async fn make_large_calls<S>(conn: &mut Connection<S>) -> Result<(), Box<dyn Error>>
where
    S: Socket,
{
    let numbers = 0..50;
    let text = "a".repeat(64 * 1024);

    let calls = numbers
        .clone()
        .map(|n| Call::new(Methods::EchoWithFd { n, text: &text }).set_return_fds(true));
    let chain = conn.chain_from_iter::<Methods<'_>, _, _>(calls)?;
    let mut replies = pin!(chain.send::<Echoed, ()>().await?);
    for n in numbers {
        let (reply, fds) = replies.next().await.unwrap()?;
        let echoed = reply.unwrap().into_parameters().unwrap();
        assert_eq!((echoed.n, &echoed.text), (n, &text));
        let [fd] = fds.try_into().unwrap();
        let mut number = String::new();
        UnixStream::from(fd).read_to_string(&mut number)?;
        assert_eq!(number, n.to_string());
    }

    Ok(())
}

#[derive(zlink::Service)]
struct EchoService(Echo);

struct Echo;

#[zlink::interface("org.example.echo")]
impl Echo {
    async fn echo(&self, n: u32, text: String) -> Echoed {
        Echoed { n, text }
    }

    /// Echoes `n` and `text`, along with a file descriptor to read `n` from.
    #[zlink(return_fds)]
    async fn echo_with_fd(&self, n: u32, text: String) -> (Echoed, Vec<OwnedFd>) {
        let (read, mut write) = UnixStream::pair().unwrap();
        write!(write, "{n}").unwrap();

        (Echoed { n, text }, vec![read.into()])
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "method", content = "parameters")]
enum Methods<'m> {
    #[serde(rename = "org.example.echo.Echo")]
    Echo { n: u32, text: &'m str },
    #[serde(rename = "org.example.echo.EchoWithFd")]
    EchoWithFd { n: u32, text: &'m str },
}

#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct Echoed {
    n: u32,
    text: String,
}
