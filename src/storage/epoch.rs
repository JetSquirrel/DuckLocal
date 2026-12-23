//! Which workspace a background task belongs to.
//!
//! The window's connection and its history store are process-wide, and moving
//! to another workspace swaps both. Work already on another thread by then
//! (a query recording how it went, a debounced save of the open tabs) would
//! find the new workspace's store in place and write the old one's state into
//! it. So the window starts its background work through [`unblock`], which
//! tags it with the epoch it started in, and the two connections refuse a
//! task whose epoch has passed.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Result};

static CURRENT: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The epoch of the task on this thread; `None` for work that is not a
    /// task's, such as the window's own thread and a command's.
    static TASK: Cell<Option<Epoch>> = const { Cell::new(None) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Epoch(u64);

impl Epoch {
    pub(crate) fn now() -> Self {
        Self(CURRENT.load(Ordering::SeqCst))
    }

    pub(crate) fn has_passed(self) -> bool {
        self != Self::now()
    }

    /// Run `f` as a task of this epoch.
    pub(crate) fn run<T>(self, f: impl FnOnce() -> T) -> T {
        struct Restore(Option<Epoch>);
        impl Drop for Restore {
            fn drop(&mut self) {
                TASK.set(self.0);
            }
        }
        let _restore = Restore(TASK.replace(Some(self)));
        f()
    }
}

/// `smol::unblock`, for work that belongs to the workspace open now.
pub(crate) fn unblock<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> smol::Task<T> {
    let epoch = Epoch::now();
    smol::unblock(move || epoch.run(f))
}

/// Refuse a task left over from a workspace the window has moved on from.
/// Call it with the connection's lock held: [`advance`] comes before the
/// connection is swapped, so a task that gets past this has the old one.
pub(crate) fn check() -> Result<()> {
    if TASK.get().is_some_and(Epoch::has_passed) {
        bail!("The window has moved to another workspace");
    }
    Ok(())
}

/// Every task started so far belongs to the past.
pub(super) fn advance() {
    CURRENT.fetch_add(1, Ordering::SeqCst);
}
