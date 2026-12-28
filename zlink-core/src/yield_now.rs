//! A yield that works with any async runtime.

use core::{future::poll_fn, task::Poll};

/// Let the other futures of the task, and the runtime, run before going on.
pub(crate) async fn yield_now() {
    let mut yielded = false;
    poll_fn(|cx| {
        if yielded {
            return Poll::Ready(());
        }
        yielded = true;
        cx.waker().wake_by_ref();

        Poll::Pending
    })
    .await
}
