use core::task::Poll;

/// Poll `items` in turn with `poll`, from the one at the index `start` on, until one is ready,
/// whose index comes with its output.
///
/// An index past the last item wraps around, so a server that starts after the item that was ready
/// last has them all take turns, in which none can hold up the others.
pub(super) fn poll_in_turn<Item, Output>(
    items: &mut [Item],
    start: usize,
    mut poll: impl FnMut(&mut Item) -> Poll<Output>,
) -> Poll<(usize, Output)> {
    let start = start % items.len().max(1);
    for idx in (start..items.len()).chain(0..start) {
        if let Poll::Ready(output) = poll(&mut items[idx]) {
            return Poll::Ready((idx, output));
        }
    }

    Poll::Pending
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_ready_item_from_the_start_on_is_picked() {
        assert_eq!(pick(0, [true, true, true]), Some(0));
        assert_eq!(pick(1, [true, true, true]), Some(1));
        assert_eq!(pick(1, [true, false, true]), Some(2));
    }

    #[test]
    fn index_past_the_last_item_wraps_around() {
        // The items before the start get their turn after those from it on.
        assert_eq!(pick(1, [true, false]), Some(0));
        // So does a start past the last item, as when the last one was ready before.
        assert_eq!(pick(2, [true, true]), Some(0));
        assert_eq!(pick(5, [true, true]), Some(1));
    }

    #[test]
    fn nothing_is_picked_unless_ready() {
        assert_eq!(pick(1, [false, false]), None);
        assert_eq!(pick(0, []), None);
        assert_eq!(pick(1, []), None);
    }

    /// The index of the item that is ready first, polling from the one at `start` on, where the
    /// items are ready as `ready` tells.
    fn pick<const N: usize>(start: usize, mut ready: [bool; N]) -> Option<usize> {
        let poll = |ready: &mut bool| {
            if *ready {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        };

        match poll_in_turn(&mut ready, start, poll) {
            Poll::Ready((idx, ())) => Some(idx),
            Poll::Pending => None,
        }
    }
}
