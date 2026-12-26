#[tokio::test]
async fn proxy_no_in_or_out_params() {
    use futures_util::{TryStreamExt, pin_mut};
    use serde::{Deserialize, Serialize};
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    #[proxy("org.example.Basic")]
    trait BasicProxy {
        async fn ping(&mut self) -> zlink::Result<Result<(), BasicError>>;

        #[zlink(upgrade)]
        async fn switch(&mut self) -> zlink::Result<Result<(), BasicError>>;
    }

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(tag = "error")]
    enum BasicError {
        NotFound,
        InvalidKey,
    }

    // A method that returns `()` takes a reply without parameters, and one with an object of them,
    // whose fields it ignores, as a reply type does those that it doesn't know.
    let responses = [
        r#"{}"#,
        r#"{"parameters":null}"#,
        r#"{"parameters":{}}"#,
        r#"{"parameters":{"unknown":1}}"#,
    ];
    let mut conn = Connection::new(MockSocket::with_responses(&responses));
    for _ in responses {
        conn.ping().await.unwrap().unwrap();
    }

    // It rejects parameters that aren't an object, which the parameters of a reply always are, so
    // that an upgrade method doesn't switch protocols on a malformed reply.
    let responses = [r#"{"parameters":false}"#, r#"{"parameters":false}"#];
    let mut conn = Connection::new(MockSocket::with_responses(&responses));
    let error = conn.ping().await.unwrap_err();
    assert!(
        matches!(error, zlink::Error::Json(_)),
        "unexpected error: {error:?}"
    );
    let error = conn.switch().await.unwrap_err();
    assert!(
        matches!(error, zlink::Error::Json(_)),
        "unexpected error: {error:?}"
    );

    // The replies of a chain are received as the type passed to `send`, which can't be `()` for
    // the replies to methods that return `()`, as `()` takes no object of parameters. An empty
    // struct takes both a reply without parameters and one with an empty object of them.
    #[derive(Debug, Deserialize, PartialEq)]
    struct Empty {}

    let responses = [r#"{}"#, r#"{"parameters":{}}"#];
    let mut conn = Connection::new(MockSocket::with_responses(&responses));
    let replies = conn
        .chain_ping()
        .unwrap()
        .ping()
        .unwrap()
        .send::<Empty, BasicError>()
        .await
        .unwrap();
    pin_mut!(replies);

    let (reply, _fds) = replies.try_next().await.unwrap().unwrap();
    assert_eq!(reply.unwrap().into_parameters(), None);
    let (reply, _fds) = replies.try_next().await.unwrap().unwrap();
    assert_eq!(reply.unwrap().into_parameters(), Some(Empty {}));
    assert!(replies.try_next().await.unwrap().is_none());
}

#[tokio::test]
async fn proxy_unit_reply_type_from_a_macro() {
    use serde::Deserialize;
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    // A `macro_rules` macro passes a type on in an invisible group, which mustn't keep the proxy
    // macro from telling that the reply type is `()`.
    macro_rules! macro_proxy {
        ($reply:ty) => {
            #[proxy("org.example.Macro")]
            trait MacroProxy {
                async fn ping(&mut self) -> zlink::Result<Result<$reply, MacroError>>;
            }
        };
    }

    macro_proxy!(());

    #[derive(Debug, Deserialize)]
    #[serde(tag = "error")]
    enum MacroError {
        NotFound,
    }

    let responses = [r#"{}"#, r#"{"parameters":{}}"#];
    let mut conn = Connection::new(MockSocket::with_responses(&responses));

    conn.ping().await.unwrap().unwrap();
    conn.ping().await.unwrap().unwrap();
}

#[tokio::test]
async fn proxy_return_types_from_a_macro() {
    use futures_util::{TryStreamExt, pin_mut, stream::Stream};
    use serde::Deserialize;
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    // A `macro_rules` macro passes a type on in an invisible group, which mustn't keep the proxy
    // macro from finding the reply and error types in a whole return type, or in the item of the
    // stream of the replies of a streaming method.
    macro_rules! macro_proxy {
        ($ret:ty, $item:ty) => {
            #[proxy("org.example.Macro")]
            trait MacroProxy {
                async fn get(&mut self) -> $ret;

                #[zlink(more)]
                async fn watch(&mut self) -> zlink::Result<impl Stream<Item = $item>>;
            }
        };
    }

    macro_proxy!(
        zlink::Result<Result<Count, MacroError>>,
        zlink::Result<Result<Count, MacroError>>
    );

    #[derive(Debug, Deserialize, PartialEq)]
    struct Count {
        count: u32,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(tag = "error")]
    enum MacroError {
        NotFound,
    }

    let responses = [
        r#"{"parameters":{"count":1}}"#,
        r#"{"error":"NotFound"}"#,
        r#"{"continues":true,"parameters":{"count":2}}"#,
        r#"{"error":"NotFound"}"#,
    ];
    let mut conn = Connection::new(MockSocket::with_responses(&responses));

    assert_eq!(conn.get().await.unwrap(), Ok(Count { count: 1 }));
    assert_eq!(conn.get().await.unwrap(), Err(MacroError::NotFound));
    let stream = conn.watch().await.unwrap();
    pin_mut!(stream);
    let replies: Vec<_> = stream.try_collect().await.unwrap();
    assert_eq!(replies, [Ok(Count { count: 2 }), Err(MacroError::NotFound)]);
}

#[tokio::test]
async fn proxy_parameter_types_from_a_macro() {
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    // A `macro_rules` macro passes a type on in an invisible group, in which a reference needs no
    // lifetime, as elsewhere in the arguments, and an `Option` makes a parameter optional, so that
    // the call leaves out a `None`.
    macro_rules! macro_proxy {
        ($name:ty, $count:ty) => {
            #[proxy("org.example.Macro")]
            trait MacroProxy {
                async fn add(&mut self, name: $name, count: $count) -> zlink::Result<()>;
            }
        };
    }

    macro_proxy!(&str, Option<u32>);

    let mut conn = Connection::new(MockSocket::with_responses(&["{}"]));

    conn.add("a", None).await.unwrap();
    assert_eq!(
        conn.write().write_half().written_data(),
        b"{\"method\":\"org.example.Macro.Add\",\"parameters\":{\"name\":\"a\"}}\0"
    );
}

#[tokio::test]
async fn proxy_oneway_method() {
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    #[proxy("org.example.Basic")]
    trait BasicProxy {
        #[zlink(oneway)]
        async fn notify(&mut self, message: String) -> zlink::Result<()>;
    }

    // Oneway methods don't expect a response, so we provide an empty response list
    let responses: &[&str] = &[];
    let socket = MockSocket::with_responses(responses);

    let mut conn = Connection::new(socket);

    // This should send the message but not wait for a response
    conn.notify("Hello World".to_string()).await.unwrap();
}

#[tokio::test]
async fn proxy_parameter_rename() {
    use serde::{Deserialize, Serialize};
    use serde_json::json;
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    #[proxy("org.example.Basic")]
    trait BasicProxy {
        async fn create_user(
            &mut self,
            #[zlink(rename = "user_name")] name: String,
            #[zlink(rename = "user_email")] email: String,
        ) -> zlink::Result<Result<UserId, BasicError>>;
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct UserId {
        id: u32,
    }

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(tag = "error")]
    enum BasicError {
        InvalidInput,
        UserExists,
    }

    // Mock response with the expected parameter names in the request
    let responses = json!({"parameters": {"id": 123}}).to_string();
    let socket = MockSocket::with_responses(&[&responses]);

    let mut conn = Connection::new(socket);

    let result = conn
        .create_user("John Doe".to_string(), "john@example.com".to_string())
        .await
        .unwrap()
        .unwrap();
    let bytes_written = conn.write().write_half().written_data();
    let written: serde_json::Value =
        serde_json::from_slice(&bytes_written[..bytes_written.len() - 1]).unwrap();
    let expected = json!({
        "method": "org.example.Basic.CreateUser",
        "parameters": {
            "user_name": "John Doe",
            "user_email": "john@example.com"
        }
    });
    assert_eq!(written, expected);

    assert_eq!(result.id, 123);
}
