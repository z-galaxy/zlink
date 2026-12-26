//! Notified state API traits.
//!
//! This module defines traits that document the expected API for notified types. Runtime crates
//! (like `zlink-tokio` and `zlink-smol`) implement these traits on their concrete types.

use core::{
    fmt::Debug,
    future::Future,
    pin::Pin,
    task::{Context, Poll, ready},
};

use futures_util::Stream;
use pin_project_lite::pin_project;

use crate::Reply;

/// Trait for a notified state that tracks a value and broadcasts changes.
///
/// This is useful for implementing service properties that notify subscribers when they change.
pub trait State<T, ReplyParams>: Clone
where
    T: Into<ReplyParams> + Clone + Debug,
    ReplyParams: Clone + Send + 'static + Debug,
{
    /// The stream type returned by [`stream`](Self::stream).
    type Stream: futures_util::Stream<Item = Reply<ReplyParams>>;

    /// Create a new notified state with the given initial value.
    fn new(value: T) -> Self;

    /// Set the value and notify all listeners.
    fn set(&mut self, value: T) -> impl Future<Output = ()> + Send;

    /// Get the current value.
    fn get(&self) -> T;

    /// Get a stream of replies for this state.
    fn stream(&self) -> Self::Stream;

    /// Get a stream of replies for this state, that only yields one reply: the current state.
    fn stream_once(&self) -> Self::Stream;
}

pin_project! {
    /// The replies that a stream of a notified state gives, for the values out of `Values`.
    ///
    /// The runtime crates each wrap this in a type of their own.
    #[doc(hidden)]
    #[derive(Debug)]
    pub struct Replies<Values, ReplyParams> {
        // The values that the state is set to, unless the stream only gives the current one.
        #[pin]
        values: Option<Values>,
        // The value for the final reply.
        last: Option<ReplyParams>,
    }
}

impl<Values, ReplyParams> Replies<Values, ReplyParams> {
    /// A reply for each of `values`, and once those end, a final one that repeats the last of them.
    pub fn new(values: Values) -> Self {
        Self {
            values: Some(values),
            last: None,
        }
    }

    /// Only the final reply, for `value`.
    pub fn once(value: ReplyParams) -> Self {
        Self {
            values: None,
            last: Some(value),
        }
    }
}

impl<Values, ReplyParams> Stream for Replies<Values, ReplyParams>
where
    Values: Stream<Item = ReplyParams>,
    ReplyParams: Clone,
{
    type Item = Reply<ReplyParams>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.project();
        if let Some(values) = this.values.as_pin_mut()
            && let Some(value) = ready!(values.poll_next(cx))
        {
            *this.last = Some(value.clone());

            return Poll::Ready(Some(Reply::new(Some(value)).set_continues(Some(true))));
        }

        Poll::Ready(
            this.last
                .take()
                .map(|value| Reply::new(Some(value)).set_continues(Some(false))),
        )
    }
}

#[cfg(test)]
mod tests {
    use alloc::{vec, vec::Vec};

    use futures_util::{FutureExt, StreamExt, stream};

    use super::*;

    /// Each value is the parameters of a reply that says that more follow, and the last one also
    /// those of the final reply.
    #[test]
    fn each_value_gets_a_reply_and_the_last_one_two() {
        let replies = Replies::new(stream::iter([1, 2]));

        assert_eq!(
            collect(replies),
            vec![(1, Some(true)), (2, Some(true)), (2, Some(false))]
        );
    }

    /// There's no final reply for a state that is never set.
    #[test]
    fn no_values_get_no_reply() {
        assert_eq!(collect(Replies::new(stream::iter([]))), vec![]);
    }

    #[test]
    fn a_single_value_gets_the_final_reply_alone() {
        let replies = Replies::<stream::Empty<_>, _>::once(1);

        assert_eq!(collect(replies), vec![(1, Some(false))]);
    }

    /// The parameters of `replies`, along with what each says of whether more follow.
    fn collect<Values>(replies: Replies<Values, u32>) -> Vec<(u32, Option<bool>)>
    where
        Values: Stream<Item = u32>,
    {
        replies
            .map(|reply| {
                let continues = reply.continues();

                (reply.into_parameters().unwrap(), continues)
            })
            .collect()
            .now_or_never()
            .unwrap()
    }
}
