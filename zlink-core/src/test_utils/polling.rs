//! Polling futures as a runtime does.

use alloc::{sync::Arc, task::Wake};
use core::{
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
    task::{Context, Poll, Waker},
};

/// Poll `future` until it's done, or until nothing wakes it any more. The output is `None` then.
pub fn poll_while_woken<Fut>(mut future: Pin<&mut Fut>) -> Option<Fut::Output>
where
    Fut: Future,
{
    let woken = Arc::new(Woken(AtomicBool::new(true)));
    let waker = Waker::from(woken.clone());
    let mut cx = Context::from_waker(&waker);
    while woken.0.swap(false, Ordering::Relaxed) {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return Some(output);
        }
    }

    None
}

/// Whether something woke the future since its last poll.
struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Relaxed);
    }
}
