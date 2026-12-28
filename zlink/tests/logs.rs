//! Test that clients can't make the servers log warnings. Warnings are about problems of the
//! service or its host.

#![cfg(all(feature = "service", feature = "tracing"))]

mod server_utils;

use std::{
    error::Error,
    io::{self, Write},
    path::Path,
    sync::{Arc, Mutex},
};

use futures_util::{Stream, stream};
use server_utils::{QUIET, with_server};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    time::sleep,
};
use tracing_subscriber::{filter::LevelFilter, util::SubscriberInitExt};
use zlink::{MultiServer, Reply, Server, introspect};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix::bind;
#[cfg(feature = "tokio")]
use zlink::tokio::unix::bind;
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix::bind;

#[tokio::test]
async fn clients_cause_no_warnings() -> Result<(), Box<dyn Error>> {
    let log = Log::default();
    let writer = log.clone();
    let _logging = tracing_subscriber::fmt()
        .with_max_level(LevelFilter::WARN)
        .with_writer(move || writer.clone())
        .set_default();

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("server.sock");
    let server = Server::new(bind(&path)?, TextService(Text));
    let with_one = with_server(server.run(), run_clients(&path));
    let multi_path = dir.path().join("multi-server.sock");
    let server = MultiServer::new(bind(&multi_path)?, |_: &mut _| TextService(Text));
    let with_multi = with_server(server.run(), run_clients(&multi_path));
    tokio::try_join!(with_one, with_multi)?;

    let log = log.0.lock().unwrap();
    assert!(log.is_empty(), "{}", String::from_utf8_lossy(&log));

    Ok(())
}

/// Have clients do what they shouldn't, each on a connection of its own.
async fn run_clients(path: &Path) -> Result<(), Box<dyn Error>> {
    let write = "{\"method\":\"org.example.text.Write\",\"parameters\":{\"len\":4}";
    let messages = [
        // They leave before they get the reply or the replies.
        format!("{write}}}\0"),
        "{\"method\":\"org.example.text.Repeat\",\"more\":true}\0".into(),
        // They leave in the middle of a message.
        write.into(),
        // They ask for what the service doesn't have, or break the protocol.
        format!("{write},\"upgrade\":true}}\0"),
        "{\"method\":\"org.example.text.Read\"}\0".into(),
        "{}\0".into(),
        "text\0".into(),
        "\0".into(),
    ];
    for message in messages {
        UnixStream::connect(path)
            .await?
            .write_all(message.as_bytes())
            .await?;
    }
    {
        // This one leaves once it got the start of a reply that is too large for the socket.
        let mut client = UnixStream::connect(path).await?;
        let call = "{\"method\":\"org.example.text.Write\",\"parameters\":{\"len\":10000000}}\0";
        client.write_all(call.as_bytes()).await?;
        client.read_exact(&mut [0; 1000]).await?;
    }
    sleep(QUIET).await;

    // The server still replies to the one that comes after them.
    let mut client = UnixStream::connect(path).await?;
    client.write_all(format!("{write}}}\0").as_bytes()).await?;
    let mut reply = [0; b"{\"parameters\":{\"text\":\"aaaa\"}}\0".len()];
    client.read_exact(&mut reply).await?;
    assert_eq!(&reply, b"{\"parameters\":{\"text\":\"aaaa\"}}\0");

    Ok(())
}

#[derive(zlink::Service)]
struct TextService(Text);

struct Text;

#[zlink::interface("org.example.text")]
impl Text {
    async fn write(&self, len: usize) -> Written {
        Written {
            text: "a".repeat(len),
        }
    }

    #[zlink(more)]
    async fn repeat(&self, _more: bool) -> impl Stream<Item = Reply<Written>> + Unpin + use<> {
        stream::repeat_with(|| {
            let written = Written { text: "a".into() };

            Reply::new(Some(written)).set_continues(Some(true))
        })
    }
}

#[derive(Debug, serde::Serialize, introspect::Type)]
struct Written {
    text: String,
}

/// What was logged.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);

        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
