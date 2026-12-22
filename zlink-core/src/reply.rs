//! Method reply API.

use core::fmt;

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{IgnoredAny, MapAccess, Visitor},
};

mod infallible;
pub use infallible::Infallible;
mod received;
pub(crate) use received::Received;

/// A successful method call reply.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reply<Params> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) parameters: Option<Params>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) continues: Option<bool>,
}

impl<Params> Reply<Params> {
    /// Create a new reply.
    pub fn new(parameters: Option<Params>) -> Self {
        Self {
            parameters,
            continues: None,
        }
    }

    /// Set the continues flag.
    pub fn set_continues(mut self, continues: Option<bool>) -> Self {
        self.continues = continues;
        self
    }

    /// The parameters of the reply.
    pub fn parameters(&self) -> Option<&Params> {
        self.parameters.as_ref()
    }

    /// Convert the reply into its parameters.
    pub fn into_parameters(self) -> Option<Params> {
        self.parameters
    }

    /// If there are more replies to come.
    pub fn continues(&self) -> Option<bool> {
        self.continues
    }

    /// Map the parameters of this reply using the provided function.
    pub fn map<U, F>(self, f: F) -> Reply<U>
    where
        F: FnOnce(Params) -> U,
    {
        Reply {
            parameters: self.parameters.map(f),
            continues: self.continues,
        }
    }
}

impl<Params> From<Params> for Reply<Params> {
    fn from(parameters: Params) -> Self {
        Self::new(Some(parameters))
    }
}

/// A reply result.
pub type Result<Params, Error> = core::result::Result<Reply<Params>, Error>;

/// The parameters of a reply that has none.
///
/// Services differ in what they send for the parameters of a reply that has none: some leave them
/// out, others send an empty object. `()` takes no object, so a proxy method that returns `()`
/// receives the parameters of its replies as this instead. It takes any object, and ignores its
/// fields, as a reply type ignores those that it doesn't know. It rejects anything else, as the
/// parameters of a reply are an object, if any.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoParameters;

impl<'de> Deserialize<'de> for NoParameters {
    fn deserialize<D>(deserializer: D) -> core::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(NoParametersVisitor)
    }
}

struct NoParametersVisitor;

impl<'de> Visitor<'de> for NoParametersVisitor {
    type Value = NoParameters;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the parameters of a reply, as an object")
    }

    fn visit_map<A>(self, mut map: A) -> core::result::Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}

        Ok(NoParameters)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_parameters() {
        for (json, parameters) in [
            (r#"{}"#, None),
            (r#"{"parameters":null}"#, None),
            (r#"{"parameters":{}}"#, Some(NoParameters)),
            (
                r#"{"parameters":{"unknown":[1,{"nested":true}]}}"#,
                Some(NoParameters),
            ),
        ] {
            let reply: Reply<NoParameters> = serde_json::from_str(json).unwrap();
            assert_eq!(reply.into_parameters(), parameters, "{json}");
        }

        for json in [
            r#"{"parameters":false}"#,
            r#"{"parameters":1}"#,
            r#"{"parameters":"none"}"#,
            r#"{"parameters":[]}"#,
        ] {
            serde_json::from_str::<Reply<NoParameters>>(json).unwrap_err();
        }
    }
}
