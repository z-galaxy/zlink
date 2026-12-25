use std::{
    fmt::Debug,
    pin::Pin,
    task::{Context, Poll},
};

use crate::{Reply, notified::traits::Replies};
use tokio::sync::broadcast;
use tokio_stream::{
    StreamExt,
    adapters::FilterMap,
    wrappers::{BroadcastStream, errors::BroadcastStreamRecvError},
};

/// A notified state (e.g a field) of a service implementation.
#[derive(Debug, Clone)]
pub struct State<T, ReplyParams> {
    value: T,
    tx: broadcast::Sender<ReplyParams>,
}

impl<T, ReplyParams> zlink_core::notified::State<T, ReplyParams> for State<T, ReplyParams>
where
    T: Into<ReplyParams> + Clone + Debug + Send,
    ReplyParams: Clone + Send + 'static + Debug,
{
    type Stream = Stream<ReplyParams>;

    /// Create a new notified field.
    fn new(value: T) -> Self {
        let (tx, _) = broadcast::channel(1);

        Self { value, tx }
    }

    /// Set the value of the notified field and notify all listeners.
    async fn set(&mut self, value: T) {
        self.value = value.clone();
        // Failure means that there are currently no receivers and that's ok.
        let _ = self.tx.send(value.into());
    }

    /// Get the value of the notified field.
    fn get(&self) -> T {
        self.value.clone()
    }

    /// Get a stream of replies for the notified field.
    fn stream(&self) -> Stream<ReplyParams> {
        // An error means that some intermediate values were missed. That's OK, as long as we get
        // the latest value.
        let values = BroadcastStream::new(self.tx.subscribe()).filter_map(Result::ok as fn(_) -> _);

        Stream(Replies::new(values))
    }

    /// A stream of replies for this state, that only yields one reply: the current state.
    fn stream_once(&self) -> Stream<ReplyParams> {
        Stream(Replies::once(self.get().into()))
    }
}

/// The stream to use as the [`zlink_core::Service::ReplyStream`] in service implementation when
/// using [`State`].
#[derive(Debug)]
pub struct Stream<ReplyParams>(Replies<Values<ReplyParams>, ReplyParams>);

impl<ReplyParams> futures_util::Stream for Stream<ReplyParams>
where
    ReplyParams: Clone + Send + 'static,
{
    type Item = Reply<ReplyParams>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.0).poll_next(cx)
    }
}

/// The values that a state is set to, but for those that the stream missed.
type Values<ReplyParams> = FilterMap<
    BroadcastStream<ReplyParams>,
    fn(Result<ReplyParams, BroadcastStreamRecvError>) -> Option<ReplyParams>,
>;

#[cfg(test)]
mod tests {
    use zlink_core::notified::State as _;

    use super::*;

    /// A stream that isn't polled in between two changes of the state only gets the latest value.
    #[tokio::test]
    async fn streams_skip_the_values_that_they_missed() {
        let mut state = State::<u32, u32>::new(1);
        let mut stream = state.stream();
        state.set(2).await;
        state.set(3).await;

        let reply = stream.next().await.unwrap();
        assert_eq!(reply.continues(), Some(true));
        assert_eq!(reply.into_parameters(), Some(3));
    }
}
