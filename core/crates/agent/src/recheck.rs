//! macOS answers the event-posting permission check once per process, so a
//! grant made while the helper runs only shows to a new process. Ask one.

use std::process::Child;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct Recheck {
    child: Option<Child>,
    asked: Option<Instant>,
}

impl Recheck {
    /// True once a fresh process reports the grant in bit 1 of its exit
    /// code. Called from the heartbeat, so it never waits for that process.
    pub fn poll(&mut self, now: Instant, spawn: impl FnOnce() -> std::io::Result<Child>) -> bool {
        if let Some(child) = &mut self.child {
            let status = match child.try_wait() {
                Ok(None) => return false,
                Ok(Some(status)) => status.code(),
                Err(_) => None,
            };
            self.child = None;
            return status.is_some_and(|code| code & 2 != 0);
        }
        if self.asked.is_none_or(|at| now.duration_since(at) >= EVERY) {
            self.asked = Some(now);
            self.child = spawn().ok();
        }
        false
    }
}

impl Drop for Recheck {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    fn exits(code: u8) -> std::io::Result<Child> {
        Command::new("sh")
            .args(["-c", &format!("exit {code}")])
            .spawn()
    }

    fn settle(recheck: &mut Recheck, now: Instant) -> bool {
        for _ in 0..500 {
            if recheck.child.is_none() {
                return false;
            }
            if recheck.poll(now, || panic!("asked again too early")) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("probe never exited");
    }

    #[test]
    fn a_fresh_process_reports_the_late_grant() {
        let now = Instant::now();
        for (code, granted) in [(2, true), (3, true), (0, false), (1, false)] {
            let mut recheck = Recheck::default();
            assert!(
                !recheck.poll(now, || exits(code)),
                "never waits for the probe"
            );
            assert_eq!(settle(&mut recheck, now), granted, "exit code {code}");
        }
    }

    #[test]
    fn asks_again_only_after_the_interval() {
        let start = Instant::now();
        let mut recheck = Recheck::default();
        let asked = std::cell::Cell::new(0);
        let ask = |recheck: &mut Recheck, now| {
            recheck.poll(now, || {
                asked.set(asked.get() + 1);
                exits(1)
            })
        };
        assert!(!ask(&mut recheck, start));
        assert!(!settle(&mut recheck, start));
        assert!(!ask(&mut recheck, start + EVERY - Duration::from_millis(1)));
        assert_eq!(asked.get(), 1);
        assert!(!ask(&mut recheck, start + EVERY));
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn a_probe_that_cannot_start_is_not_a_grant() {
        let mut recheck = Recheck::default();
        assert!(!recheck.poll(Instant::now(), || Err(std::io::ErrorKind::NotFound.into())));
        assert!(recheck.child.is_none());
    }
}
