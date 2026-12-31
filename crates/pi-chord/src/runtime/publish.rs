//! One FIFO queue for every observer notification — port of
//! `packages/chord/src/publish.ts`.
//!
//! Problem: notifying observers synchronously from inside a write lets a
//! re-entrant write overtake the write being published. Example: subscriber A
//! reacts to `n = 1` by writing `n = 2`; subscriber B then sees 2 before 1.
//! Solution: a publication first adopts every revision it makes, then enqueues
//! its notifications. Notifications run in enqueue order, so every observer
//! sees revisions in adoption order. [`hold_publications`] defers delivery
//! until a multi-step change (a reload commit) is complete.
//!
//! The queue is per thread, like the single-threaded JavaScript event loop it
//! comes from: hosts that live on one thread share one ordering.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

type Task = Box<dyn FnOnce()>;

thread_local! {
    static QUEUE: RefCell<VecDeque<Task>> = const { RefCell::new(VecDeque::new()) };
    static HELD: Cell<usize> = const { Cell::new(0) };
    static DRAINING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `task` after everything enqueued before it. Tasks must not panic.
pub fn enqueue(task: impl FnOnce() + 'static) {
    QUEUE.with(|queue| queue.borrow_mut().push_back(Box::new(task)));
    drain();
}

/// Delivers nothing until `f` returns, then everything it enqueued, in order.
pub fn hold_publications<T>(f: impl FnOnce() -> T) -> T {
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            HELD.with(|held| held.set(held.get() - 1));
            drain();
        }
    }
    HELD.with(|held| held.set(held.get() + 1));
    let _release = Release;
    f()
}

fn drain() {
    if DRAINING.with(Cell::get) || HELD.with(Cell::get) > 0 {
        return;
    }
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            DRAINING.with(|draining| draining.set(false));
        }
    }
    DRAINING.with(|draining| draining.set(true));
    let _done = Done;
    while let Some(task) = QUEUE.with(|queue| queue.borrow_mut().pop_front()) {
        task();
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    #[test]
    fn reentrant_enqueue_runs_after_the_current_task() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let outer = Rc::clone(&log);
        enqueue(move || {
            outer.borrow_mut().push("a1");
            let inner = Rc::clone(&outer);
            enqueue(move || inner.borrow_mut().push("a2"));
            outer.borrow_mut().push("a1-end");
        });
        let second = Rc::clone(&log);
        enqueue(move || second.borrow_mut().push("b"));
        assert_eq!(*log.borrow(), ["a1", "a1-end", "a2", "b"]);
    }

    #[test]
    fn hold_defers_until_the_closure_returns() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let inside = Rc::clone(&log);
        hold_publications(|| {
            let task = Rc::clone(&inside);
            enqueue(move || task.borrow_mut().push("task"));
            inside.borrow_mut().push("body");
        });
        assert_eq!(*log.borrow(), ["body", "task"]);
    }

    #[test]
    fn nested_holds_release_at_the_outermost_return() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let outer = Rc::clone(&log);
        hold_publications(|| {
            hold_publications(|| {
                let task = Rc::clone(&outer);
                enqueue(move || task.borrow_mut().push("task"));
            });
            outer.borrow_mut().push("after-inner");
        });
        assert_eq!(*log.borrow(), ["after-inner", "task"]);
    }
}
