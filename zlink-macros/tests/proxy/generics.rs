use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
struct Error;

#[tokio::test]
async fn generic_test() {
    use serde_json::json;
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    #[derive(Debug, Serialize, Deserialize)]
    struct ProcessReply<'a> {
        #[serde(borrow)]
        result: &'a str,
    }

    #[proxy("org.example.Generic")]
    trait GenericProxy {
        async fn process<T: Serialize + std::fmt::Debug>(
            &mut self,
            data: T,
        ) -> zlink::Result<Result<ProcessReply<'_>, Error>>;
        async fn process2<U: Serialize + std::fmt::Debug>(
            &mut self,
            data: U,
        ) -> zlink::Result<Result<ProcessReply<'_>, Error>>;
    }

    // Test process with String type parameter
    let responses = json!({"parameters": {"result": "success"}}).to_string();
    let socket = MockSocket::with_responses(&[&responses]);
    let mut conn = Connection::new(socket);

    let result = conn
        .process("test data".to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.result, "success");

    // Test process2 with i32 type parameter
    let responses = json!({"parameters": {"result": "process2 result"}}).to_string();
    let socket = MockSocket::with_responses(&[&responses]);
    let mut conn = Connection::new(socket);

    let result = conn.process2(123).await.unwrap().unwrap();
    assert_eq!(result.result, "process2 result");
}

#[tokio::test]
async fn where_clause_test() {
    use serde_json::json;
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    #[derive(Debug, Serialize, Deserialize)]
    struct GetReply<'a> {
        #[serde(borrow)]
        value: &'a str,
    }

    #[proxy("org.example.WhereClause")]
    trait WhereProxy {
        async fn get<T>(&mut self, value: T) -> zlink::Result<Result<GetReply<'_>, Error>>
        where
            T: Serialize + std::fmt::Debug;
        async fn get2<U>(&mut self, value: U) -> zlink::Result<Result<GetReply<'_>, Error>>
        where
            U: Serialize + std::fmt::Debug;
    }

    // Test get with i32 type parameter
    let responses = json!({"parameters": {"value": "42"}}).to_string();
    let socket = MockSocket::with_responses(&[&responses]);
    let mut conn = Connection::new(socket);

    let result = conn.get(42).await.unwrap().unwrap();
    assert_eq!(result.value, "42");

    // Test get2 with bool type parameter
    let responses = json!({"parameters": {"value": "true"}}).to_string();
    let socket = MockSocket::with_responses(&[&responses]);
    let mut conn = Connection::new(socket);

    let result = conn.get2(true).await.unwrap().unwrap();
    assert_eq!(result.value, "true");
}

/// The bounds of a where clause apply to the parameters even if they have lifetimes of their own,
/// which aren't those of the method.
#[tokio::test]
async fn where_clause_with_higher_ranked_bound_test() {
    use futures_util::{pin_mut, stream::StreamExt};
    use serde_json::json;
    use std::{borrow::Cow, fmt::Debug};
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    #[proxy("org.example.Bounds")]
    trait BoundsProxy {
        async fn store<'a, T>(&mut self, value: Cow<'a, T>) -> zlink::Result<Result<(), Error>>
        where
            T: Clone + Serialize + for<'de> Deserialize<'de> + Debug;
    }

    let response = json!({}).to_string();
    let socket = MockSocket::with_responses(&[&response, &response, &response]);
    let mut conn = Connection::new(socket);

    conn.store(Cow::<u32>::Owned(42)).await.unwrap().unwrap();
    let replies = conn
        .chain_store(Cow::<u32>::Owned(43))
        .unwrap()
        .store(Cow::<u32>::Owned(44))
        .unwrap()
        .send::<(), Error>()
        .await
        .unwrap();
    pin_mut!(replies);
    let mut count = 0;
    while let Some(reply) = replies.next().await {
        let (reply, _) = reply.unwrap();
        reply.unwrap();
        count += 1;
    }
    assert_eq!(count, 2);
}

