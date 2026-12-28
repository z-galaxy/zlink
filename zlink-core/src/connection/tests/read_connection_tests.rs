#![cfg(test)]

use core::{
    fmt::Debug,
    pin::pin,
    task::{Context, Waker},
};

use crate::{
    ReplyError,
    connection::{
        read_connection::ReadConnection,
        socket::{ReadHalf, ReadResult, Socket},
    },
    reply::Infallible,
    test_utils::mock_socket::MockSocket,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

// Test method and reply types for deserialization testing.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "method", content = "parameters")]
enum TestMethod {
    #[serde(rename = "org.example.Test")]
    Test { value: u32 },
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct TestReply {
    result: String,
}

// DOS Attack Protection Tests.

#[tokio::test]
async fn malformed_json_extremely_long_string() {
    // Create a malicious JSON with a string close to MAX_BUFFER_SIZE.
    // This tests that the deserializer handles large strings without panicking and returns proper
    // errors.
    let mut malicious = r#"{"method":"org.example.Test","parameters":{"value":"#.to_string();
    // Create a very long string (10MB worth of 'A's).
    malicious.push_str(&"A".repeat(10 * 1024 * 1024));
    malicious.push_str(r#"}}"#);

    let socket = MockSocket::with_responses(&[&malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should fail with JSON deserialization error, not panic.
    assert!(matches!(result, Err(crate::Error::Json(_))));
}

#[tokio::test]
async fn malformed_json_deeply_nested_objects() {
    // Create deeply nested JSON objects to test for stack overflow or excessive memory usage in
    // the deserializer.
    let mut malicious = r#"{"method":"org.example.Test","parameters":{"value":"#.to_string();
    // Add 10000 nested objects.
    for _ in 0..10000 {
        malicious.push_str(r#"{"a":"#);
    }
    malicious.push('0');
    for _ in 0..10000 {
        malicious.push('}');
    }
    malicious.push_str(r#"}}"#);

    let socket = MockSocket::with_responses(&[&malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should fail gracefully, not cause stack overflow.
    assert!(matches!(result, Err(crate::Error::Json(_))));
}

#[tokio::test]
async fn malformed_json_deeply_nested_arrays() {
    // Similar to nested objects but with arrays.
    let mut malicious = r#"{"method":"org.example.Test","parameters":{"value":"#.to_string();
    // Add 10000 nested arrays.
    for _ in 0..10000 {
        malicious.push('[');
    }
    malicious.push('0');
    for _ in 0..10000 {
        malicious.push(']');
    }
    malicious.push_str(r#"}}"#);

    let socket = MockSocket::with_responses(&[&malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should fail gracefully.
    assert!(matches!(result, Err(crate::Error::Json(_))));
}

#[tokio::test]
async fn malformed_json_unterminated_string() {
    // Test unterminated string in JSON.
    let malicious = r#"{"method":"org.example.Test","parameters":{"value":"#;

    let socket = MockSocket::with_responses(&[malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should return UnexpectedEof or Json error.
    assert!(matches!(
        result,
        Err(crate::Error::Json(_)) | Err(crate::Error::UnexpectedEof)
    ));
}

#[tokio::test]
async fn malformed_json_unterminated_object() {
    // Test unterminated JSON object.
    let malicious = r#"{"method":"org.example.Test","parameters":{"value":42"#;

    let socket = MockSocket::with_responses(&[malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    assert!(matches!(
        result,
        Err(crate::Error::Json(_)) | Err(crate::Error::UnexpectedEof)
    ));
}

#[tokio::test]
async fn malformed_json_invalid_escape_sequences() {
    // Test invalid escape sequences that might cause excessive backtracking.
    let malicious = r#"{"method":"org.example.Test","parameters":{"value":"\x\x\x\x\x\x"}}"#;

    let socket = MockSocket::with_responses(&[malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    assert!(matches!(result, Err(crate::Error::Json(_))));
}

#[tokio::test]
async fn malformed_json_invalid_utf8_sequences() {
    // Test invalid UTF-8 sequences in JSON string.
    // Note: JSON requires valid UTF-8, so this should fail.
    // We use escaped form since MockSocket::new requires &str.
    // Using invalid escape sequences will trigger JSON parsing errors.
    let malicious = r#"{"method":"org.example.Test","parameters":{"value":"\xFF\xFE\xFD"}}"#;

    let socket = MockSocket::with_responses(&[malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should fail with JSON error due to invalid escape sequences.
    assert!(matches!(result, Err(crate::Error::Json(_))));
}

#[tokio::test]
async fn buffer_overflow_near_max_size() {
    // Test a message with a large payload to verify buffer handling.
    // Using 10MB to keep test fast while still testing large messages.
    let size = 10 * 1024 * 1024;
    let mut large_msg = r#"{"method":"org.example.Test","parameters":{"value":"#.to_string();
    large_msg.push_str(&"X".repeat(size));
    large_msg.push_str(r#"}}"#);

    let socket = MockSocket::with_responses(&[&large_msg]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    // This should fail with Json error due to type mismatch, but shouldn't panic.
    let result = conn.receive_call::<TestMethod>().await;
    assert!(result.is_err());
}

#[tokio::test]
async fn buffer_overflow_exceeds_max_size() {
    // Test a message that definitely exceeds MAX_BUFFER_SIZE.
    // Since MockSocket reads all data at once, we need to simulate multiple reads that would
    // exceed the limit.
    let size = 50 * 1024 * 1024; // 50MB chunk.
    let chunk = "X".repeat(size);
    let mut large_msg = r#"{"method":"org.example.Test","parameters":{"value":"#.to_string();
    large_msg.push_str(&chunk);
    large_msg.push_str(&chunk);
    large_msg.push_str(&chunk); // Total > 150MB.
    large_msg.push_str(r#"}}"#);

    let socket = MockSocket::with_responses(&[&large_msg]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should return BufferOverflow error.
    assert!(matches!(result, Err(crate::Error::BufferOverflow)));
}

#[tokio::test]
async fn missing_null_terminator() {
    // Test message without proper null byte termination.
    // MockSocket automatically adds null bytes, so we need to test the read_from_socket logic
    // indirectly by ensuring empty stream case.
    let valid_msg = r#"{"method":"org.example.Test","parameters":{"value":42}}"#;
    let socket = MockSocket::with_responses(&[valid_msg]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    // First read should succeed.
    let result = conn.receive_call::<TestMethod>().await;
    assert!(result.is_ok());

    // Second read should fail with UnexpectedEof.
    let result = conn.receive_call::<TestMethod>().await;
    assert!(matches!(result, Err(crate::Error::UnexpectedEof)));
}

#[tokio::test]
async fn multiple_null_bytes_in_message() {
    // Test message with embedded null bytes (which shouldn't happen in valid JSON).
    let malicious = "{\0\"method\":\"org.example.Test\"\0}";
    let socket = MockSocket::with_responses(&[malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should fail due to invalid JSON structure.
    assert!(matches!(
        result,
        Err(crate::Error::Json(_)) | Err(crate::Error::UnexpectedEof)
    ));
}

#[tokio::test]
async fn stream_deserializer_empty_buffer() {
    // Test the None case from StreamDeserializer when buffer is effectively empty.
    // Note: read_from_socket will return UnexpectedEof before we even get to the deserializer
    // since the socket returns 0 bytes on first read.
    let malicious = "";
    let socket = MockSocket::with_responses(&[malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // MockSocket with empty string results in immediate EOF from socket.
    // This will trigger UnexpectedEof in read_from_socket, which happens before deserialization.
    assert!(result.is_err());
    // The actual error could be UnexpectedEof from socket or from deserializer.
    match result {
        Err(crate::Error::UnexpectedEof) => {}
        Err(crate::Error::Json(_)) => {}
        other => panic!("Expected error, got {:?}", other),
    }
}

#[tokio::test]
async fn stream_deserializer_whitespace_only() {
    // Test StreamDeserializer with only whitespace.
    let malicious = "     \n\n\t\t   ";
    let socket = MockSocket::with_responses(&[malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should return UnexpectedEof or Json error.
    assert!(matches!(
        result,
        Err(crate::Error::Json(_)) | Err(crate::Error::UnexpectedEof)
    ));
}

#[tokio::test]
async fn malformed_json_repeated_keys() {
    // Test JSON with many repeated keys to stress the parser.
    let mut malicious = r#"{"method":"org.example.Test","parameters":{"#.to_string();
    for i in 0..10000 {
        malicious.push_str(&format!(r#""key{i}":"value{i}","#));
    }
    malicious.push_str(r#""value":42}}"#);

    let socket = MockSocket::with_responses(&[&malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should either succeed or fail gracefully.
    // The TestMethod type expects only a "value" field, so this will likely fail during
    // deserialization to TestMethod.
    // But it shouldn't panic.
    if let Err(e) = result {
        assert!(matches!(e, crate::Error::Json(_)));
    }
}

#[tokio::test]
async fn malformed_json_very_long_array() {
    // Test very long array in parameters.
    let mut malicious = r#"{"method":"org.example.Test","parameters":{"value":["#.to_string();
    for i in 0..100000 {
        if i > 0 {
            malicious.push(',');
        }
        malicious.push_str(&i.to_string());
    }
    malicious.push_str(r#"]}}"#);

    let socket = MockSocket::with_responses(&[&malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should fail with type error but not panic.
    assert!(matches!(result, Err(crate::Error::Json(_))));
}

#[tokio::test]
async fn byte_offset_calculation_with_valid_json() {
    // Verify that stream.byte_offset() correctly identifies the end of valid JSON.
    let valid_msg = r#"{"method":"org.example.Test","parameters":{"value":42}}"#;
    let socket = MockSocket::with_responses(&[valid_msg]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    assert!(result.is_ok());
    #[cfg(feature = "std")]
    let (call, _fds) = result.unwrap();
    #[cfg(not(feature = "std"))]
    let call = result.unwrap();
    assert_eq!(call.method, TestMethod::Test { value: 42 });
}

#[tokio::test]
async fn byte_offset_calculation_with_trailing_data() {
    // Test that byte_offset correctly handles when there's trailing data after valid JSON.
    let valid_msg1 = r#"{"method":"org.example.Test","parameters":{"value":42}}"#;
    let valid_msg2 = r#"{"method":"org.example.Test","parameters":{"value":99}}"#;
    let socket = MockSocket::with_responses(&[valid_msg1, valid_msg2]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    // First message.
    let result = conn.receive_call::<TestMethod>().await;
    assert!(result.is_ok());
    #[cfg(feature = "std")]
    let (call, _fds) = result.unwrap();
    #[cfg(not(feature = "std"))]
    let call = result.unwrap();
    assert_eq!(call.method, TestMethod::Test { value: 42 });

    // Second message.
    let result = conn.receive_call::<TestMethod>().await;
    assert!(result.is_ok());
    #[cfg(feature = "std")]
    let (call, _fds) = result.unwrap();
    #[cfg(not(feature = "std"))]
    let call = result.unwrap();
    assert_eq!(call.method, TestMethod::Test { value: 99 });
}

#[tokio::test]
async fn error_propagation_json_to_error() {
    // Verify JSON deserialization errors are properly converted to crate::Error::Json.
    let invalid_json = r#"{"method":"org.example.Test","parameters":{"value":"not_a_number"}}"#;
    let socket = MockSocket::with_responses(&[invalid_json]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    match result {
        Err(crate::Error::Json(e)) => {
            // Verify it's a proper JSON error.
            assert!(!e.to_string().is_empty());
        }
        _ => panic!("Expected Error::Json, got {:?}", result),
    }
}

#[tokio::test]
async fn receive_reply_with_malformed_json() {
    // Test receive_reply with malformed JSON.
    let malformed = r#"{"parameters":{"result":"incomplete"#;
    let socket = MockSocket::with_responses(&[malformed]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_reply::<TestReply, TestReply>().await;
    assert!(matches!(
        result,
        Err(crate::Error::Json(_)) | Err(crate::Error::UnexpectedEof)
    ));
}

#[tokio::test]
async fn receive_reply_with_large_payload() {
    // Test receive_reply with very large but valid reply.
    let large_result = "X".repeat(1024 * 1024); // 1MB string.
    let reply = format!(r#"{{"parameters":{{"result":"{}"}}}}"#, large_result);
    let socket = MockSocket::with_responses(&[&reply]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_reply::<TestReply, TestReply>().await;
    // Should succeed and return the large payload.
    assert!(result.is_ok());
    // The first read has room for 256 bytes, and each one after it doubles the buffer.
    assert_eq!(conn.read_half().num_reads(), 14);
}

#[tokio::test]
async fn malformed_json_mixed_control_characters() {
    // Test JSON with unusual control characters.
    let malicious = "{\x01\"method\"\x02:\x03\"org.example.Test\"}";
    let socket = MockSocket::with_responses(&[malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    assert!(matches!(result, Err(crate::Error::Json(_))));
}

#[tokio::test]
async fn malformed_json_number_overflow() {
    // Test with extremely large numbers that might cause overflow.
    let malicious = r#"{"method":"org.example.Test","parameters":{"value":999999999999999999999999999999999999999999999999999}}"#;
    let socket = MockSocket::with_responses(&[malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should fail with JSON deserialization error.
    assert!(matches!(result, Err(crate::Error::Json(_))));
}

#[tokio::test]
async fn malformed_json_duplicate_keys() {
    // Test JSON with duplicate keys in the same object.
    let malicious =
        r#"{"method":"org.example.Test","method":"org.example.Other","parameters":{"value":42}}"#;
    let socket = MockSocket::with_responses(&[malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // serde_json typically accepts the last duplicate key, so this might succeed or fail
    // depending on the "Other" method name.
    // The important part is it doesn't panic.
    let _ = result;
}

#[tokio::test]
async fn malformed_json_unicode_escapes() {
    // Test excessive unicode escape sequences.
    let mut malicious = r#"{"method":"org.example.Test","parameters":{"value":"#.to_string();
    for _ in 0..10000 {
        malicious.push_str(r#"\u0041"#); // 'A' in unicode.
    }
    malicious.push_str(r#"}}"#);

    let socket = MockSocket::with_responses(&[&malicious]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    // Should handle unicode escapes gracefully.
    assert!(result.is_err()); // Will fail type checking.
}

#[tokio::test]
async fn partial_message_at_buffer_boundary() {
    // Test handling of partial messages that arrive at buffer boundaries.
    // MockSocket reads everything at once, so we test the logic by ensuring the connection
    // properly handles the end of data.
    let valid_msg = r#"{"method":"org.example.Test","parameters":{"value":42}}"#;
    let socket = MockSocket::with_responses(&[valid_msg]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    // First read succeeds.
    assert!(conn.receive_call::<TestMethod>().await.is_ok());

    // Second read should fail with UnexpectedEof.
    let result = conn.receive_call::<TestMethod>().await;
    assert!(matches!(result, Err(crate::Error::UnexpectedEof)));
}

#[tokio::test]
async fn message_before_incomplete_one() {
    // A complete message is received without waiting for the rest of the one after it.
    let call2 = call(2);
    let first_read = [call(1), call2[..10].to_vec()].concat();
    let reads: [&[u8]; 2] = [&first_read, &call2[10..]];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        vec![],
    );
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await.unwrap();
    #[cfg(feature = "std")]
    let (call, _fds) = result;
    #[cfg(not(feature = "std"))]
    let call = result;
    assert_eq!(call.method, TestMethod::Test { value: 1 });
    // The second read wasn't needed.
    assert_eq!(conn.read_half().messages_remaining(), 1);

    let result = conn.receive_call::<TestMethod>().await.unwrap();
    #[cfg(feature = "std")]
    let (call, _fds) = result;
    #[cfg(not(feature = "std"))]
    let call = result;
    assert_eq!(call.method, TestMethod::Test { value: 2 });
    assert_eq!(conn.read_half().messages_remaining(), 0);
}

#[tokio::test]
async fn messages_split_across_reads() {
    // Messages are received no matter where the reads split them, including inside a NUL-less
    // part in the middle of one.
    let call3 = call(3);
    let reads: [&[u8]; 4] = [
        &[call(1), call(2), call3[..10].to_vec()].concat(),
        &call3[10..20],
        &[&call3[20..], &call(4)[..]].concat(),
        &call(5),
    ];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        vec![],
    );
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    for value in 1..=5 {
        let result = conn.receive_call::<TestMethod>().await.unwrap();
        #[cfg(feature = "std")]
        let (call, _fds) = result;
        #[cfg(not(feature = "std"))]
        let call = result;
        assert_eq!(call.method, TestMethod::Test { value });
    }
}

#[test]
fn message_in_small_pieces_lets_others_run_in_between() {
    // The peer always has the next byte of its call ready for us.
    let call = call(1);
    let reads: Vec<_> = call.chunks(1).collect();
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        vec![],
    );
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let mut receive = pin!(conn.receive_call::<TestMethod>());
    let mut cx = Context::from_waker(Waker::noop());
    let mut num_polls = 1;
    while receive.as_mut().poll(&mut cx).is_pending() {
        num_polls += 1;
    }
    assert_eq!(num_polls, reads.len());
}

#[tokio::test]
async fn unterminated_message() {
    // A message without its NUL terminator isn't complete, however complete it looks.
    let message = [&call(1)[..], b"{\"method\":\"org.example.Test\""].concat();
    let reads: [&[u8]; 1] = [&message];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        vec![],
    );
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    assert!(conn.receive_call::<TestMethod>().await.is_ok());
    let result = conn.receive_call::<TestMethod>().await;
    assert!(matches!(result, Err(crate::Error::UnexpectedEof)));
}

#[tokio::test]
async fn call_that_does_not_fit_is_skipped() {
    // A call whose method or parameters don't fit the type that it's received as breaks no
    // protocol, so it doesn't affect the calls after it.
    for not_fitting in [
        &br#"{"method":"org.example.Test","parameters":{"value":"one"}}"#[..],
        br#"{"method":"org.example.Unknown","parameters":{"value":1}}"#,
    ] {
        let read = [not_fitting, b"\0", &call(2)].concat();
        let reads: [&[u8]; 1] = [&read];
        let socket = MockSocket::with_reads(
            &reads,
            #[cfg(feature = "std")]
            vec![],
        );
        let (read, _write) = socket.split();
        let mut conn = ReadConnection::new(read, 0);

        let result = conn.receive_call::<TestMethod>().await;
        assert!(matches!(result, Err(crate::Error::Json(_))), "{result:?}");

        let result = conn.receive_call::<TestMethod>().await.unwrap();
        #[cfg(feature = "std")]
        let (call, _fds) = result;
        #[cfg(not(feature = "std"))]
        let call = result;
        assert_eq!(call.method, TestMethod::Test { value: 2 });
    }
}

#[tokio::test]
async fn call_that_is_malformed_breaks_the_protocol() {
    for malformed in [
        &br#"{"method":"org.example.Test","parameters":{"value":1}"#[..],
        b"[]",
        br#"{"parameters":{"value":1}}"#,
        br#"{"method":1}"#,
        br#"{"method":"org.example.Test","parameters":{"value":1},"extra":1}"#,
        br#"{"method":"org.example.Test","parameters":{"value":1},"oneway":1}"#,
        br#"{"method":"org.example.Test","parameters":{"value":1},"oneway":true,"more":true}"#,
    ] {
        // Whatever the method type, even one that takes any method and parameters.
        receive_malformed_call::<TestMethod>(malformed).await;
        receive_malformed_call::<serde_json::Value>(malformed).await;
    }
}

#[tokio::test]
async fn whitespace_after_message() {
    let message = br#"{"method":"org.example.Test","parameters":{"value":1}}"#;
    let read = [&message[..], b" \r\n\t\0"].concat();
    let reads: [&[u8]; 1] = [&read];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        vec![],
    );
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await.unwrap();
    #[cfg(feature = "std")]
    let (call, _fds) = result;
    #[cfg(not(feature = "std"))]
    let call = result;
    assert_eq!(call.method, TestMethod::Test { value: 1 });
}

#[tokio::test]
async fn trailing_characters_after_message() {
    // Anything but whitespace between the end of the JSON value and the NUL is an error.
    let message = br#"{"method":"org.example.Test","parameters":{"value":1}}"#;
    let read = [&message[..], b" trailing\0", &call(2)].concat();
    let reads: [&[u8]; 1] = [&read];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        vec![],
    );
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    assert!(matches!(result, Err(crate::Error::Json(_))));

    // It isn't valid JSON, so the connection receives nothing after it.
    let result = conn.receive_call::<TestMethod>().await;
    assert!(
        matches!(result, Err(crate::Error::ProtocolViolation)),
        "{result:?}"
    );
}

#[tokio::test]
async fn empty_message() {
    let read = [b"\0", &call(1)[..]].concat();
    let reads: [&[u8]; 1] = [&read];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        vec![],
    );
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    assert!(matches!(result, Err(crate::Error::Json(_))));

    // It isn't valid JSON, so the connection receives nothing after it.
    let result = conn.receive_call::<TestMethod>().await;
    assert!(
        matches!(result, Err(crate::Error::ProtocolViolation)),
        "{result:?}"
    );
}

#[tokio::test]
async fn into_read_half_returns_unreceived_data() {
    // A reply followed by the start of the data of another protocol, which can begin with NUL
    // bytes.
    let reads: [&[u8]; 2] = [b"{\"parameters\":{\"result\":\"ok\"}}\0\0\0\x01*", b"rest"];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        vec![],
    );
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_reply::<TestReply, TestReply>().await.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = result;
    #[cfg(not(feature = "std"))]
    let reply = result;
    assert_eq!(reply.unwrap().parameters().unwrap().result, "ok");

    // The data that was read along with the reply comes first, and then what's left to read from
    // the socket.
    let mut read = conn.into_read_half();
    assert_eq!(
        read_all(&mut read, 3).await,
        [&b"\0\0\x01"[..], b"*", b"res", b"t"]
    );
}

#[tokio::test]
async fn into_read_half_returns_unreceived_messages() {
    // The messages that were read but not received are returned as they were read.
    let reads: [&[u8]; 1] =
        [b"{\"parameters\":{\"result\":\"1\"}}\0{\"parameters\":{\"result\":\"2\"}}\0"];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        vec![],
    );
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_reply::<TestReply, TestReply>().await.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = result;
    #[cfg(not(feature = "std"))]
    let reply = result;
    assert_eq!(reply.unwrap().parameters().unwrap().result, "1");

    let mut read = conn.into_read_half();
    assert_eq!(
        read_all(&mut read, 64).await,
        [b"{\"parameters\":{\"result\":\"2\"}}\0"]
    );
}

#[tokio::test]
async fn into_read_half_without_unreceived_data() {
    let socket = MockSocket::with_responses(&[r#"{"parameters":{"result":"ok"}}"#]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    assert!(conn.receive_reply::<TestReply, TestReply>().await.is_ok());

    let mut read = conn.into_read_half();
    assert!(read_all(&mut read, 64).await.is_empty());
}

#[tokio::test]
async fn rewind_into_parts_returns_unreturned_data() {
    let reads: [&[u8]; 2] = [b"{\"parameters\":{\"result\":\"ok\"}}\0hello", b"rest"];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        vec![],
    );
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);
    assert!(conn.receive_reply::<TestReply, TestReply>().await.is_ok());

    // A read first, so that the data it returned is known to be left out.
    let mut read = conn.into_read_half();
    let mut buf = [0; 2];
    assert_eq!(read.read(&mut buf).await.unwrap().bytes_read(), 2);
    assert_eq!(&buf, b"he");

    let parts = read.into_parts();
    #[cfg(feature = "std")]
    let ((mut socket, data), fds) = parts;
    #[cfg(not(feature = "std"))]
    let (mut socket, data) = parts;
    assert_eq!(data, b"llo");
    #[cfg(feature = "std")]
    assert!(fds.is_empty());
    assert_eq!(read_all(&mut socket, 64).await, [b"rest"]);
}

// A message has to be valid UTF-8 as a whole, even in the values that its type ignores, which
// deserializing it doesn't check.
#[tokio::test]
async fn receive_call_with_invalid_utf8_in_ignored_value() {
    let reads: [&'static [u8]; 2] = [
        b"{\"method\":\"org.example.Test\",\"parameters\":{\"value\":42,\"note\":\"\xff\"}}\0\
          {\"method\":\"org.example.Test\",\"parameters\":{\"value\":2}}\0",
        b"{\"method\":\"org.example.Test\",\"parameters\":{\"value\":42},\"org.example\":\"\xff\"}\
          \0{\"method\":\"org.example.Test\",\"parameters\":{\"value\":2}}\0",
    ];
    for read in reads {
        let mut conn = ReadConnection::new(BytesReadHalf(read), 0);

        let result = conn.receive_call::<TestMethod>().await;
        assert!(
            matches!(result, Err(crate::Error::InvalidUtf8(_))),
            "{result:?}"
        );

        // The connection receives nothing after a message that breaks the protocol.
        let result = conn.receive_call::<TestMethod>().await;
        assert!(
            matches!(result, Err(crate::Error::ProtocolViolation)),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn receive_reply_with_invalid_utf8_in_ignored_value() {
    let read = b"{\"parameters\":{\"result\":\"ok\",\"note\":\"\xff\"}}\0\
                 {\"parameters\":{\"result\":\"ok\"}}\0";
    let mut conn = ReadConnection::new(BytesReadHalf(read), 0);

    let result = conn.receive_reply::<TestReply, TestReply>().await;
    assert!(
        matches!(result, Err(crate::Error::InvalidUtf8(_))),
        "{result:?}"
    );

    // The connection receives nothing after a message that breaks the protocol.
    let result = conn.receive_reply::<TestReply, TestReply>().await;
    assert!(
        matches!(result, Err(crate::Error::ProtocolViolation)),
        "{result:?}"
    );
}

// Unknown Error Reply Tests.

#[tokio::test]
async fn receive_reply_unknown_error() {
    let socket = MockSocket::with_responses(&[r#"{"error":"org.example.Unknown"}"#]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_reply::<(), TestError>().await;
    let Err(crate::Error::UnknownErrorReply(name)) = result else {
        panic!("Expected Error::UnknownErrorReply, got {result:?}");
    };
    assert_eq!(name, "org.example.Unknown");
}

#[tokio::test]
async fn receive_reply_unknown_error_with_parameters() {
    let socket = MockSocket::with_responses(&[
        r#"{"error":"org.example.Unknown","parameters":{"field":"value"}}"#,
        r#"{"parameters":{"field":"value"}}"#,
    ]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    // The parameters of an error reply don't make it a successful one.
    let result = conn.receive_reply::<FieldReply, TestError>().await;
    let Err(crate::Error::UnknownErrorReply(name)) = result else {
        panic!("Expected Error::UnknownErrorReply, got {result:?}");
    };
    assert_eq!(name, "org.example.Unknown");

    // Without the error, the same parameters make a successful reply.
    let result = conn.receive_reply::<FieldReply, TestError>().await.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = result;
    #[cfg(not(feature = "std"))]
    let reply = result;
    let reply = reply.unwrap();
    assert_eq!(reply.parameters().unwrap().field.as_deref(), Some("value"));
}

#[tokio::test]
async fn receive_reply_with_unknown_members() {
    // Vendors can only add members whose names have a `.`.
    for read in [
        &b"{\"parameters\":{\"field\":\"value\"},\"extra\":1}\0{}\0"[..],
        b"{\"error\":\"org.example.NotFound\",\"extra\":1}\0{}\0",
        b"{\"X-Extra\":{},\"continues\":false}\0{}\0",
    ] {
        let mut conn = ReadConnection::new(BytesReadHalf(read), 0);

        let result = conn.receive_reply::<FieldReply, TestError>().await;
        assert!(matches!(result, Err(crate::Error::Json(_))), "{result:?}");

        // The connection receives nothing after a message that breaks the protocol.
        let result = conn.receive_reply::<FieldReply, TestError>().await;
        assert!(
            matches!(result, Err(crate::Error::ProtocolViolation)),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn receive_reply_after_a_malformed_one() {
    for read in [
        &b"{\"parameters\":{\"field\":\"value\"}\0{}\0"[..],
        b"[]\0{}\0",
        b"{\"parameters\":{},\"continues\":1}\0{}\0",
        b"{\"error\":1}\0{}\0",
    ] {
        let mut conn = ReadConnection::new(BytesReadHalf(read), 0);

        let result = conn.receive_reply::<FieldReply, TestError>().await;
        assert!(matches!(result, Err(crate::Error::Json(_))), "{result:?}");

        // The connection receives nothing after a message that breaks the protocol.
        let result = conn.receive_reply::<FieldReply, TestError>().await;
        assert!(
            matches!(result, Err(crate::Error::ProtocolViolation)),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn receive_reply_with_parameters_of_another_type() {
    let read = b"{\"parameters\":{\"field\":1},\"continues\":true}\0\
                 {\"parameters\":{\"field\":\"value\"}}\0";
    let mut conn = ReadConnection::new(BytesReadHalf(read), 0);

    let result = conn.receive_reply::<FieldReply, TestError>().await;
    assert!(matches!(result, Err(crate::Error::Json(_))), "{result:?}");

    // It's the client that doesn't know the type of the parameters, so the replies after it are
    // received all the same.
    let result = conn.receive_reply::<FieldReply, TestError>().await.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = result;
    #[cfg(not(feature = "std"))]
    let reply = result;
    assert_eq!(
        reply.unwrap().parameters().unwrap().field.as_deref(),
        Some("value")
    );
}

#[tokio::test]
async fn receive_reply_with_vendor_extensions() {
    let read =
        b"{\"org.example\":{\"x\":1},\"parameters\":{\"field\":\"value\"},\"continues\":true}\0\
                 {\"error\":\"org.example.NotFound\",\"com.example.a\":[]}\0";
    let mut conn = ReadConnection::new(BytesReadHalf(read), 0);

    let result = conn.receive_reply::<FieldReply, TestError>().await.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = result;
    #[cfg(not(feature = "std"))]
    let reply = result;
    let reply = reply.unwrap();
    assert_eq!(reply.parameters().unwrap().field.as_deref(), Some("value"));
    assert_eq!(reply.continues(), Some(true));

    let result = conn.receive_reply::<FieldReply, TestError>().await.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = result;
    #[cfg(not(feature = "std"))]
    let reply = result;
    assert_eq!(reply.unwrap_err(), TestError::NotFound);
}

#[tokio::test]
async fn receive_reply_unknown_error_with_escaped_name() {
    // The escape makes the name a string that can't be borrowed from the message.
    let socket = MockSocket::with_responses(&[r#"{"error":"org.example.\u0055nknown"}"#]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_reply::<(), TestError>().await;
    let Err(crate::Error::UnknownErrorReply(name)) = result else {
        panic!("Expected Error::UnknownErrorReply, got {result:?}");
    };
    assert_eq!(name, "org.example.Unknown");
}

#[tokio::test]
async fn receive_reply_unknown_varlink_service_error() {
    let socket = MockSocket::with_responses(&[r#"{"error":"org.varlink.service.NotDefinedYet"}"#]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_reply::<(), TestError>().await;
    let Err(crate::Error::UnknownErrorReply(name)) = result else {
        panic!("Expected Error::UnknownErrorReply, got {result:?}");
    };
    assert_eq!(name, "org.varlink.service.NotDefinedYet");
}

#[tokio::test]
async fn receive_reply_known_errors() {
    let socket = MockSocket::with_responses(&[
        r#"{"error":"org.example.NotFound"}"#,
        r#"{"error":"org.varlink.service.MethodNotFound","parameters":{"method":"Foo"}}"#,
    ]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    // Errors of the given error type are returned as the reply.
    let result = conn.receive_reply::<(), TestError>().await.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = result;
    #[cfg(not(feature = "std"))]
    let reply = result;
    assert_eq!(reply.unwrap_err(), TestError::NotFound);

    // Errors of the `org.varlink.service` interface are returned as the top-level error.
    let result = conn.receive_reply::<(), TestError>().await;
    let Err(crate::Error::VarlinkService(error)) = result else {
        panic!("Expected Error::VarlinkService, got {result:?}");
    };
    assert!(matches!(
        error.inner(),
        crate::varlink_service::Error::MethodNotFound { .. }
    ));
}

/// An error of the `org.varlink.service` interface is told by its name, wherever the name is in the
/// reply and however it's written.
#[tokio::test]
async fn receive_reply_varlink_service_error_in_any_form() {
    for reply in [
        r#"{"parameters":{"method":"Foo"},"error":"org.varlink.service.MethodNotFound"}"#,
        r#"{"error":"org.varlink.service.\u004dethodNotFound","parameters":{"method":"Foo"}}"#,
        r#"{"com.example.a":1,"error":"org.varlink.service.MethodNotFound","parameters":{"method":"F\u006fo"}}"#,
    ] {
        let socket = MockSocket::with_responses(&[reply]);
        let (read, _write) = socket.split();
        let mut conn = ReadConnection::new(read, 0);

        // The parameters don't fit the type of those of a successful reply.
        let result = conn.receive_reply::<TestReply, TestError>().await;
        let Err(crate::Error::VarlinkService(error)) = result else {
            panic!("Expected Error::VarlinkService, got {result:?}");
        };
        assert_eq!(
            error.inner(),
            &crate::varlink_service::Error::MethodNotFound {
                method: "Foo".into()
            }
        );
    }
}

/// An error that has the name of one of the `org.varlink.service` interface, but parameters that
/// don't fit it, is one of the given error type if it fits that, and unknown otherwise.
#[tokio::test]
async fn receive_reply_misfit_varlink_service_error() {
    #[derive(Debug, PartialEq, ReplyError)]
    #[zlink(interface = "org.varlink.service", crate = "crate")]
    enum Misfit {
        MethodNotFound { method: u32 },
    }

    let reply = r#"{"error":"org.varlink.service.MethodNotFound","parameters":{"method":1}}"#;
    let socket = MockSocket::with_responses(&[reply, reply]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_reply::<(), Misfit>().await.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = result;
    #[cfg(not(feature = "std"))]
    let reply = result;
    assert_eq!(reply.unwrap_err(), Misfit::MethodNotFound { method: 1 });

    let result = conn.receive_reply::<(), TestError>().await;
    let Err(crate::Error::UnknownErrorReply(name)) = result else {
        panic!("Expected Error::UnknownErrorReply, got {result:?}");
    };
    assert_eq!(name, "org.varlink.service.MethodNotFound");
}

/// The parameters of an error are deserialized as those of a successful reply are, so they can be
/// of any type that can be deserialized from JSON, wherever the error's name is in the reply.
#[tokio::test]
async fn receive_reply_error_with_parameters_of_any_type() {
    use alloc::collections::BTreeMap;

    #[derive(Debug, PartialEq, ReplyError)]
    #[zlink(interface = "org.example", crate = "crate")]
    enum Error<'a> {
        Quota {
            used: u128,
            by_uid: BTreeMap<u32, u64>,
            path: &'a str,
        },
    }

    for reply in [
        r#"{"error":"org.example.Quota","parameters":{"used":18446744073709551616,"by_uid":{"1000":1},"path":"/a"}}"#,
        r#"{"parameters":{"used":18446744073709551616,"by_uid":{"1000":1},"path":"/a"},"com.example.b":1,"error":"org.example.Quota"}"#,
    ] {
        let socket = MockSocket::with_responses(&[reply]);
        let (read, _write) = socket.split();
        let mut conn = ReadConnection::new(read, 0);

        let result = conn.receive_reply::<(), Error<'_>>().await.unwrap();
        #[cfg(feature = "std")]
        let (reply, _fds) = result;
        #[cfg(not(feature = "std"))]
        let reply = result;
        assert_eq!(
            reply.unwrap_err(),
            Error::Quota {
                used: 1 << 64,
                by_uid: [(1000, 1)].into(),
                path: "/a",
            }
        );
    }
}

#[tokio::test]
async fn receive_reply_of_a_call_that_cannot_fail() {
    let socket = MockSocket::with_responses(&[
        r#"{"error":"org.example.NotFound"}"#,
        r#"{"error":"org.varlink.service.MethodNotFound","parameters":{"method":"Foo"}}"#,
        r#"{"parameters":{"field":"value"}}"#,
    ]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    // No error is an `Infallible`, so every error reply is returned as the top-level error.
    let result = conn.receive_reply::<FieldReply, Infallible>().await;
    let Err(crate::Error::UnknownErrorReply(name)) = result else {
        panic!("Expected Error::UnknownErrorReply, got {result:?}");
    };
    assert_eq!(name, "org.example.NotFound");

    let result = conn.receive_reply::<FieldReply, Infallible>().await;
    let Err(crate::Error::VarlinkService(error)) = result else {
        panic!("Expected Error::VarlinkService, got {result:?}");
    };
    assert!(matches!(
        error.inner(),
        crate::varlink_service::Error::MethodNotFound { .. }
    ));

    let result = conn
        .receive_reply::<FieldReply, Infallible>()
        .await
        .unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = result;
    #[cfg(not(feature = "std"))]
    let reply = result;
    let reply = reply.unwrap();
    assert_eq!(reply.parameters().unwrap().field.as_deref(), Some("value"));
}

#[tokio::test]
async fn receive_reply_names_the_mismatched_field() {
    let socket = MockSocket::with_responses(&[r#"{"parameters":{"resutl":"value"}}"#]);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    // The error of deserializing the parameters is reported as is: it's the one that says what
    // is wrong with them.
    let result = conn.receive_reply::<TestReply, TestError>().await;
    let Err(crate::Error::Json(error)) = result else {
        panic!("Expected Error::Json, got {result:?}");
    };
    assert_eq!(
        error.to_string(),
        "missing field `result` at line 1 column 32",
    );
}

#[derive(Debug, PartialEq, ReplyError)]
#[zlink(interface = "org.example", crate = "crate")]
enum TestError {
    NotFound,
}

#[derive(Debug, Deserialize)]
struct FieldReply {
    field: Option<String>,
}

/// Check that `malformed`, received as a call of `M`, breaks the protocol, so that the call after
/// it isn't received.
async fn receive_malformed_call<M>(malformed: &[u8])
where
    M: DeserializeOwned + Debug,
{
    let read = [malformed, b"\0", &call(2)].concat();
    let reads: [&[u8]; 1] = [&read];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        vec![],
    );
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<M>().await;
    assert!(matches!(result, Err(crate::Error::Json(_))), "{result:?}");

    // The connection receives nothing after a message that breaks the protocol.
    let result = conn.receive_call::<M>().await;
    assert!(
        matches!(result, Err(crate::Error::ProtocolViolation)),
        "{result:?}"
    );
}

/// A call to `org.example.Test` with `value`, as it's sent over the socket.
fn call(value: u32) -> Vec<u8> {
    let mut call =
        format!(r#"{{"method":"org.example.Test","parameters":{{"value":{value}}}}}"#).into_bytes();
    call.push(b'\0');

    call
}

/// The data of each read from `read` with a buffer of `len` bytes, until the end of the data.
async fn read_all<R>(read: &mut R, len: usize) -> Vec<Vec<u8>>
where
    R: ReadHalf,
{
    let mut buf = vec![0; len];
    let mut reads = Vec::new();
    loop {
        let bytes_read = read.read(&mut buf).await.unwrap().bytes_read();
        if bytes_read == 0 {
            return reads;
        }
        reads.push(buf[..bytes_read].to_vec());
    }
}

/// A read half returning the given bytes in a single read.
#[derive(Debug)]
struct BytesReadHalf(&'static [u8]);

impl ReadHalf for BytesReadHalf {
    async fn read(&mut self, buf: &mut [u8]) -> crate::Result<ReadResult> {
        let len = self.0.len();
        buf[..len].copy_from_slice(self.0);
        self.0 = &[];

        Ok(ReadResult::new(len))
    }
}
