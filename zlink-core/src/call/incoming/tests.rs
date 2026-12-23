use alloc::collections::BTreeMap;

use serde::Deserialize;

use super::Incoming;
use crate::{OptionalParams, varlink_service};

#[test]
fn calls() {
    let add = Method::Add(OptionalParams(Add { a: 1, b: 2 }));
    for (json, method) in [
        (
            r#"{"method":"org.example.Add","parameters":{"a":1,"b":2}}"#,
            &add,
        ),
        (
            r#"{"parameters":{"a":1,"b":2},"method":"org.example.Add"}"#,
            &add,
        ),
        (
            r#"{"method":"org.example.Nothing"}"#,
            &Method::Nothing(OptionalParams(Nothing {})),
        ),
    ] {
        let incoming = incoming::<Method>(json).unwrap();
        assert!(
            matches!(&incoming, Incoming::Call(call) if call.method() == method),
            "{json}: {incoming:?}"
        );
    }
}

#[test]
fn calls_with_an_invalid_parameter() {
    for (json, parameter) in [
        // Of the wrong type.
        (
            r#"{"method":"org.example.Add","parameters":{"a":"x","b":2}}"#,
            "a",
        ),
        (
            r#"{"method":"org.example.Add","parameters":{"a":null,"b":2}}"#,
            "a",
        ),
        // Out of range.
        (
            r#"{"method":"org.example.Add","parameters":{"a":18446744073709551615,"b":0}}"#,
            "a",
        ),
        // Missing.
        (r#"{"method":"org.example.Add","parameters":{"a":1}}"#, "b"),
        (r#"{"method":"org.example.Add","parameters":{}}"#, "a"),
        (r#"{"method":"org.example.Add","parameters":null}"#, "a"),
        (r#"{"method":"org.example.Add"}"#, "a"),
        // Unknown to the method.
        (
            r#"{"method":"org.example.Add","parameters":{"a":1,"b":2,"c":3}}"#,
            "c",
        ),
        (
            r#"{"method":"org.example.Add","parameters":{"a":1,"b":2,"\u0063":3}}"#,
            "c",
        ),
        (
            r#"{"method":"org.example.Nothing","parameters":{"x":1}}"#,
            "x",
        ),
        // Passed twice.
        (
            r#"{"method":"org.example.Add","parameters":{"a":1,"a":1,"b":2}}"#,
            "a",
        ),
        // Passed before the method.
        (
            r#"{"parameters":{"a":"x","b":2},"method":"org.example.Add"}"#,
            "a",
        ),
        // In a call that asks for more replies, which gets the error alone.
        (
            r#"{"method":"org.example.Add","parameters":{"a":"x","b":2},"more":true}"#,
            "a",
        ),
    ] {
        let incoming = incoming::<Method>(json).unwrap();
        let Incoming::InvalidParameter {
            parameter: invalid,
            oneway,
        } = incoming
        else {
            panic!("{json}: {incoming:?}");
        };
        assert_eq!(invalid, parameter, "{json}");
        assert!(!oneway, "{json}");
    }
}

#[test]
fn oneway_call_with_an_invalid_parameter() {
    let json = r#"{"method":"org.example.Add","parameters":{"a":"x","b":2},"oneway":true}"#;
    let incoming = incoming::<Method>(json).unwrap();
    assert!(
        matches!(
            &incoming,
            Incoming::InvalidParameter { parameter, oneway: true } if parameter == "a"
        ),
        "{incoming:?}"
    );
}

#[test]
fn varlink_service_calls_with_an_invalid_parameter() {
    for (json, parameter) in [
        (
            r#"{"method":"org.varlink.service.GetInfo","parameters":{"x":1}}"#,
            "x",
        ),
        (
            r#"{"method":"org.varlink.service.GetInterfaceDescription"}"#,
            "interface",
        ),
        (
            concat!(
                r#"{"method":"org.varlink.service.GetInterfaceDescription","#,
                r#""parameters":{"interface":"not an interface"}}"#,
            ),
            "interface",
        ),
        (
            concat!(
                r#"{"method":"org.varlink.service.GetInterfaceDescription","#,
                r#""parameters":{"interface":"org.example","x":1}}"#,
            ),
            "x",
        ),
    ] {
        let incoming = incoming::<varlink_service::Method<'_>>(json).unwrap();
        assert!(
            matches!(
                &incoming,
                Incoming::InvalidParameter { parameter: invalid, .. } if invalid == parameter
            ),
            "{json}: {incoming:?}"
        );
    }
}

#[test]
fn malformed_calls() {
    for json in [
        // Not JSON.
        r#"{"method":"org.example.Add","parameters":{"a":"x","b":2}"#,
        // Not an object.
        "[]",
        // Without a method, or with one that isn't a string, or with two.
        r#"{"parameters":{"a":"x","b":2}}"#,
        r#"{"method":1,"parameters":{"a":"x","b":2}}"#,
        r#"{"method":"org.example.Add","method":"org.example.Add","parameters":{"a":"x"}}"#,
        // With parameters that aren't an object.
        r#"{"method":"org.example.Add","parameters":"a"}"#,
        r#"{"method":"org.example.Add","parameters":1}"#,
        r#"{"method":"org.example.Add","parameters":[1,2]}"#,
        r#"{"parameters":[1,2],"method":"org.example.Add"}"#,
        r#"{"method":"org.example.Nothing","parameters":[]}"#,
        // With a member that the specification doesn't define.
        r#"{"method":"org.example.Add","parameters":{"a":"x","b":2},"extra":1}"#,
        // With more than one flag set, or a flag that isn't a boolean.
        r#"{"method":"org.example.Add","parameters":{"a":"x"},"oneway":true,"more":true}"#,
        r#"{"method":"org.example.Add","parameters":{"a":"x","b":2},"oneway":1}"#,
        // With a method that the type doesn't know, which leaves no parameter to blame.
        r#"{"method":"org.example.Nope","parameters":{"a":1}}"#,
    ] {
        let result = incoming::<Method>(json);
        assert!(result.is_err(), "{json}: {result:?}");
    }
}

#[test]
fn calls_with_an_extension_that_doesnt_fit() {
    // A vendor extension that the method type fails on, or needs and the call lacks, is no
    // parameter to blame.
    for json in [
        r#"{"method":"org.example.Trace","org.example":{"traceId":42}}"#,
        r#"{"method":"org.example.Trace","parameters":{},"org.example":{}}"#,
        r#"{"method":"org.example.Trace"}"#,
    ] {
        let result = incoming::<Traced<'_>>(json);
        assert!(result.is_err(), "{json}: {result:?}");
    }

    let json = r#"{"method":"org.example.Trace","org.example":{"traceId":"abc"}}"#;
    let incoming = incoming::<Traced<'_>>(json).unwrap();
    assert!(
        matches!(&incoming, Incoming::Call(call) if call.method().trace.id == "abc"),
        "{incoming:?}"
    );
}

#[test]
fn calls_with_the_method_name_in_a_newtype_or_an_option() {
    // The method type gets the name of the method as it does from the call itself, whatever it
    // takes it as, and so gets to the parameters, to tell the one that's invalid.
    let json = r#"{"method":"org.example.Add","parameters":{"a":1,"b":2}}"#;
    let newtype = Named {
        method: Newtype("org.example.Add"),
        parameters: Add { a: 1, b: 2 },
    };
    let call = incoming::<Named<Newtype<'_>>>(json).unwrap();
    assert!(
        matches!(&call, Incoming::Call(call) if *call.method() == newtype),
        "{call:?}"
    );
    let option = Named {
        method: Some("org.example.Add"),
        parameters: Add { a: 1, b: 2 },
    };
    let call = incoming::<Named<Option<&str>>>(json).unwrap();
    assert!(
        matches!(&call, Incoming::Call(call) if *call.method() == option),
        "{call:?}"
    );

    let json = r#"{"method":"org.example.Add","parameters":{"a":"x","b":2}}"#;
    let parameter = invalid_parameter::<Named<Newtype<'_>>>(json);
    assert_eq!(parameter.as_deref(), Some("a"));
    let parameter = invalid_parameter::<Named<Option<&str>>>(json);
    assert_eq!(parameter.as_deref(), Some("a"));
    // Also where the name has escapes, which keep it from being borrowed.
    let json = r#"{"method":"org.example.\u0041dd","parameters":{"a":"x","b":2}}"#;
    let parameter = invalid_parameter::<Named<Option<String>>>(json);
    assert_eq!(parameter.as_deref(), Some("a"));
}

#[test]
fn calls_with_the_names_of_the_parameters_in_a_newtype() {
    #[derive(Debug, Deserialize)]
    struct Numbers<'a> {
        #[serde(borrow, rename = "parameters")]
        _numbers: BTreeMap<Newtype<'a>, i64>,
    }

    let json = r#"{"method":"org.example.Add","parameters":{"a":1,"b":"x"}}"#;
    let parameter = invalid_parameter::<Numbers<'_>>(json);
    assert_eq!(parameter.as_deref(), Some("b"));
}

// The parameter that a server names in its answer to the call in `json`, if it names one.
fn invalid_parameter<'de, M>(json: &'de str) -> Option<String>
where
    M: Deserialize<'de>,
{
    match incoming::<M>(json) {
        Ok(Incoming::InvalidParameter { parameter, .. }) => Some(parameter),
        _ => None,
    }
}

// The call in `json`, as a server receives it.
fn incoming<'de, M>(json: &'de str) -> serde_json::Result<Incoming<M>>
where
    M: Deserialize<'de>,
{
    Incoming::new(serde_json::from_str(json), json)
}

// A method type like those that the `interface` attribute macro generates.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(tag = "method", content = "parameters")]
enum Method {
    #[serde(rename = "org.example.Add")]
    Add(OptionalParams<Add>),
    #[serde(rename = "org.example.Nothing")]
    Nothing(OptionalParams<Nothing>),
}

// A method type that takes the name of the method as `N`, such as a newtype or an option.
#[derive(Debug, PartialEq, Deserialize)]
struct Named<N> {
    method: N,
    parameters: Add,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
struct Newtype<'a>(&'a str);

#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    a: i64,
    b: i64,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Nothing {}

// A method type that reads a vendor extension of the call.
#[derive(Debug, Deserialize)]
struct Traced<'a> {
    #[serde(rename = "org.example", borrow)]
    trace: Trace<'a>,
}

#[derive(Debug, Deserialize)]
struct Trace<'a> {
    #[serde(rename = "traceId")]
    id: &'a str,
}
