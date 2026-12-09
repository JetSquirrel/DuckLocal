//! Helpers the tests share.

use gpui_kit::{Task, TestAppContext};

/// `gpui_kit::open_window` opens its window on a later turn of the loop and
/// answers with a task. A test wants the window now: `.opened(cx)` runs the
/// loop until it is open and hands back what the task resolved to.
pub trait Opened<T> {
    fn opened(self, cx: &mut TestAppContext) -> T;
}

impl<T: 'static> Opened<T> for Task<T> {
    #[track_caller]
    fn opened(self, cx: &mut TestAppContext) -> T {
        use std::future::Future as _;
        cx.run_until_parked();
        let mut task = std::pin::pin!(self);
        match task
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        {
            std::task::Poll::Ready(output) => output,
            std::task::Poll::Pending => panic!("the window has not opened after the loop parked"),
        }
    }
}
