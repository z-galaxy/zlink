#[tokio::test]
async fn optional_params_test() {
    use serde::{Deserialize, Serialize};
    use serde_json::json;
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    #[proxy("org.example.Optional")]
    trait OptionalProxy {
        async fn with_optionals(
            &mut self,
            required: &str,
            optional_string: Option<&str>,
            optional_number: Option<i32>,
            optional_bool: Option<bool>,
        ) -> zlink::Result<Result<OptionalsReply<'_>, Error>>;

        async fn mixed_optionals(
            &mut self,
            first: &str,
            opt1: Option<String>,
            second: i32,
            opt2: std::option::Option<bool>,
            third: &str,
            opt3: core::option::Option<Vec<String>>,
        ) -> zlink::Result<Result<(), Error>>;
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct Error;

    #[derive(Debug, Serialize, Deserialize)]
    struct OptionalsReply<'a> {
        #[serde(borrow)]
        message: &'a str,
    }

    // Test with_optionals
    let responses = json!({"parameters": {"message": "success with optionals"}}).to_string();
    let socket = MockSocket::with_responses(&[&responses]);
    let mut conn = Connection::new(socket);

    let result = conn
        .with_optionals("required", Some("optional"), Some(42), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.message, "success with optionals");

    // Test mixed_optionals
    let responses = json!({}).to_string();
    let socket = MockSocket::with_responses(&[&responses]);
    let mut conn = Connection::new(socket);

    conn.mixed_optionals("first", None, 100, Some(true), "third", None)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn chained_calls_leave_none_out() {
    use futures_util::{pin_mut, stream::StreamExt};
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    // A service that doesn't have an optional parameter refuses it, even as `null`, so the calls of
    // a chain leave the `None` ones out, as other calls do.
    #[proxy("org.example.Apply")]
    trait ApplyProxy {
        async fn apply(
            &mut self,
            name: &str,
            dry_run: Option<bool>,
            #[zlink(rename = "maxDepth")] max_depth: Option<u32>,
        ) -> zlink::Result<Result<(), Error>>;
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct Error;

    let socket = MockSocket::with_responses(&["{}", "{}", "{}"]);
    let mut conn = Connection::new(socket);

    conn.apply("one", None, None).await.unwrap().unwrap();
    {
        let replies = conn
            .chain_apply("two", None, Some(2))
            .unwrap()
            .apply("three", Some(true), None)
            .unwrap()
            .send::<(), Error>()
            .await
            .unwrap();
        pin_mut!(replies);
        for _ in 0..2 {
            let (reply, _fds) = replies.next().await.unwrap().unwrap();
            reply.unwrap();
        }
    }

    let written = conn.write().write_half().written_data();
    let calls: Vec<Value> = written
        .split(|&b| b == 0)
        .filter(|call| !call.is_empty())
        .map(|call| serde_json::from_slice(call).unwrap())
        .collect();
    assert_eq!(
        calls,
        [
            json!({"method": "org.example.Apply.Apply", "parameters": {"name": "one"}}),
            json!({
                "method": "org.example.Apply.Apply",
                "parameters": {"name": "two", "maxDepth": 2},
            }),
            json!({
                "method": "org.example.Apply.Apply",
                "parameters": {"name": "three", "dry_run": true},
            }),
        ]
    );
}
