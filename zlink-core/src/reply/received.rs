//! A reply as a connection receives it.

use alloc::string::String;
use core::{fmt, marker::PhantomData};

use serde::{
    Deserialize, Deserializer,
    de::{self, IgnoredAny, MapAccess, Visitor},
};

/// A reply as a connection receives it, successful or not.
///
/// Deserializing one fails on a member that's neither one of these nor a vendor extension, as the
/// Varlink specification has the connection be closed on such a reply. The vendor extensions are
/// ignored, as the specification recommends.
#[derive(Debug)]
pub(crate) struct Received<Params> {
    pub(crate) error: Option<String>,
    pub(crate) parameters: Option<Params>,
    pub(crate) continues: Option<bool>,
}

impl<'de, Params> Deserialize<'de> for Received<Params>
where
    Params: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(ReceivedVisitor(PhantomData))
    }
}

struct ReceivedVisitor<Params>(PhantomData<Params>);

impl<'de, Params> Visitor<'de> for ReceivedVisitor<Params>
where
    Params: Deserialize<'de>,
{
    type Value = Received<Params>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a reply")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        // Each of them is `Some` once it's read, even if it's `null`, to tell a member that's given
        // twice.
        let mut error = None;
        let mut parameters = None;
        let mut continues = None;
        while let Some(member) = map.next_key()? {
            match member {
                Member::Error if error.is_some() => {
                    return Err(de::Error::duplicate_field("error"));
                }
                Member::Error => error = Some(map.next_value()?),
                Member::Parameters if parameters.is_some() => {
                    return Err(de::Error::duplicate_field("parameters"));
                }
                Member::Parameters => parameters = Some(map.next_value()?),
                Member::Continues if continues.is_some() => {
                    return Err(de::Error::duplicate_field("continues"));
                }
                Member::Continues => continues = Some(map.next_value()?),
                Member::Extension => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }

        Ok(Received {
            error: error.flatten(),
            parameters: parameters.flatten(),
            continues: continues.flatten(),
        })
    }
}

/// A member of a reply, which the Varlink specification defines, unless it's a vendor extension.
///
/// Deserializing one fails on any other member.
enum Member {
    Error,
    Parameters,
    Continues,
    /// A vendor extension, whose name has a `.`, unlike those of the members that the
    /// specification defines.
    Extension,
}

impl<'de> Deserialize<'de> for Member {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct MemberVisitor;

        impl Visitor<'_> for MemberVisitor {
            type Value = Member;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the name of a member of a reply")
            }

            fn visit_str<E>(self, name: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                let member = match name {
                    "error" => Member::Error,
                    "parameters" => Member::Parameters,
                    "continues" => Member::Continues,
                    _ if name.contains('.') => Member::Extension,
                    _ => {
                        return Err(E::unknown_field(
                            name,
                            &["error", "parameters", "continues"],
                        ));
                    }
                };

                Ok(member)
            }
        }

        deserializer.deserialize_identifier(MemberVisitor)
    }
}
