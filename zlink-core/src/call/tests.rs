//! Unit tests for `Call` serialization and deserialization.

use super::{Call, OptionalParams};
use serde::{Deserialize, Serialize};

mod std {
    use serde_json::Value;

    use super::*;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct ExtendedParams<'a> {
        #[serde(flatten)]
        middle: MiddleParams<'a>,
        metadata: &'a str,
        priority: u8,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct MiddleParams<'a> {
        #[serde(flatten)]
        base: BaseParams<'a>,
        category: &'a str,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct BaseParams<'a> {
        name: &'a str,
        value: i32,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "method", content = "parameters")]
    enum TestServiceMethods<'a> {
        #[serde(rename = "org.example.test.Simple")]
        Simple,
        #[serde(rename = "org.example.test.Method")]
        Method { name: &'a str, value: i32 },
        #[serde(rename = "org.example.test.GetInfo")]
        GetInfo { id: u32 },
        #[serde(rename = "org.example.test.Reset")]
        Reset,
        #[serde(rename = "org.example.test.WithFlattened")]
        WithFlattened(ExtendedParams<'a>),
    }

    #[test]
    fn serialize_call_with_method_only() {
        let method = TestServiceMethods::Method {
            name: "test",
            value: 42,
        };
        let call = Call::new(method);

        let json = serde_json::to_string(&call).unwrap();
        let expected =
            r#"{"method":"org.example.test.Method","parameters":{"name":"test","value":42}}"#;
        assert_eq!(json, expected);
    }

    #[test]
    fn serialize_call_with_oneway_true() {
        let method = TestServiceMethods::Simple;
        let call = Call::new(method).set_oneway(true);

        let json = serde_json::to_string(&call).unwrap();
        let expected = r#"{"method":"org.example.test.Simple","oneway":true}"#;
        assert_eq!(json, expected);
    }

    #[test]
    fn serialize_call_with_oneway_false() {
        let method = TestServiceMethods::Simple;
        let call = Call::new(method);

        let json = serde_json::to_string(&call).unwrap();
        let expected = r#"{"method":"org.example.test.Simple"}"#;
        assert_eq!(json, expected);
    }

    #[test]
    fn serialize_call_with_more_true() {
        let method = TestServiceMethods::Simple;
        let call = Call::new(method).set_more(true);

        let json = serde_json::to_string(&call).unwrap();
        let expected = r#"{"method":"org.example.test.Simple","more":true}"#;
        assert_eq!(json, expected);
    }

    #[test]
    fn serialize_call_with_upgrade_true() {
        let method = TestServiceMethods::Simple;
        let call = Call::new(method).set_upgrade(true);

        let json = serde_json::to_string(&call).unwrap();
        let expected = r#"{"method":"org.example.test.Simple","upgrade":true}"#;
        assert_eq!(json, expected);
    }

    #[test]
    fn serialize_call_with_conflicting_flags() {
        // A call may set at most one of its flags.
        for (oneway, more, upgrade) in [
            (true, true, false),
            (true, false, true),
            (false, true, true),
            (true, true, true),
        ] {
            let call = Call::new(TestServiceMethods::Simple)
                .set_oneway(oneway)
                .set_more(more)
                .set_upgrade(upgrade);

            let err = serde_json::to_string(&call).unwrap_err();
            assert!(
                err.to_string().contains("at most one of"),
                "{call:?}: {err}"
            );
        }
    }

    #[test]
    fn serialize_call_with_false_flags() {
        let method = TestServiceMethods::Simple;
        let call = Call::new(method)
            .set_oneway(false)
            .set_more(false)
            .set_upgrade(false);

        let json = serde_json::to_string(&call).unwrap();
        let expected = r#"{"method":"org.example.test.Simple"}"#;
        assert_eq!(json, expected);
    }

    #[test]
    fn serialize_call_with_method_that_is_no_object() {
        // Only the fields of an object can become members of the call.
        serde_json::to_string(&Call::new("org.example.test.Simple")).unwrap_err();
        serde_json::to_string(&Call::new(["org.example.test.Simple"])).unwrap_err();
    }

    #[test]
    fn deserialize_call_with_method_only() {
        let json =
            r#"{"method":"org.example.test.Method","parameters":{"name":"test","value":42}}"#;
        let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();

        match call.method() {
            TestServiceMethods::Method { name, value } => {
                assert_eq!(*name, "test");
                assert_eq!(*value, 42);
            }
            _ => panic!("Expected Method variant"),
        }
        assert!(!call.oneway());
        assert!(!call.more());
        assert!(!call.upgrade());
    }

    #[test]
    fn deserialize_call_with_oneway_true() {
        let json = r#"{"method":"org.example.test.Simple","oneway":true}"#;
        let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();

        assert!(matches!(call.method(), TestServiceMethods::Simple));
        assert!(call.oneway());
        assert!(!call.more());
        assert!(!call.upgrade());
    }

    #[test]
    fn deserialize_call_with_oneway_false() {
        let json = r#"{"method":"org.example.test.Simple","oneway":false}"#;
        let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();

        assert!(matches!(call.method(), TestServiceMethods::Simple));
        assert!(!call.oneway());
        assert!(!call.more());
        assert!(!call.upgrade());
    }

    #[test]
    fn deserialize_call_with_more_true() {
        let json = r#"{"method":"org.example.test.Simple","more":true}"#;
        let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();

        assert!(matches!(call.method(), TestServiceMethods::Simple));
        assert!(!call.oneway());
        assert!(call.more());
        assert!(!call.upgrade());
    }

    #[test]
    fn deserialize_call_with_upgrade_true() {
        let json = r#"{"method":"org.example.test.Simple","upgrade":true}"#;
        let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();

        assert!(matches!(call.method(), TestServiceMethods::Simple));
        assert!(!call.oneway());
        assert!(!call.more());
        assert!(call.upgrade());
    }

    #[test]
    fn deserialize_call_with_all_flags() {
        let json = r#"{"method":"org.example.test.Method","parameters":{"name":"test","value":42},"oneway":true,"more":false,"upgrade":false}"#;
        let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();

        match call.method() {
            TestServiceMethods::Method { name, value } => {
                assert_eq!(*name, "test");
                assert_eq!(*value, 42);
            }
            _ => panic!("Expected Method variant"),
        }
        assert!(call.oneway());
        assert!(!call.more());
        assert!(!call.upgrade());
    }

    #[test]
    fn deserialize_call_with_conflicting_flags() {
        // A call may set at most one of its flags.
        let jsons = [
            r#"{"method":"org.example.test.Simple","oneway":true,"more":true}"#,
            r#"{"method":"org.example.test.Simple","oneway":true,"upgrade":true}"#,
            r#"{"method":"org.example.test.Simple","more":true,"upgrade":true}"#,
            r#"{"method":"org.example.test.Simple","oneway":true,"more":true,"upgrade":true}"#,
        ];
        for json in jsons {
            let err = serde_json::from_str::<Call<TestServiceMethods<'_>>>(json).unwrap_err();
            assert!(err.to_string().contains("at most one of"), "{json}: {err}");
        }
    }

    #[test]
    fn deserialize_call_with_null_flags() {
        // The flags are nullable, and a `null` one is the same as an absent one.
        let json =
            r#"{"method":"org.example.test.Simple","oneway":null,"more":null,"upgrade":null}"#;
        let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();

        assert!(matches!(call.method(), TestServiceMethods::Simple));
        assert!(!call.oneway());
        assert!(!call.more());
        assert!(!call.upgrade());
    }

    #[test]
    fn deserialize_call_with_non_boolean_flags() {
        for flag in ["oneway", "more", "upgrade"] {
            for value in ["1", "\"true\"", "{}", "[]"] {
                let json =
                    alloc::format!(r#"{{"method":"org.example.test.Simple","{flag}":{value}}}"#);
                let err = serde_json::from_str::<Call<TestServiceMethods<'_>>>(&json).unwrap_err();
                assert!(
                    err.to_string().contains("expected a boolean"),
                    "{json}: {err}"
                );
            }
        }
    }

    #[test]
    fn deserialize_call_with_unknown_members() {
        let jsons = [
            r#"{"method":"org.example.test.Simple","extra":"ignored","oneway":true}"#,
            r#"{"oneway":true,"unknown":42,"method":"org.example.test.Simple"}"#,
            r#"{"X-Extra":{},"method":"org.example.test.Simple"}"#,
        ];
        for json in jsons {
            let err = serde_json::from_str::<Call<TestServiceMethods<'_>>>(json).unwrap_err();
            assert!(err.to_string().contains("unknown field"), "{json}: {err}");
            // Whatever the method type, even one that takes any member.
            let err = serde_json::from_str::<Call<Value>>(json).unwrap_err();
            assert!(err.to_string().contains("unknown field"), "{json}: {err}");
        }
    }

    #[test]
    fn deserialize_call_with_vendor_extensions() {
        // A method type that doesn't read the members that vendors add ignores them, whatever they
        // hold.
        let json = r#"{"org.example":{"x":1},"method":"org.example.test.Simple","oneway":true,"com.example.a":[]}"#;
        let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();

        assert!(matches!(call.method(), TestServiceMethods::Simple));
        assert!(call.oneway());
        assert!(!call.more());
        assert!(!call.upgrade());
    }

    #[test]
    fn vendor_extensions_reach_the_method_type() {
        let json = concat!(
            r#"{"method":"org.example.test.Simple","org.example":{"traceId":"abc"},"#,
            r#""oneway":true,"com.ex\u0061mple.a":[1]}"#,
        );

        // A method type that takes any member gets them, so that a relay passes them on, say.
        let call: Call<Value> = serde_json::from_str(json).unwrap();
        assert!(call.oneway());
        assert_eq!(call.method()["org.example"]["traceId"], "abc");
        // Their names can have escapes.
        assert_eq!(call.method()["com.example.a"][0], 1);
        let relayed = serde_json::to_value(&call).unwrap();
        assert_eq!(relayed, serde_json::from_str::<Value>(json).unwrap());

        // One that reads one of them gets it.
        #[derive(Debug, Deserialize)]
        struct Traced<'a> {
            method: &'a str,
            #[serde(rename = "org.example", borrow)]
            trace: Trace<'a>,
        }
        #[derive(Debug, Deserialize)]
        struct Trace<'a> {
            #[serde(rename = "traceId")]
            id: &'a str,
        }
        let call: Call<Traced<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method().method, "org.example.test.Simple");
        assert_eq!(call.method().trace.id, "abc");
    }

    #[test]
    fn deserialize_call_without_method_name() {
        // A call names its method, even where the method type takes any value.
        let json = r#"{"parameters":{"name":"x","value":1}}"#;
        let err = serde_json::from_str::<Call<Value>>(json).unwrap_err();
        assert!(err.to_string().contains("missing field `method`"), "{err}");
        for name in ["1", "null", "{}", r#"["org.example.test.Simple"]"#] {
            let json = alloc::format!(r#"{{"method":{name}}}"#);
            let err = serde_json::from_str::<Call<Value>>(&json).unwrap_err();
            assert!(
                err.to_string().contains("expected a string"),
                "{json}: {err}"
            );
        }
    }

    #[test]
    fn deserialize_malformed_call() {
        // The error tells malformed JSON from JSON that the method type doesn't take.
        let json = r#"{"method":"org.example.test.Method","parameters":{"name":"x","#;
        let err = serde_json::from_str::<Call<TestServiceMethods<'_>>>(json).unwrap_err();
        assert!(err.is_eof(), "{err}");
        let json = r#"{"method":"org.example.test.Method","parameters":{"name":"x"}}"#;
        let err = serde_json::from_str::<Call<TestServiceMethods<'_>>>(json).unwrap_err();
        assert!(err.is_data(), "{err}");
    }

    #[test]
    fn deserialize_call_with_escaped_method_name() {
        // The name can't be borrowed from JSON that escapes any of its characters.
        let json = r#"{"method":"org.example.test.Simp\u006ce"}"#;
        let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();
        assert!(matches!(call.method(), TestServiceMethods::Simple));
    }

    #[test]
    fn deserialize_call_with_method_name_as_option_or_newtype() {
        // The method type gets the name as it would from the JSON itself, whatever it takes it as.
        #[derive(Debug, Deserialize)]
        struct Name<'a>(&'a str);

        #[derive(Debug, Deserialize)]
        struct WithNewtype<'a> {
            #[serde(borrow)]
            method: Name<'a>,
        }

        #[derive(Debug, Deserialize)]
        struct WithOption<'a> {
            #[serde(borrow)]
            method: Option<&'a str>,
        }

        let json = r#"{"method":"org.example.test.Simple"}"#;
        let call: Call<WithNewtype<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method().method.0, "org.example.test.Simple");
        let call: Call<WithOption<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method().method, Some("org.example.test.Simple"));
    }

    #[test]
    fn roundtrip_serialization() {
        let method = TestServiceMethods::Method {
            name: "roundtrip",
            value: 123,
        };
        let original = Call::new(method).set_more(true);

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: Call<TestServiceMethods<'_>> = serde_json::from_str(&json).unwrap();

        match (original.method(), deserialized.method()) {
            (
                TestServiceMethods::Method {
                    name: name1,
                    value: value1,
                },
                TestServiceMethods::Method {
                    name: name2,
                    value: value2,
                },
            ) => {
                assert_eq!(name1, name2);
                assert_eq!(value1, value2);
            }
            _ => panic!("Expected Method variants"),
        }
        assert_eq!(original.oneway(), deserialized.oneway());
        assert_eq!(original.more(), deserialized.more());
        assert_eq!(original.upgrade(), deserialized.upgrade());
    }

    #[test]
    fn field_order_independence() {
        // Test with Simple method.
        let simple_jsons = [
            r#"{"method":"org.example.test.Simple","oneway":true,"more":false}"#,
            r#"{"oneway":true,"method":"org.example.test.Simple","more":false}"#,
            r#"{"more":false,"oneway":true,"method":"org.example.test.Simple"}"#,
        ];

        for json in &simple_jsons {
            let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();
            assert!(matches!(call.method(), TestServiceMethods::Simple));
            assert!(call.oneway());
            assert!(!call.more());
        }

        // Test with Method that has parameters - various field orderings.
        let method_jsons = [
            r#"{"method":"org.example.test.Method","parameters":{"name":"test","value":42},"oneway":true}"#,
            r#"{"parameters":{"name":"test","value":42},"method":"org.example.test.Method","oneway":true}"#,
            r#"{"oneway":true,"method":"org.example.test.Method","parameters":{"name":"test","value":42}}"#,
            r#"{"oneway":true,"parameters":{"name":"test","value":42},"method":"org.example.test.Method"}"#,
        ];

        for json in &method_jsons {
            let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();
            match call.method() {
                TestServiceMethods::Method { name, value } => {
                    assert_eq!(*name, "test");
                    assert_eq!(*value, 42);
                }
                _ => panic!("Expected Method variant"),
            }
            assert!(call.oneway());
        }

        // Test parameter field order within parameters object.
        let param_order_jsons = [
            r#"{"method":"org.example.test.Method","parameters":{"name":"test","value":42}}"#,
            r#"{"method":"org.example.test.Method","parameters":{"value":42,"name":"test"}}"#,
        ];

        for json in &param_order_jsons {
            let call: Call<TestServiceMethods<'_>> = serde_json::from_str(json).unwrap();
            match call.method() {
                TestServiceMethods::Method { name, value } => {
                    assert_eq!(*name, "test");
                    assert_eq!(*value, 42);
                }
                _ => panic!("Expected Method variant"),
            }
        }
    }

    #[test]
    fn comprehensive_service_methods() {
        // Demonstrates a complete service with multiple method types
        let methods = alloc::vec![
            TestServiceMethods::Simple,
            TestServiceMethods::Method {
                name: "complete",
                value: 456,
            },
            TestServiceMethods::GetInfo { id: 789 },
            TestServiceMethods::Reset,
        ];

        for method in methods {
            let call = Call::new(method.clone()).set_oneway(true);

            let json = serde_json::to_string(&call).unwrap();
            let deserialized: Call<TestServiceMethods<'_>> = serde_json::from_str(&json).unwrap();

            // Verify the method matches after roundtrip
            assert_eq!(call.oneway(), deserialized.oneway());
            assert_eq!(call.more(), deserialized.more());
            assert_eq!(call.upgrade(), deserialized.upgrade());

            // Method-specific verification
            match (call.method(), deserialized.method()) {
                (TestServiceMethods::Simple, TestServiceMethods::Simple) => {}
                (TestServiceMethods::Reset, TestServiceMethods::Reset) => {}
                (
                    TestServiceMethods::Method {
                        name: n1,
                        value: v1,
                    },
                    TestServiceMethods::Method {
                        name: n2,
                        value: v2,
                    },
                ) => {
                    assert_eq!(n1, n2);
                    assert_eq!(v1, v2);
                }
                (
                    TestServiceMethods::GetInfo { id: id1 },
                    TestServiceMethods::GetInfo { id: id2 },
                ) => {
                    assert_eq!(id1, id2);
                }
                (TestServiceMethods::WithFlattened(p1), TestServiceMethods::WithFlattened(p2)) => {
                    assert_eq!(p1, p2);
                }
                _ => panic!("Method variants don't match"),
            }
        }
    }

    #[test]
    fn serde_flatten_in_variant() {
        // Test serialization with multiple layers of flattened parameters.
        let extended_params = ExtendedParams {
            middle: MiddleParams {
                base: BaseParams {
                    name: "test_flatten",
                    value: 42,
                },
                category: "testing",
            },
            metadata: "important",
            priority: 5,
        };
        let method = TestServiceMethods::WithFlattened(extended_params);
        let call = Call::new(method).set_oneway(true);

        let json = serde_json::to_string(&call).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

        // Verify that all flattened fields appear at the top level of parameters.
        assert_eq!(parsed["method"], "org.example.test.WithFlattened");
        assert_eq!(parsed["parameters"]["name"], "test_flatten");
        assert_eq!(parsed["parameters"]["value"], 42);
        assert_eq!(parsed["parameters"]["category"], "testing");
        assert_eq!(parsed["parameters"]["metadata"], "important");
        assert_eq!(parsed["parameters"]["priority"], 5);
        assert_eq!(parsed["oneway"], true);

        // Test deserialization with flattened parameters.
        let deserialized: Call<TestServiceMethods<'_>> = serde_json::from_str(&json).unwrap();

        match deserialized.method() {
            TestServiceMethods::WithFlattened(params) => {
                assert_eq!(params.middle.base.name, "test_flatten");
                assert_eq!(params.middle.base.value, 42);
                assert_eq!(params.middle.category, "testing");
                assert_eq!(params.metadata, "important");
                assert_eq!(params.priority, 5);
            }
            _ => panic!("Expected WithFlattened variant"),
        }
        assert!(deserialized.oneway());

        // Test roundtrip serialization maintains flattened structure.
        let json2 = serde_json::to_string(&deserialized).unwrap();
        let parsed2: serde_json::Value = serde_json::from_str(&json2).unwrap();
        assert_eq!(parsed, parsed2);
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct NoParams {}

    #[derive(Debug, PartialEq, Deserialize)]
    struct AllOptional<'a> {
        name: Option<&'a str>,
        value: Option<i32>,
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct Required<'a> {
        name: &'a str,
        value: Option<i32>,
    }

    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(tag = "method", content = "parameters")]
    enum OptionalMethods<'a> {
        #[serde(rename = "org.example.test.NoParams")]
        NoParams(OptionalParams<NoParams>),
        #[serde(rename = "org.example.test.AllOptional")]
        AllOptional(#[serde(borrow)] OptionalParams<AllOptional<'a>>),
        #[serde(rename = "org.example.test.Required")]
        Required(#[serde(borrow)] OptionalParams<Required<'a>>),
    }

    fn no_params() -> OptionalMethods<'static> {
        OptionalMethods::NoParams(OptionalParams(NoParams {}))
    }

    fn all_optional(name: Option<&str>, value: Option<i32>) -> OptionalMethods<'_> {
        OptionalMethods::AllOptional(OptionalParams(AllOptional { name, value }))
    }

    #[test]
    fn deserialize_call_without_parameters() {
        // `parameters` is optional, e.g. `varlinkctl` leaves it out when it has nothing to pass.
        let json = r#"{"method":"org.example.test.AllOptional"}"#;
        let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method(), &all_optional(None, None));

        let json = r#"{"method":"org.example.test.NoParams"}"#;
        let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method(), &no_params());

        // The flags of the call are not affected.
        let json = r#"{"more":true,"method":"org.example.test.AllOptional","oneway":false}"#;
        let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method(), &all_optional(None, None));
        assert!(!call.oneway());
        assert!(call.more());
        assert!(!call.upgrade());
    }

    #[test]
    fn deserialize_call_with_empty_parameters() {
        // Others (e.g. `varlinkctl call .. '{}'`) send an empty object instead.
        let json = r#"{"method":"org.example.test.AllOptional","parameters":{}}"#;
        let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method(), &all_optional(None, None));

        let json = r#"{"method":"org.example.test.NoParams","parameters":{}}"#;
        let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method(), &no_params());
    }

    #[test]
    fn deserialize_call_with_null_parameters() {
        let json = r#"{"method":"org.example.test.AllOptional","parameters":null}"#;
        let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method(), &all_optional(None, None));

        let json = r#"{"method":"org.example.test.NoParams","parameters":null}"#;
        let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method(), &no_params());
    }

    #[test]
    fn deserialize_call_with_parameters_before_method() {
        // The parameters have to be set aside when they come before the method.
        let jsons = [
            r#"{"parameters":{},"method":"org.example.test.AllOptional"}"#,
            r#"{"parameters":null,"method":"org.example.test.AllOptional"}"#,
        ];
        for json in jsons {
            let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
            assert_eq!(call.method(), &all_optional(None, None), "{json}");
        }

        let json =
            r#"{"parameters":{"name":"a","value":7},"method":"org.example.test.AllOptional"}"#;
        let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method(), &all_optional(Some("a"), Some(7)));
    }

    #[test]
    fn deserialize_call_with_some_parameters() {
        let json = r#"{"method":"org.example.test.AllOptional","parameters":{"value":7}}"#;
        let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method(), &all_optional(None, Some(7)));

        let json = r#"{"method":"org.example.test.AllOptional","parameters":{"name":"a"}}"#;
        let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(call.method(), &all_optional(Some("a"), None));
    }

    #[test]
    fn deserialize_call_without_required_parameters() {
        // Parameters that can't be left out are still required, however the call leaves them out.
        let jsons = [
            r#"{"method":"org.example.test.Required"}"#,
            r#"{"method":"org.example.test.Required","parameters":{}}"#,
            r#"{"method":"org.example.test.Required","parameters":null}"#,
            r#"{"method":"org.example.test.Required","parameters":{"value":7}}"#,
            r#"{"parameters":null,"method":"org.example.test.Required"}"#,
        ];
        for json in jsons {
            let err = serde_json::from_str::<Call<OptionalMethods<'_>>>(json).unwrap_err();
            assert!(
                err.to_string().contains("missing field `name`"),
                "{json}: {err}"
            );
        }

        let json = r#"{"method":"org.example.test.Required","parameters":{"name":"a"}}"#;
        let call: Call<OptionalMethods<'_>> = serde_json::from_str(json).unwrap();
        assert_eq!(
            call.method(),
            &OptionalMethods::Required(OptionalParams(Required {
                name: "a",
                value: None
            }))
        );
    }
}
