//! Tests for the `Interface` implementation, driven through `Interface::handle` with no service.

use serde::{Deserialize, Serialize};
use zlink::{
    Call, Connection, introspect,
    service::{Infallible, Interface, MethodReply},
    test_utils::mock_socket::MockSocket,
};

#[test]
fn implemented_for_any_state() {
    assert_interface::<()>();
    assert_interface::<u64>();
    assert_interface::<String>();

    let description = <Greeter as Interface<MockSocket>>::DESCRIPTION;
    assert_eq!(description.name().as_str(), "org.example.greeter");
}

#[test_log::test(tokio::test)]
async fn calls_are_handled() {
    let mut greeter = Greeter {
        greeting: String::from("hello"),
    };

    let json = r#"{"method":"org.example.greeter.Greet","parameters":{"name":"world"}}"#;
    assert_eq!(
        dispatch(&mut greeter, json).await.unwrap().unwrap(),
        r#"{"text":"hello world"}"#
    );

    // The interface knows only its own methods.
    let json = r#"{"method":"org.example.greeter.Nope"}"#;
    let err = dispatch(&mut greeter, json).await.unwrap_err();
    assert!(err.contains("org.varlink.service.MethodNotFound"), "{err}");
}

#[test_log::test(tokio::test)]
async fn replies_of_methods_that_return_nothing_have_no_parameters() {
    let mut greeter = Greeter {
        greeting: String::from("hello"),
    };

    for method in ["Nod", "Wave", "TryWave"] {
        let json = format!(r#"{{"method":"org.example.greeter.{method}"}}"#);
        assert_eq!(dispatch(&mut greeter, &json).await, Ok(None), "{method}");
    }
}

// A `macro_rules` macro passes a type on in an invisible group, which mustn't hide what a method
// returns.
#[test_log::test(tokio::test)]
async fn return_types_from_a_macro() {
    for (method, reply) in [
        ("Nod", None),
        ("TryNod", None),
        ("TryGreet", Some(r#"{"text":"hello"}"#)),
    ] {
        let json = format!(r#"{{"method":"org.example.grouped.{method}"}}"#);
        let reply = reply.map(ToString::to_string);
        assert_eq!(dispatch(&mut Grouped, &json).await, Ok(reply), "{method}");
    }
}

/// Dispatch a call, given as JSON, to `interface` and return the JSON of the parameters of its
/// reply, if any, or of its error.
async fn dispatch<I>(interface: &mut I, json: &str) -> Result<Option<String>, String>
where
    I: Interface<MockSocket>,
{
    let method: I::MethodCall<'_> = serde_json::from_str(json).unwrap();
    let mut conn = Connection::new(MockSocket::with_responses(&[]));
    let mut state = ();
    let (reply, _fds) = interface
        .handle(&mut state, Call::new(&method), conn.peer_info(), Vec::new())
        .await;

    match reply {
        MethodReply::Single(params) => {
            Ok(params.map(|params| serde_json::to_string(&params).unwrap()))
        }
        MethodReply::Error(err) => Err(serde_json::to_string(&err).unwrap()),
        _ => panic!("{json} got an unexpected kind of reply"),
    }
}

/// `Greeter` is an interface of a service with `State`.
fn assert_interface<State>()
where
    Greeter: Interface<MockSocket, State>,
{
}

struct Greeter {
    greeting: String,
}

#[zlink::interface("org.example.greeter")]
impl Greeter {
    /// Greet someone.
    async fn greet(&self, name: String) -> Greeting {
        Greeting {
            text: format!("{} {name}", self.greeting),
        }
    }

    async fn nod(&self) {}

    #[allow(clippy::unused_unit)]
    async fn wave(&self) -> () {}

    async fn try_wave(&self) -> Result<(), Infallible> {
        Ok(())
    }
}

// An interface whose methods have return types that a macro passes on.
struct Grouped;

macro_rules! grouped_interface {
    ($unit:ty, $result:ty) => {
        #[zlink::interface("org.example.grouped")]
        impl Grouped {
            async fn nod(&self) -> $unit {}

            async fn try_nod(&self) -> Result<$unit, Infallible> {
                Ok(())
            }

            async fn try_greet(&self) -> $result {
                Ok(Greeting {
                    text: String::from("hello"),
                })
            }
        }
    };
}

grouped_interface!((), Result<Greeting, Infallible>);

#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct Greeting {
    text: String,
}
