// Proxy methods that cannot fail, whose return type has their reply type where that of a method
// that can fail has a `Result<ReplyType, ErrorType>`.

use futures_util::{TryStreamExt, pin_mut, stream::Stream};
use serde::Deserialize;
use std::os::{fd::OwnedFd, unix::net::UnixStream};
use zlink::{
    Connection, proxy, reply::Infallible, test_utils::mock_socket::MockSocket, varlink_service,
};

#[proxy("org.example.Infallible")]
trait InfallibleProxy {
    async fn get_name(&mut self) -> zlink::Result<Name<'_>>;

    async fn get_count(&mut self) -> zlink::Result<Count>;

    async fn reset(&mut self) -> zlink::Result<()>;

    #[zlink(more)]
    async fn count(&mut self) -> zlink::Result<impl Stream<Item = zlink::Result<Count>>>;

    #[zlink(return_fds)]
    async fn open(&mut self) -> zlink::Result<(Count, Vec<OwnedFd>)>;

    #[zlink(more, return_fds)]
    async fn open_all(
        &mut self,
    ) -> zlink::Result<impl Stream<Item = zlink::Result<(Count, Vec<OwnedFd>)>>>;

    #[zlink(upgrade)]
    async fn download(&mut self) -> zlink::Result<Count>;
}

#[derive(Debug, Deserialize)]
struct Name<'a> {
    name: &'a str,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Count {
    count: u32,
}

#[tokio::test]
async fn replies() {
    let responses = [
        r#"{"parameters":{"name":"zlink"}}"#,
        r#"{"parameters":{"count":3}}"#,
        // A reply without parameters can have none, or an empty object of them, but no parameters
        // that aren't an object.
        r#"{}"#,
        r#"{"parameters":{}}"#,
        r#"{"parameters":false}"#,
    ];
    let mut conn = Connection::new(MockSocket::with_responses(&responses));

    assert_eq!(conn.get_name().await.unwrap().name, "zlink");
    assert_eq!(conn.get_count().await.unwrap(), Count { count: 3 });
    conn.reset().await.unwrap();
    conn.reset().await.unwrap();
    let error = conn.reset().await.unwrap_err();
    assert!(
        matches!(error, zlink::Error::Json(_)),
        "unexpected error: {error:?}"
    );
}

#[tokio::test]
async fn error_replies() {
    let responses = [
        r#"{"error":"org.example.Infallible.Overflow"}"#,
        r#"{"error":"org.varlink.service.MethodNotFound","parameters":{"method":"GetCount"}}"#,
        r#"{}"#,
        r#"{"parameters":{"count":3}}"#,
    ];
    let mut conn = Connection::new(MockSocket::with_responses(&responses));

    // Every error reply to a method that cannot fail is returned as the outer error.
    let error = conn.get_count().await.unwrap_err();
    let zlink::Error::UnknownErrorReply(name) = error else {
        panic!("unexpected error: {error:?}");
    };
    assert_eq!(name, "org.example.Infallible.Overflow");

    let error = conn.get_count().await.unwrap_err();
    let zlink::Error::VarlinkService(error) = error else {
        panic!("unexpected error: {error:?}");
    };
    assert!(matches!(
        error.inner(),
        varlink_service::Error::MethodNotFound { .. }
    ));

    let error = conn.get_count().await.unwrap_err();
    assert!(
        matches!(error, zlink::Error::MissingParameters),
        "unexpected error: {error:?}"
    );

    // The connection can still be used after them.
    assert_eq!(conn.get_count().await.unwrap(), Count { count: 3 });
}

#[tokio::test]
async fn streaming() {
    let responses = [
        r#"{"parameters":{"count":1},"continues":true}"#,
        r#"{"parameters":{"count":2},"continues":true}"#,
        r#"{"error":"org.example.Infallible.Overflow"}"#,
    ];
    let mut conn = Connection::new(MockSocket::with_responses(&responses));

    let replies = conn.count().await.unwrap();
    pin_mut!(replies);
    assert_eq!(replies.try_next().await.unwrap(), Some(Count { count: 1 }));
    assert_eq!(replies.try_next().await.unwrap(), Some(Count { count: 2 }));
    let error = replies.try_next().await.unwrap_err();
    let zlink::Error::UnknownErrorReply(name) = error else {
        panic!("unexpected error: {error:?}");
    };
    assert_eq!(name, "org.example.Infallible.Overflow");
}

