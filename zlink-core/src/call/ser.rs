use core::ops::Not;

use serde::{Serialize, Serializer, ser::Error};

use super::{CONFLICTING_FLAGS, Call};

impl<M> Serialize for Call<M>
where
    M: Serialize,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if self.has_conflicting_flags() {
            return Err(S::Error::custom(CONFLICTING_FLAGS));
        }

        Members {
            method: &self.method,
            oneway: self.oneway,
            more: self.more,
            upgrade: self.upgrade,
        }
        .serialize(serializer)
    }
}

/// The members of a call. The flags are left out unless they are set.
#[derive(Serialize)]
struct Members<'a, M> {
    /// The `method` and the `parameters`.
    #[serde(flatten)]
    method: &'a M,
    #[serde(skip_serializing_if = "Not::not")]
    oneway: bool,
    #[serde(skip_serializing_if = "Not::not")]
    more: bool,
    #[serde(skip_serializing_if = "Not::not")]
    upgrade: bool,
}
