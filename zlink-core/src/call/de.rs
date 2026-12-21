use alloc::{borrow::Cow, string::String};
use core::{cell::Cell, fmt, marker::PhantomData};

use serde::{
    Deserialize, Deserializer,
    de::{
        self, DeserializeSeed, IntoDeserializer, MapAccess, Visitor,
        value::{BorrowedStrDeserializer, MapAccessDeserializer},
    },
};

use super::Call;

impl<'de, M> Deserialize<'de> for Call<M>
where
    M: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct CallVisitor<M>(PhantomData<M>);

        impl<'de, M> Visitor<'de> for CallVisitor<M>
        where
            M: Deserialize<'de>,
        {
            type Value = Call<M>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(
                    f,
                    "a map with optional booleans and flattened method fields"
                )
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                // 1) Prepare interior-mutable storage for optionals
                let oneway_cell = Cell::new(None);
                let more_cell = Cell::new(None);
                let upgrade_cell = Cell::new(None);

                // 2) Streaming adapter capturing booleans by Cell refs
                struct FilterMap<'a, MAcc> {
                    inner: MAcc,
                    oneway: &'a Cell<Option<bool>>,
                    more: &'a Cell<Option<bool>>,
                    upgrade: &'a Cell<Option<bool>>,
                }
                impl<'de, 'a, MAcc> MapAccess<'de> for FilterMap<'a, MAcc>
                where
                    MAcc: MapAccess<'de>,
                {
                    type Error = MAcc::Error;

                    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, MAcc::Error>
                    where
                        K: DeserializeSeed<'de>,
                    {
                        while let Some(member) = self.inner.next_key()? {
                            let flag = match member {
                                Member::Method(name) => {
                                    return seed.deserialize(name.into_deserializer()).map(Some);
                                }
                                Member::Oneway => self.oneway,
                                Member::More => self.more,
                                Member::Upgrade => self.upgrade,
                                // The method type can borrow the name of an extension, unless it
                                // has escapes.
                                Member::Extension(Cow::Borrowed(name)) => {
                                    return seed
                                        .deserialize(BorrowedStrDeserializer::new(name))
                                        .map(Some);
                                }
                                Member::Extension(Cow::Owned(name)) => {
                                    return seed.deserialize(name.into_deserializer()).map(Some);
                                }
                            };
                            // The flags are nullable, and a `null` one is the same as an absent
                            // one.
                            flag.set(self.inner.next_value()?);
                        }
                        Ok(None)
                    }

                    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, MAcc::Error>
                    where
                        V: DeserializeSeed<'de>,
                    {
                        self.inner.next_value_seed(seed)
                    }
                }

                // 3) Deserialize method: M using our FilterMap
                let filter = FilterMap {
                    inner: map,
                    oneway: &oneway_cell,
                    more: &more_cell,
                    upgrade: &upgrade_cell,
                };
                let method = M::deserialize(MapAccessDeserializer::new(filter))
                    .map_err(de::Error::custom)?;

                // 4) Extract boolean fields from Cells
                let oneway = oneway_cell.get().unwrap_or_default();
                let more = more_cell.get().unwrap_or_default();
                let upgrade = upgrade_cell.get().unwrap_or_default();
                if [oneway, more, upgrade].iter().filter(|flag| **flag).count() > 1 {
                    return Err(de::Error::custom(
                        "a call may set at most one of `oneway`, `more` and `upgrade`",
                    ));
                }

                Ok(Call {
                    method,
                    oneway,
                    more,
                    upgrade,
                })
            }
        }

        deserializer.deserialize_map(CallVisitor(PhantomData))
    }
}

/// A member of a call, which the Varlink specification defines, unless it's a vendor extension.
///
/// Deserializing one fails on any other member, as the specification has servers close the
/// connection on a call with such a member.
enum Member<'de> {
    /// `method` or `parameters`, which the method type reads.
    Method(&'static str),
    Oneway,
    More,
    Upgrade,
    /// A vendor extension, whose name has a `.`, unlike those of the members that the
    /// specification defines. The method type gets it, to read it or to ignore it: the
    /// specification recommends ignoring the extensions that an implementation doesn't know.
    Extension(Cow<'de, str>),
}

impl<'de> Deserialize<'de> for Member<'de> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct MemberVisitor;

        impl<'de> Visitor<'de> for MemberVisitor {
            type Value = Member<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the name of a member of a call")
            }

            fn visit_borrowed_str<E>(self, name: &'de str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(Member::defined(name)?.unwrap_or(Member::Extension(Cow::Borrowed(name))))
            }

            fn visit_str<E>(self, name: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(Member::defined(name)?
                    .unwrap_or_else(|| Member::Extension(Cow::Owned(String::from(name)))))
            }
        }

        deserializer.deserialize_identifier(MemberVisitor)
    }
}

impl Member<'static> {
    /// The member named `name` that the specification defines, or `None` for a vendor extension.
    fn defined<E>(name: &str) -> Result<Option<Self>, E>
    where
        E: de::Error,
    {
        let member = match name {
            "method" => Member::Method("method"),
            "parameters" => Member::Method("parameters"),
            "oneway" => Member::Oneway,
            "more" => Member::More,
            "upgrade" => Member::Upgrade,
            _ if name.contains('.') => return Ok(None),
            _ => {
                return Err(E::unknown_field(
                    name,
                    &["method", "parameters", "oneway", "more", "upgrade"],
                ));
            }
        };

        Ok(Some(member))
    }
}