/// The arguments of a method can have any type and any name, whatever the generated code uses, in a
/// call of its own as well as in one that starts or extends a chain.
#[tokio::test]
async fn arguments_of_any_type_and_name() {
    use futures_util::{pin_mut, stream::StreamExt};
    use serde_json::{Value, json};
    use std::{fmt::Debug, os::fd::OwnedFd};
    use zlink::{Connection, proxy, test_utils::mock_socket::MockSocket};

    #[proxy("org.example.Any")]
    trait AnyProxy<'any> {
        /// An argument with a lifetime of the trait.
        async fn find(&mut self, name: &'any str) -> zlink::Result<Result<(), Error>>;
        /// An argument of a type parameter, beside a borrowed one with an elided lifetime.
        async fn set<T>(&mut self, key: &str, value: T) -> zlink::Result<Result<(), Error>>
        where
            T: Serialize + Debug;
        /// An argument of an `impl Trait` type.
        async fn log(
            &mut self,
            message: impl Serialize + Debug,
        ) -> zlink::Result<Result<(), Error>>;
        /// An argument of an associated type of one that has a lifetime.
        async fn count(
            &mut self,
            number: <&'static [u32] as IntoIterator>::Item,
        ) -> zlink::Result<Result<(), Error>>;
        /// A type and arguments with names that the generated code has a use for.
        async fn update(
            &mut self,
            params: Params,
            #[zlink(fds)] call: Vec<OwnedFd>,
        ) -> zlink::Result<Result<(), Error>>;
        /// No arguments but the file descriptors, which aren't a parameter of the call.
        async fn attach(
            &mut self,
            #[zlink(fds)] fds: Vec<OwnedFd>,
        ) -> zlink::Result<Result<(), Error>>;
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct Params {
        id: u32,
    }

    let mut conn = Connection::new(MockSocket::with_responses(&["{}"; 13]));

    conn.find("one").await.unwrap().unwrap();
    conn.set("one", 1).await.unwrap().unwrap();
    conn.log("one").await.unwrap().unwrap();
    conn.count(&1).await.unwrap().unwrap();
    conn.update(Params { id: 1 }, vec![])
        .await
        .unwrap()
        .unwrap();
    conn.attach(vec![]).await.unwrap().unwrap();
    {
        let replies = conn
            .chain_attach(vec![])
            .unwrap()
            .find("two")
            .unwrap()
            .set("two", "2")
            .unwrap()
            .log(2)
            .unwrap()
            .count(&2)
            .unwrap()
            .update(Params { id: 2 }, vec![])
            .unwrap()
            .attach(vec![])
            .unwrap()
            .send::<(), Error>()
            .await
            .unwrap();
        pin_mut!(replies);
        while let Some(reply) = replies.next().await {
            let (reply, _fds) = reply.unwrap();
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
            json!({"method": "org.example.Any.Find", "parameters": {"name": "one"}}),
            json!({"method": "org.example.Any.Set", "parameters": {"key": "one", "value": 1}}),
            json!({"method": "org.example.Any.Log", "parameters": {"message": "one"}}),
            json!({"method": "org.example.Any.Count", "parameters": {"number": 1}}),
            json!({"method": "org.example.Any.Update", "parameters": {"params": {"id": 1}}}),
            json!({"method": "org.example.Any.Attach"}),
            json!({"method": "org.example.Any.Attach"}),
            json!({"method": "org.example.Any.Find", "parameters": {"name": "two"}}),
            json!({"method": "org.example.Any.Set", "parameters": {"key": "two", "value": "2"}}),
            json!({"method": "org.example.Any.Log", "parameters": {"message": 2}}),
            json!({"method": "org.example.Any.Count", "parameters": {"number": 2}}),
            json!({"method": "org.example.Any.Update", "parameters": {"params": {"id": 2}}}),
            json!({"method": "org.example.Any.Attach"}),
        ]
    );
}
