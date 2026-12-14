//! Local process supervision shared by the user worker and the secure worker: pipe peer
//! identity, pipe ACLs, retiring a child and the local switch.

use anyhow::{Result, ensure};
use tokio::time::{Duration, Instant, sleep};

/// Whether the secure worker (design step 4) exists. Until it does, the local switch is
/// stored and audited but never lists the logon screen or reports support.
pub const SECURE_WORKER_READY: bool = true;

pub fn effective(switch: crate::storage::Switch, worker_ready: bool) -> bool {
    switch.enabled() && worker_ready
}

/// Who is on the other end of a local pipe, as Windows reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Peer {
    pub pid: u32,
    pub session: u32,
    pub system: bool,
}

pub fn accept(expected: Peer, actual: Peer) -> Result<()> {
    ensure!(
        actual.pid == expected.pid,
        "pipe client is not the launched worker"
    );
    ensure!(
        actual.session == expected.session,
        "pipe client is in another session"
    );
    ensure!(
        actual.system == expected.system,
        "pipe client has the wrong identity"
    );
    Ok(())
}

/// User worker pipe: SYSTEM full access, the interactive user read and write.
pub const USER_PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)";
/// Secure worker pipe: SYSTEM only. The service creates it for the secure worker.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub const SECURE_PIPE_SDDL: &str = "D:P(A;;GA;;;SY)";

/// Parse a protected DACL made only of plain allow entries, as (rights, trustee).
pub fn trustees(sddl: &str) -> Option<Vec<(&str, &str)>> {
    let mut rest = sddl.strip_prefix("D:P")?;
    let mut out = Vec::new();
    while !rest.is_empty() {
        let end = rest.find(')')?;
        let ace = rest.strip_prefix('(')?.get(..end - 1)?;
        match ace.split(';').collect::<Vec<_>>()[..] {
            ["A", "", rights, "", "", sid] if !rights.is_empty() && !sid.is_empty() => {
                out.push((rights, sid))
            }
            _ => return None,
        }
        rest = &rest[end + 1..];
    }
    (!out.is_empty()).then_some(out)
}

pub trait Child {
    fn running(&self) -> bool;
    fn kill(&self);
}

/// Called after the pipe is closed. A worker that exits by itself runs its own
/// cleanup, such as locking the workstation; one that lingers is terminated.
/// Returns whether it exited cleanly.
pub async fn retire(child: &impl Child, grace: Duration) -> bool {
    let start = Instant::now();
    while child.running() {
        if start.elapsed() >= grace {
            child.kill();
            return false;
        }
        sleep(Duration::from_millis(100)).await;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tokio::time::Duration;

    const USER: Peer = Peer {
        pid: 40,
        session: 3,
        system: false,
    };

    #[test]
    fn only_the_launched_process_in_its_session_with_its_identity_is_accepted() {
        assert!(accept(USER, USER).is_ok());
        assert!(accept(USER, Peer { pid: 41, ..USER }).is_err());
        assert!(accept(USER, Peer { session: 4, ..USER }).is_err());
        // A user worker must never be a SYSTEM process, and the reverse.
        assert!(
            accept(
                USER,
                Peer {
                    system: true,
                    ..USER
                }
            )
            .is_err()
        );
        let secure = Peer {
            system: true,
            ..USER
        };
        assert!(accept(secure, USER).is_err());
        assert!(accept(secure, secure).is_ok());
    }

    #[test]
    fn pipe_acls_are_protected_and_grant_only_the_expected_principals() {
        assert_eq!(trustees(SECURE_PIPE_SDDL), Some(vec![("GA", "SY")]));
        assert_eq!(
            trustees(USER_PIPE_SDDL),
            Some(vec![("GA", "SY"), ("GRGW", "IU")])
        );
        // Unprotected or inherited ACLs are rejected by the parser itself.
        assert_eq!(trustees("D:(A;;GA;;;SY)"), None);
    }

    struct Fake {
        exits_after: Option<u32>,
        polls: Cell<u32>,
        killed: Cell<bool>,
    }
    impl Child for Fake {
        fn running(&self) -> bool {
            self.polls.set(self.polls.get() + 1);
            !self.killed.get() && self.exits_after.is_none_or(|n| self.polls.get() <= n)
        }
        fn kill(&self) {
            self.killed.set(true);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retiring_waits_for_a_clean_exit_before_killing() {
        // Exiting by itself lets the worker lock the workstation on its way out.
        let clean = Fake {
            exits_after: Some(3),
            polls: Cell::new(0),
            killed: Cell::new(false),
        };
        assert!(retire(&clean, Duration::from_secs(3)).await);
        assert!(!clean.killed.get());
        let stuck = Fake {
            exits_after: None,
            polls: Cell::new(0),
            killed: Cell::new(false),
        };
        let start = tokio::time::Instant::now();
        assert!(!retire(&stuck, Duration::from_secs(3)).await);
        assert!(stuck.killed.get());
        assert!(start.elapsed() >= Duration::from_secs(3));
    }

    #[test]
    fn the_local_switch_only_counts_with_the_secure_worker_in_place() {
        use crate::storage::Switch;
        assert!(!effective(Switch::On, false));
        assert!(!effective(Switch::Off, true));
        assert!(!effective(Switch::Invalid("malformed"), true));
        assert!(effective(Switch::On, true));
        // With the secure worker in place the local switch is the device's half of the key.
        assert!(effective(Switch::On, SECURE_WORKER_READY));
        assert!(!effective(
            Switch::Invalid("malformed"),
            SECURE_WORKER_READY
        ));
        assert!(!effective(Switch::Off, SECURE_WORKER_READY));
    }
}
