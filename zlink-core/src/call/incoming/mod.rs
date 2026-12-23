//! The method calls that a server receives, which it answers with an error where their parameters
//! don't fit their methods.

use alloc::{
    borrow::Cow,
    string::{String, ToString},
    vec::{self, Vec},
};
use core::{fmt, marker::PhantomData};

use serde::{
    Deserialize, Deserializer,
    de::{
        self, DeserializeSeed, IntoDeserializer, MapAccess, Visitor,
        value::{BorrowedStrDeserializer, MapAccessDeserializer},
    },
    forward_to_deserialize_any,
};
use serde_json::value::RawValue;

use super::{Call, de::MethodName};

/// A method call that a server received.
#[derive(Debug)]
pub(crate) enum Incoming<M> {
    /// A call whose parameters fit its method.
    Call(Call<M>),
    /// A call that is well-formed, but whose parameters don't fit its method.
    ///
    /// The Varlink specification has a service answer such a call with an
    /// `org.varlink.service.InvalidParameter` error, which names the parameter, rather than close
    /// the connection as it does on a malformed message.
    InvalidParameter {
        /// The parameter: one that the method doesn't have, one that it needs and the call lacks,
        /// one that the call passes more than once, or one of a value that isn't valid.
        parameter: String,
        /// Whether the call is oneway, and so gets no reply.
        oneway: bool,
    },
}

impl<'de, M> Incoming<M>
where
    M: Deserialize<'de>,
{
    /// The method call in `json`, given `call`, the outcome of deserializing `json` as a `Call<M>`.
    ///
    /// A call that fails to be deserialized is malformed, unless all but its parameters are
    /// well-formed, and one of the parameters keeps `M` from being deserialized. As serde's errors
    /// tell no more than a message, `M` is deserialized again to tell that, from the method and
    /// the parameters of the call alone, by a deserializer whose error names the parameter that
    /// it's about, if any. An error about a field of the call itself, such as a vendor extension
    /// that `M` needs, is about no parameter.
    pub(crate) fn new(
        call: serde_json::Result<Call<M>>,
        json: &'de str,
    ) -> serde_json::Result<Self> {
        let e = match call {
            Ok(call) => return Ok(Incoming::Call(call)),
            Err(e) => e,
        };
        let Ok(call) = serde_json::from_str::<Call<Envelope<'de>>>(json) else {
            return Err(e);
        };
        let oneway = call.oneway();
        let Envelope { method, parameters } = call.method;
        let access = CallAccess {
            method: Some(method),
            parameters: Some(parameters.unwrap_or_default()),
            value: None,
        };
        match M::deserialize(MapAccessDeserializer::new(access)) {
            Err(Mismatch::Parameter(parameter)) => {
                Ok(Incoming::InvalidParameter { parameter, oneway })
            }
            Ok(_) | Err(Mismatch::Field(_) | Mismatch::Other) => Err(e),
        }
    }
}

/// The `method` and `parameters` of a method call, with each of the parameters as it is.
#[derive(Debug, Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    method: Cow<'a, str>,
    // Like the method types, this takes `null` parameters for none.
    #[serde(borrow)]
    parameters: Option<Parameters<'a>>,
}

/// The parameters of a method call, by name, in the order that they come in, those passed more
/// than once as often as they are, for the method type to tell.
#[derive(Debug, Default)]
struct Parameters<'a>(Vec<(Cow<'a, str>, &'a RawValue)>);

impl<'de: 'a, 'a> Deserialize<'de> for Parameters<'a> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ParametersVisitor<'a>(PhantomData<Parameters<'a>>);

        impl<'de: 'a, 'a> Visitor<'de> for ParametersVisitor<'a> {
            type Value = Parameters<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the parameters of a method call")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut parameters = Vec::new();
                while let Some((Name(name), value)) = map.next_entry()? {
                    parameters.push((name, value));
                }

                Ok(Parameters(parameters))
            }
        }

        deserializer.deserialize_map(ParametersVisitor(PhantomData))
    }
}

/// The name of a parameter, which borrows from the input unless it has escapes.
#[derive(Debug, Deserialize)]
struct Name<'a>(#[serde(borrow)] Cow<'a, str>);

/// Why a method type fails to be deserialized from a method call.
#[derive(Debug)]
enum Mismatch {
    /// Because of this parameter (see [`Incoming::InvalidParameter`]).
    Parameter(String),
    /// Because of this field, which is a parameter only if it's one of the parameters.
    Field(String),
    /// Because of anything else, which can't be told.
    Other,
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mismatch::Parameter(parameter) => write!(f, "invalid parameter `{parameter}`"),
            Mismatch::Field(field) => write!(f, "invalid field `{field}`"),
            Mismatch::Other => f.write_str("the call doesn't fit its method"),
        }
    }
}

impl core::error::Error for Mismatch {}