#[tokio::test]
async fn returned_fds() {
    let (fd, _other_end) = UnixStream::pair().unwrap();
    let socket = MockSocket::new(&[r#"{"parameters":{"count":1}}"#], vec![vec![fd.into()]]);
    let mut conn = Connection::new(socket);

    let (count, fds) = conn.open().await.unwrap();
    assert_eq!(count, Count { count: 1 });
    assert_eq!(fds.len(), 1);
}

#[tokio::test]
async fn streaming_returned_fds() {
    let (fd1, _other_end1) = UnixStream::pair().unwrap();
    let (fd2, _other_end2) = UnixStream::pair().unwrap();
    let responses = [
        r#"{"parameters":{"count":1},"continues":true}"#,
        r#"{"parameters":{"count":2}}"#,
    ];
    let socket = MockSocket::new(&responses, vec![vec![fd1.into()], vec![fd2.into()]]);
    let mut conn = Connection::new(socket);

    let replies = conn.open_all().await.unwrap();
    pin_mut!(replies);
    let (count, fds) = replies.try_next().await.unwrap().unwrap();
    assert_eq!((count, fds.len()), (Count { count: 1 }, 1));
    let (count, fds) = replies.try_next().await.unwrap().unwrap();
    assert_eq!((count, fds.len()), (Count { count: 2 }, 1));
    assert!(replies.try_next().await.unwrap().is_none());
}

#[tokio::test]
async fn upgrade() {
    let reads: [&[u8]; 2] = [
        b"{\"error\":\"org.example.Infallible.Busy\"}\0",
        b"{\"parameters\":{\"count\":3}}\0raw",
    ];
    let mut conn = Connection::new(MockSocket::with_reads(&reads, vec![]));

    // An error reply refuses the upgrade, as it does for a method that can fail.
    let error = conn.download().await.unwrap_err();
    let zlink::Error::UnknownErrorReply(name) = error else {
        panic!("unexpected error: {error:?}");
    };
    assert_eq!(name, "org.example.Infallible.Busy");

    assert_eq!(conn.download().await.unwrap(), Count { count: 3 });
    let written = conn.write().write_half().written_data();
    let calls: Vec<serde_json::Value> = written
        .split(|byte| *byte == b'\0')
        .filter(|call| !call.is_empty())
        .map(|call| serde_json::from_slice(call).unwrap())
        .collect();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call["upgrade"] == true));
}

#[tokio::test]
async fn chain() {
    // The parameters of the replies to `get_count` and to `reset`, an empty object for the latter.
    // Serde tries untagged variants in order. Put `Empty` last because it ignores unknown fields
    // and would also match `{"count":1}`.
    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(untagged)]
    enum Replies {
        Count(Count),
        Empty(Empty),
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct Empty {}

    let responses = [
        r#"{"parameters":{"count":1}}"#,
        r#"{"error":"org.example.Infallible.Overflow"}"#,
        r#"{"parameters":{}}"#,
    ];
    let mut conn = Connection::new(MockSocket::with_responses(&responses));

    let replies = conn
        .chain_get_count()
        .unwrap()
        .get_count()
        .unwrap()
        .reset()
        .unwrap()
        .send::<Replies, Infallible>()
        .await
        .unwrap();
    pin_mut!(replies);

    let (reply, _fds) = replies.try_next().await.unwrap().unwrap();
    let Ok(reply) = reply;
    assert_eq!(
        reply.into_parameters(),
        Some(Replies::Count(Count { count: 1 }))
    );
    let error = replies.try_next().await.unwrap_err();
    assert!(
        matches!(error, zlink::Error::UnknownErrorReply(_)),
        "unexpected error: {error:?}"
    );
    let (reply, _fds) = replies.try_next().await.unwrap().unwrap();
    let Ok(reply) = reply;
    assert_eq!(reply.into_parameters(), Some(Replies::Empty(Empty {})));
    assert!(replies.try_next().await.unwrap().is_none());
}

#[proxy("org.example.Mixed")]
trait MixedProxy {
    async fn find_count(&mut self) -> zlink::Result<Result<Count, MixedError>>;

    async fn tally(&mut self) -> zlink::Result<Count>;
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "error")]
enum MixedError {
    #[serde(rename = "org.example.Mixed.NotFound")]
    NotFound,
}

