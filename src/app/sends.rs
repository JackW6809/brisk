//! What the user asked Brisk to send and isn't saving map data: notes,
//! Osmose marks, a sign-out. Each goes on a thread of its own, which would
//! end with the process, so they are listed here for a quit to wait on.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Instant;

/// The sends under way. Kept on the app rather than with what asked for
/// them, which may be reset or closed before they are done.
#[derive(Default)]
pub(super) struct Sends(Vec<Sending>);

struct Sending {
    /// Named for the message a quit prints.
    what: &'static str,
    /// Disconnected when the thread ends.
    done: Receiver<()>,
}

impl Sending {
    /// Waits until `until` for the thread to end; false if it is still going.
    fn wait(&self, until: Instant) -> bool {
        let left = until.saturating_duration_since(Instant::now());
        self.done.recv_timeout(left) != Err(RecvTimeoutError::Timeout)
    }
}

impl Sends {
    /// Runs `job` on a new thread.
    pub(super) fn run(&mut self, what: &'static str, job: impl FnOnce() + Send + 'static) {
        // Drops the finished ones, so they don't pile up.
        self.0.retain(|s| !s.wait(Instant::now()));
        let (alive, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _alive = alive;
            job();
        });
        self.0.push(Sending { what, done });
    }

    /// Brisk is quitting: waits until `until` for what is being sent, and
    /// returns the names of what still is.
    pub(super) fn finish(&self, until: Instant) -> Vec<&'static str> {
        let unfinished: Vec<_> = self.0.iter().filter(|s| !s.wait(until)).map(|s| s.what).collect();
        for what in &unfinished {
            eprintln!("quit while {what} was still being sent: check that it arrived");
        }
        unfinished
    }
}

#[cfg(test)]
mod sends_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn finished_sends_are_dropped_from_the_list() {
        let mut sends = Sends::default();
        sends.run("first", || {});
        assert!(sends.finish(Instant::now() + Duration::from_secs(1)).is_empty());
        sends.run("second", || {});
        assert_eq!(sends.0.len(), 1);
    }
}
