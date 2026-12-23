//! Tests for interfaces whose streaming methods reply with different types that share a name.

use std::option;

use futures_util::{Stream, StreamExt, stream};
use serde::Serialize;
use zlink::{
    Call, Connection, Reply, introspect,
    service::{Interface, MethodReply},
    test_utils::mock_socket::MockSocket,
};

#[tokio::test]
async fn types_of_one_name_keep_apart() {
    check(&mut Boxed).await;
}

#[tokio::test]
async fn types_of_one_name_keep_apart_in_concrete_streams() {
    check(&mut Concrete).await;
}

/// Check that each of the methods of `interface` replies with its own type.
async fn check<I>(interface: &mut I)
where
    I: Interface<MockSocket>,
{
    for (method, expected) in [
        ("WatchFiles", r#"{"path":"/etc/hosts"}"#),
        ("WatchUsers", r#"{"name":"alice"}"#),
        ("WatchLogs", r#"{"path":"/var/log/syslog"}"#),
    ] {
        let json = format!(r#"{{"method":"org.example.watch.{method}","more":true}}"#);
        let method: I::MethodCall<'_> = serde_json::from_str(&json).unwrap();
        let call = Call::new(&method).set_more(true);
        let mut conn = Connection::new(MockSocket::with_responses(&[]));
        let mut state = ();
        let (reply, _fds) = interface
            .handle(&mut state, call, conn.peer_info(), Vec::new())
            .await;
        let MethodReply::Multi(mut replies) = reply else {
            panic!("{json} got no stream of replies");
        };
        let (reply, _fds) = replies.next().await.unwrap();
        let reply = reply.unwrap();
        let params = serde_json::to_string(reply.parameters().unwrap()).unwrap();
        assert_eq!(params, expected, "{json}");
    }
}

mod files {
    use super::*;

    #[derive(Debug, Serialize, introspect::Type)]
    pub struct Event {
        pub path: &'static str,
    }
}

mod users {
    use super::*;

    #[derive(Debug, Serialize, introspect::Type)]
    pub struct Event {
        pub name: &'static str,
    }
}

struct Boxed;

#[zlink::interface("org.example.watch")]
impl Boxed {
    #[zlink(more)]
    async fn watch_files(&self, _more: bool) -> impl Stream<Item = Reply<files::Event>> + Unpin {
        once(files::Event { path: "/etc/hosts" })
    }

    #[zlink(more)]
    async fn watch_users(&self, _more: bool) -> impl Stream<Item = Reply<users::Event>> + Unpin {
        once(users::Event { name: "alice" })
    }

    // The type of `watch_files` by another path.
    #[zlink(more)]
    async fn watch_logs(
        &self,
        _more: bool,
    ) -> impl Stream<Item = Reply<self::files::Event>> + Unpin {
        once(files::Event {
            path: "/var/log/syslog",
        })
    }
}

struct Concrete;

#[zlink::interface("org.example.watch")]
impl Concrete {
    #[zlink(more)]
    async fn watch_files(&self, _more: bool) -> Once<files::Event> {
        once(files::Event { path: "/etc/hosts" })
    }

    #[zlink(more)]
    async fn watch_users(&self, _more: bool) -> Once<users::Event> {
        once(users::Event { name: "alice" })
    }

    // The type of `watch_files` by another path.
    #[zlink(more)]
    async fn watch_logs(&self, _more: bool) -> Once<self::files::Event> {
        once(files::Event {
            path: "/var/log/syslog",
        })
    }
}

/// A stream of a single reply.
type Once<T> = stream::Iter<option::IntoIter<Reply<T>>>;

fn once<T>(params: T) -> Once<T> {
    stream::iter(Some(Reply::new(Some(params))))
}
