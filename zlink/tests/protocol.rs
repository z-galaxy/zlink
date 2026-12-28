//! Test the Varlink protocol on the wire, as the specification (UAPI.20) has a service speak it.

#![cfg(feature = "service")]

use std::{
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
};

use futures_util::{Stream, stream};
use serde::Serialize;
use tokio::select;
use zlink::{Reply, Server, introspect};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix::bind;
#[cfg(feature = "tokio")]
use zlink::tokio::unix::bind;
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix::bind;

#[test_log::test(tokio::test)]
async fn replies_to_calls_without_more_have_no_continues() {
    let replies = replies(&[
        r#"{"method":"org.example.probe.Add","parameters":{"a":1,"b":2}}"#,
        // A method that streams its replies gives the first one alone.
        r#"{"method":"org.example.probe.Ticks"}"#,
        r#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4}}"#,
    ])
    .await;
    assert_eq!(
        replies,
        [
            r#"{"parameters":{"sum":3}}"#,
            r#"{"parameters":{"tick":1}}"#,
            r#"{"parameters":{"sum":7}}"#,
        ]
    );
}

#[test_log::test(tokio::test)]
async fn calls_with_more_get_all_their_replies() {
    let replies = replies(&[
        r#"{"method":"org.example.probe.Ticks","more":true}"#,
        r#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4}}"#,
    ])
    .await;
    assert_eq!(
        replies,
        [
            r#"{"parameters":{"tick":1},"continues":true}"#,
            r#"{"parameters":{"tick":2},"continues":true}"#,
            r#"{"parameters":{"tick":3},"continues":false}"#,
            r#"{"parameters":{"sum":7}}"#,
        ]
    );
}

