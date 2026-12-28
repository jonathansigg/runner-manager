//! Work off the UI thread. A worker thread sends its result through a channel and wakes the
//! window (it sleeps while nothing happens); the UI polls the channel every frame.

use rust_glass::{Context, Waker};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Mutex;

static WAKER: Mutex<Option<Waker>> = Mutex::new(None);

/// Keeps the window's waker for `wake`. Called once per window.
pub fn set_waker(ctx: &Context) {
    *WAKER.lock().unwrap_or_else(|e| e.into_inner()) = ctx.waker();
}

/// Asks the window for a new frame, from any thread. Does nothing without a window (tests).
pub fn wake() {
    let w = WAKER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(w) = w {
        w.wake();
    }
}

/// The result of one job on a worker thread, taken once with `poll`.
pub struct Task<T>(Option<Receiver<Result<T, String>>>);

impl<T> Default for Task<T> {
    fn default() -> Self {
        Task(None)
    }
}

impl<T: Send + 'static> Task<T> {
    pub fn spawn(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Self {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let r = catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(crate::i18n::tr("common.error")));
            let _ = tx.send(r);
            wake();
        });
        Task(Some(rx))
    }

    pub fn running(&self) -> bool {
        self.0.is_some()
    }

    /// The result in the first frame after the job ended; `None` before, after, and when idle.
    pub fn poll(&mut self) -> Option<Result<T, String>> {
        match self.0.as_ref()?.try_recv() {
            Ok(r) => {
                self.0 = None;
                Some(r)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.0 = None;
                Some(Err(crate::i18n::tr("common.error")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait<T: Send + 'static>(mut t: Task<T>) -> Result<T, String> {
        loop {
            if let Some(r) = t.poll() {
                assert!(!t.running());
                assert!(t.poll().is_none());
                return r;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn gives_the_result_once() {
        assert_eq!(wait(Task::spawn(|| Ok(7))), Ok(7));
        assert!(wait(Task::<u8>::spawn(|| panic!("boom"))).is_err());
        assert!(!Task::<u8>::default().running());
    }
}