#[tokio::test]
async fn mixed_chain() {
    // A chain decodes the error replies to all of its calls with the error type passed to `send`,
    // those to the calls of a method that cannot fail too.
    let responses = [
        r#"{"parameters":{"count":1}}"#,
        r#"{"error":"org.example.Mixed.NotFound"}"#,
        r#"{"error":"org.varlink.service.MethodNotFound","parameters":{"method":"Tally"}}"#,
        r#"{"error":"org.example.Mixed.Overflow"}"#,
        r#"{"parameters":{"count":5}}"#,
    ];
    let mut conn = Connection::new(MockSocket::with_responses(&responses));

    let replies = conn
        .chain_find_count()
        .unwrap()
        .tally()
        .unwrap()
        .tally()
        .unwrap()
        .tally()
        .unwrap()
        .tally()
        .unwrap()
        .send::<Count, MixedError>()
        .await
        .unwrap();
    pin_mut!(replies);

    let (reply, _fds) = replies.try_next().await.unwrap().unwrap();
    assert_eq!(reply.unwrap().into_parameters(), Some(Count { count: 1 }));
    // An error that the error type knows is an inner `Err`, even one to `tally`.
    let (reply, _fds) = replies.try_next().await.unwrap().unwrap();
    assert_eq!(reply.unwrap_err(), MixedError::NotFound);
    // An error of the `org.varlink.service` interface, and one that the error type doesn't know,
    // are outer errors.
    let error = replies.try_next().await.unwrap_err();
    assert!(
        matches!(error, zlink::Error::VarlinkService(_)),
        "unexpected error: {error:?}"
    );
    let error = replies.try_next().await.unwrap_err();
    assert!(
        matches!(error, zlink::Error::UnknownErrorReply(_)),
        "unexpected error: {error:?}"
    );
    let (reply, _fds) = replies.try_next().await.unwrap().unwrap();
    assert_eq!(reply.unwrap().into_parameters(), Some(Count { count: 5 }));
    assert!(replies.try_next().await.unwrap().is_none());
}

// A `macro_rules` macro passes a type on in an invisible group, which doesn't make a method that
// can fail into one that cannot, nor keeps the proxy macro from finding the reply type of one that
// cannot, whatever part of its return type the macro passes on.
macro_rules! grouped_proxy {
    ($result:ty, $reply:ty, $ret:ty, $item:ty) => {
        #[proxy("org.example.Grouped")]
        trait GroupedProxy {
            async fn get_grouped_count(&mut self) -> zlink::Result<$result>;

            async fn grouped_reset(&mut self) -> zlink::Result<$reply>;

            async fn get_grouped_total(&mut self) -> $ret;

            #[zlink(more)]
            async fn grouped_counts(&mut self) -> zlink::Result<impl Stream<Item = $item>>;
        }
    };
}

grouped_proxy!(
    Result<Count, GroupedError>,
    (),
    zlink::Result<Count>,
    zlink::Result<Count>
);

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "error")]
enum GroupedError {
    #[serde(rename = "org.example.Grouped.Overflow")]
    Overflow,
}

#[tokio::test]
async fn grouped_result() {
    let responses = [
        r#"{"error":"org.example.Grouped.Overflow"}"#,
        r#"{}"#,
        r#"{"parameters":{}}"#,
        r#"{"parameters":{"count":1}}"#,
        r#"{"continues":true,"parameters":{"count":2}}"#,
        r#"{"parameters":{"count":3}}"#,
    ];
    let mut conn = Connection::new(MockSocket::with_responses(&responses));

    let result = conn.get_grouped_count().await.unwrap();
    assert_eq!(result, Err(GroupedError::Overflow));
    // A grouped `()` is still `()`, which takes a reply without parameters, as an empty object too.
    conn.grouped_reset().await.unwrap();
    conn.grouped_reset().await.unwrap();
    // The whole return type of a method that cannot fail, and the item of the stream of one.
    assert_eq!(conn.get_grouped_total().await.unwrap(), Count { count: 1 });
    let counts = conn.grouped_counts().await.unwrap();
    pin_mut!(counts);
    let counts: Vec<_> = counts.try_collect().await.unwrap();
    assert_eq!(counts, [Count { count: 2 }, Count { count: 3 }]);
}