#[test_log::test(tokio::test)]
async fn oneway_calls_get_no_replies() {
    // So the reply after them is the one to the next call.
    let replies = replies(&[
        r#"{"method":"org.example.probe.Ticks","oneway":true}"#,
        r#"{"method":"org.example.probe.Add","parameters":{"a":5,"b":5},"oneway":true}"#,
        r#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4}}"#,
    ])
    .await;
    assert_eq!(replies, [r#"{"parameters":{"sum":7}}"#]);
}

#[test_log::test(tokio::test)]
async fn null_flags_are_absent_ones() {
    let replies = replies(&[
        r#"{"method":"org.example.probe.Ticks","more":null}"#,
        r#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4},"oneway":null}"#,
    ])
    .await;
    assert_eq!(
        replies,
        [
            r#"{"parameters":{"tick":1}}"#,
            r#"{"parameters":{"sum":7}}"#
        ]
    );
}

#[test_log::test(tokio::test)]
async fn calls_with_invalid_parameters_get_an_error() {
    let replies = replies(&[
        // Of the wrong type, missing, out of range and unknown.
        r#"{"method":"org.example.probe.Add","parameters":{"a":"x","b":2}}"#,
        r#"{"method":"org.example.probe.Add","parameters":{"a":1}}"#,
        r#"{"method":"org.example.probe.Add","parameters":{"a":18446744073709551615,"b":0}}"#,
        r#"{"method":"org.example.probe.Add","parameters":{"a":1,"b":2,"c":3}}"#,
        r#"{"method":"org.example.probe.Nothing","parameters":{"x":1}}"#,
        // Those of `org.varlink.service` too.
        r#"{"method":"org.varlink.service.GetInfo","parameters":{"x":1}}"#,
        r#"{"method":"org.varlink.service.GetInterfaceDescription"}"#,
        concat!(
            r#"{"method":"org.varlink.service.GetInterfaceDescription","#,
            r#""parameters":{"interface":"org.example.probe","x":1}}"#
        ),
        // A call that asks for more replies gets the error alone, and a oneway one gets none.
        r#"{"method":"org.example.probe.Ticks","parameters":{"x":1},"more":true}"#,
        r#"{"method":"org.example.probe.Add","parameters":{"a":"x","b":2},"oneway":true}"#,
        // The connection is served on.
        r#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4}}"#,
    ])
    .await;
    let invalid = |parameter| {
        format!(
            concat!(
                r#"{{"error":"org.varlink.service.InvalidParameter","#,
                r#""parameters":{{"parameter":"{}"}}}}"#
            ),
            parameter
        )
    };
    assert_eq!(
        replies,
        [
            invalid("a"),
            invalid("b"),
            invalid("a"),
            invalid("c"),
            invalid("x"),
            invalid("x"),
            invalid("interface"),
            invalid("x"),
            invalid("x"),
            String::from(r#"{"parameters":{"sum":7}}"#),
        ]
    );
}

#[test_log::test(tokio::test)]
async fn calls_to_unknown_interfaces_and_methods_get_an_error() {
    let replies = replies(&[
        r#"{"method":"org.example.nope.Add"}"#,
        r#"{"method":"org.example.probe.Nope"}"#,
    ])
    .await;
    assert_eq!(
        replies,
        [
            concat!(
                r#"{"error":"org.varlink.service.InterfaceNotFound","#,
                r#""parameters":{"interface":"org.example.nope"}}"#
            ),
            concat!(
                r#"{"error":"org.varlink.service.MethodNotFound","#,
                r#""parameters":{"method":"org.example.probe.Nope"}}"#
            ),
        ]
    );
}

#[test_log::test(tokio::test)]
async fn vendor_extensions_are_ignored() {
    let replies = replies(&[
        r#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4},"org.example.x":[1]}"#,
        r#"{"org.example.x":[1],"method":"org.example.probe.Add","parameters":{"a":3,"b":4}}"#,
        r#"{"method":"org.varlink.service.GetInfo","org.example.x":{}}"#,
    ])
    .await;
    assert_eq!(replies[..2], [r#"{"parameters":{"sum":7}}"#; 2]);
    let interfaces = r#""interfaces":["org.example.probe","org.varlink.service"]"#;
    assert!(replies[2].contains(interfaces), "{replies:?}");
}

#[test_log::test(tokio::test)]
async fn malformed_calls_close_the_connection() {
    let add: &[u8] = br#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4}}"#;
    for malformed in [
        &br#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4}"#[..],
        br#"[]"#,
        br#"{"parameters":{"a":3,"b":4}}"#,
        // With a member that the specification doesn't define.
        br#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4},"extra":1}"#,
        // With more than one flag set, or a flag that isn't a boolean.
        br#"{"method":"org.example.probe.Ticks","oneway":true,"more":true}"#,
        br#"{"method":"org.example.probe.Ticks","more":1}"#,
        // With invalid UTF-8, even in what the service ignores.
        b"{\"method\":\"org.example.probe.Ticks\",\"org.example.x\":\"\xff\"}",
    ] {
        let replies = replies(&[add, malformed, add]).await;
        assert_eq!(
            replies,
            [r#"{"parameters":{"sum":7}}"#],
            "{}",
            String::from_utf8_lossy(malformed)
        );
    }
}

#[test_log::test(tokio::test)]
async fn calls_of_more_than_16_mib_close_the_connection() {
    let add = r#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4}}"#;
    let max_size = 16 * 1024 * 1024;
    for (size, num_replies) in [(max_size, 3), (max_size + 1, 1)] {
        // The rest is whitespace, and the NUL byte that ends the call.
        let large = add.to_string() + &" ".repeat(size - add.len() - 1);
        let replies = replies(&[add, &large, add]).await;
        assert_eq!(replies, vec![r#"{"parameters":{"sum":7}}"#; num_replies]);
    }
}

#[test_log::test(tokio::test)]
async fn replies_with_non_finite_floats_close_the_connection() {
    // JSON can't represent such a float, which the service is to send no `null` for either.
    let replies = replies(&[
        r#"{"method":"org.example.probe.NotANumber"}"#,
        r#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4}}"#,
    ])
    .await;
    assert_eq!(replies, Vec::<String>::new());
}

#[test_log::test(tokio::test)]
async fn replies_that_end_without_the_final_one_close_the_connection() {
    // Nothing else would tell the client that no reply follows.
    let replies = replies(&[
        r#"{"method":"org.example.probe.Unfinished","more":true}"#,
        r#"{"method":"org.example.probe.Add","parameters":{"a":3,"b":4}}"#,
    ])
    .await;
    assert_eq!(replies, [r#"{"parameters":{"tick":1},"continues":true}"#]);
}

/// The replies to `calls`, written all at once to a connection to the probe service, which sends
/// them until it closes the connection, as it does once the client closed its end, at the latest.
async fn replies<Call>(calls: &[Call]) -> Vec<String>
where
    Call: AsRef<[u8]>,
{
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("probe.sock");
    let server = Server::new(bind(&socket_path).unwrap(), ProbeService { probe: Probe });
    let calls: Vec<u8> = calls
        .iter()
        .flat_map(|call| [call.as_ref(), b"\0"].concat())
        .collect();
    let client = tokio::task::spawn_blocking(move || {
        let mut stream = UnixStream::connect(&socket_path).unwrap();
        // These fail if the service closes the connection before it read all of the calls.
        let _ = stream.write_all(&calls);
        let _ = stream.shutdown(Shutdown::Write);
        read_to_close(&mut stream)
    });
    let replies = select! {
        res = server.run() => panic!("the server stopped: {res:?}"),
        replies = client => replies.unwrap(),
    };

    let mut replies: Vec<_> = replies
        .split(|b| *b == b'\0')
        .map(|reply| String::from_utf8(reply.to_vec()).unwrap())
        .collect();
    // What follows the last NUL byte, which nothing does if every reply came in full.
    assert_eq!(replies.pop().as_deref(), Some(""));

    replies
}

/// All that comes over `stream` until the peer closes it.
fn read_to_close(stream: &mut UnixStream) -> Vec<u8> {
    let mut data = Vec::new();
    let mut buf = [0; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return data,
            Ok(len) => data.extend_from_slice(&buf[..len]),
            // A peer that closes with calls of ours unread resets the connection, once all that it
            // sent was read.
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => return data,
            Err(e) => panic!("failed to read from the service: {e}"),
        }
    }
}

#[derive(zlink::Service)]
struct ProbeService {
    probe: Probe,
}

struct Probe;

#[zlink::interface("org.example.probe")]
impl Probe {
    async fn add(&self, a: i64, b: i64) -> Sum {
        Sum { sum: a + b }
    }

    async fn nothing(&self) {}

    /// Replies with a float that JSON can't represent.
    async fn not_a_number(&self) -> Measure {
        Measure { value: f64::NAN }
    }

    /// Streams three ticks, whether the call set `more` or not.
    #[zlink(more)]
    async fn ticks(&self, _more: bool) -> impl Stream<Item = Reply<Tick>> + Unpin {
        stream::iter(
            (1..=3).map(|tick| Reply::new(Some(Tick { tick })).set_continues(Some(tick < 3))),
        )
    }

    /// Streams a tick that says that more follow, and then ends.
    #[zlink(more)]
    async fn unfinished(&self, _more: bool) -> impl Stream<Item = Reply<Tick>> + Unpin {
        stream::iter([Reply::new(Some(Tick { tick: 1 })).set_continues(Some(true))])
    }
}

#[derive(Debug, Serialize, introspect::Type)]
struct Sum {
    sum: i64,
}

#[derive(Debug, Serialize, introspect::Type)]
struct Tick {
    tick: u32,
}

#[derive(Debug, Serialize, introspect::Type)]
struct Measure {
    value: f64,
}