impl de::Error for Mismatch {
    fn custom<T>(_msg: T) -> Self
    where
        T: fmt::Display,
    {
        Mismatch::Other
    }

    // A field that's unknown, missing or given twice is a parameter only where it's one of the
    // parameters, which `CallAccess` tells. A method type that reads the call in full before it
    // reads the parameters, as an untagged or an internally tagged enum does, reports those as
    // fields of the call too.

    fn unknown_field(field: &str, _expected: &'static [&'static str]) -> Self {
        Mismatch::Field(field.to_string())
    }

    fn missing_field(field: &'static str) -> Self {
        Mismatch::Field(field.to_string())
    }

    fn duplicate_field(field: &'static str) -> Self {
        Mismatch::Field(field.to_string())
    }
}

/// A method call as a map of its `method` and its `parameters`, which a method type is
/// deserialized from.
///
/// The parameters are there even if the call has none, as an empty object, so that a method type
/// reports the parameters that it needs as missing, rather than the `parameters` themselves.
struct CallAccess<'de> {
    /// The method, until its value is given.
    method: Option<Cow<'de, str>>,
    /// The parameters, until their value is given.
    parameters: Option<Parameters<'de>>,
    /// The value to give next, between its key and itself.
    value: Option<CallValue<'de>>,
}

/// The value of a member of a [`CallAccess`].
enum CallValue<'de> {
    Method(Cow<'de, str>),
    Parameters(Parameters<'de>),
}

impl<'de> MapAccess<'de> for CallAccess<'de> {
    type Error = Mismatch;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Mismatch>
    where
        K: DeserializeSeed<'de>,
    {
        let (key, value) = if let Some(method) = self.method.take() {
            ("method", CallValue::Method(method))
        } else if let Some(parameters) = self.parameters.take() {
            ("parameters", CallValue::Parameters(parameters))
        } else {
            return Ok(None);
        };
        self.value = Some(value);

        seed.deserialize(key.into_deserializer()).map(Some)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Mismatch>
    where
        V: DeserializeSeed<'de>,
    {
        match self.value.take() {
            // The method type gets the name as it does from the call itself.
            Some(CallValue::Method(method)) => deserialize_str(&method, MethodName(seed)),
            Some(CallValue::Parameters(parameters)) => seed
                .deserialize(ParametersDeserializer {
                    parameters: parameters.0.into_iter(),
                    value: None,
                })
                // The fields of the parameters are the parameters.
                .map_err(|mismatch| match mismatch {
                    Mismatch::Field(field) => Mismatch::Parameter(field),
                    mismatch => mismatch,
                }),
            None => Err(Mismatch::Other),
        }
    }
}

/// The parameters of a method call, as an object, or an option of one, of which each value is
/// deserialized from the JSON of the parameter.
struct ParametersDeserializer<'de> {
    parameters: vec::IntoIter<(Cow<'de, str>, &'de RawValue)>,
    /// The parameter whose value to give next, between its key and its value.
    value: Option<(Cow<'de, str>, &'de RawValue)>,
}

impl<'de> Deserializer<'de> for ParametersDeserializer<'de> {
    type Error = Mismatch;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Mismatch>
    where
        V: Visitor<'de>,
    {
        visitor.visit_map(self)
    }

    // The method types take the parameters for an option (see `OptionalParams`).
    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, Mismatch>
    where
        V: Visitor<'de>,
    {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Mismatch>
    where
        V: Visitor<'de>,
    {
        visitor.visit_newtype_struct(self)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf unit
        unit_struct seq tuple tuple_struct map struct enum identifier ignored_any
    }
}

impl<'de> MapAccess<'de> for ParametersDeserializer<'de> {
    type Error = Mismatch;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Mismatch>
    where
        K: DeserializeSeed<'de>,
    {
        let Some((name, value)) = self.parameters.next() else {
            return Ok(None);
        };
        // As from the call itself, the method type can take the name in a newtype.
        let key = deserialize_str(&name, MethodName(seed))?;
        self.value = Some((name, value));

        Ok(Some(key))
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Mismatch>
    where
        V: DeserializeSeed<'de>,
    {
        let Some((name, value)) = self.value.take() else {
            return Err(Mismatch::Other);
        };

        // Whatever is wrong with the value, it's the parameter that's invalid.
        seed.deserialize(&mut serde_json::Deserializer::from_str(value.get()))
            .map_err(|_| Mismatch::Parameter(name.into_owned()))
    }
}

/// Deserialize `seed` from `s`, as a string borrowed from the input if `s` is.
fn deserialize_str<'de, S>(s: &Cow<'de, str>, seed: S) -> Result<S::Value, Mismatch>
where
    S: DeserializeSeed<'de>,
{
    match s {
        Cow::Borrowed(s) => seed.deserialize(BorrowedStrDeserializer::new(s)),
        Cow::Owned(s) => seed.deserialize(s.as_str().into_deserializer()),
    }
}

#[cfg(test)]
mod tests;
