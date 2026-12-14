use super::*;
use desk_proto::v1::WindowsDesktop;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub number: u32,
    pub stamp: u64,
    pub transport: &'static str,
    pub locked: bool,
    /// Console without a user. Served only by the secure worker, never by a user worker.
    pub logon_screen: bool,
}

/// The physical console as the service sees it, see desk_capture::Console.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ConsoleTarget {
    pub number: u32,
    pub stamp: u64,
    pub logon_screen: bool,
}

/// Add the console logon screen to the signed-in desktops. `secure` is the local
/// administrator switch (design 4.2); without it the list is what older agents report.
pub(crate) fn with_logon_screen(
    mut live: Vec<Target>,
    console: Option<ConsoleTarget>,
    secure: bool,
) -> Vec<Target> {
    if let Some(c) = console.filter(|c| secure && c.logon_screen) {
        if live.iter().all(|t| t.number != c.number) {
            live.push(Target {
                number: c.number,
                stamp: c.stamp,
                transport: "console",
                locked: false,
                logon_screen: true,
            });
        }
    }
    live
}

#[derive(Default)]
pub(super) struct Directory {
    entries: Vec<(Target, String)>,
    selected: Option<String>,
}

impl Directory {
    pub(super) fn advertised(&self) -> Vec<WindowsDesktop> {
        self.entries
            .iter()
            .map(|(t, id)| WindowsDesktop {
                id: id.clone(),
                session_number: t.number,
                transport: t.transport.to_owned(),
                locked: t.locked,
                // The logon screen gets Ctrl+Alt+Delete with the secure worker (step 5).
                can_request_sas: !t.locked && !t.logon_screen && t.transport == "console",
                logon_screen: t.logon_screen,
            })
            .collect()
    }

    pub(super) fn current(&self) -> Option<Target> {
        self.entries
            .iter()
            .find(|(_, key)| Some(key) == self.selected.as_ref())
            .map(|(t, _)| *t)
    }
}

impl Worker {
    pub(super) fn allow_sas(&mut self, target: Target, epoch: u32) -> bool {
        if !self.control
            || !self.approved_frame
            || self.run.is_none()
            || self.epoch != Epoch::Active(epoch)
            || !self.status.desktop_available
            || target.transport != "console"
            || target.locked
            || target.logon_screen
            || target.stamp != self.desktop.session
            || self
                .last_sas
                .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
        {
            return false;
        }
        self.last_sas = Some(Instant::now());
        true
    }
}

impl Hub {
    pub(crate) fn refresh_targets(&self, mut live: Vec<Target>) {
        let mut s = self.0.lock().unwrap();
        if s.allowed.is_some() {
            return;
        }
        live.sort_by_key(|t| (t.transport != "console", t.number));
        live.truncate(64);
        let dir = &mut s.directory;
        dir.entries = live
            .into_iter()
            .map(|t| {
                let id = dir
                    .entries
                    .iter()
                    .find(|(old, _)| old.stamp == t.stamp)
                    .map(|(_, id)| id.clone())
                    .unwrap_or_else(|| hex::encode(rand::random::<[u8; 16]>()));
                (t, id)
            })
            .collect();
        if dir.current().is_none() {
            // A user worker can never serve the logon screen.
            dir.selected = dir
                .entries
                .iter()
                .find(|(t, _)| !t.logon_screen)
                .map(|(_, key)| key.clone());
            s.worker = None;
        }
    }

    pub(crate) fn target(&self) -> Option<Target> {
        self.0.lock().unwrap().directory.current()
    }

    // Selection is requested only after signature verification. Never substitute
    // another session while waiting for the selected user's worker to start.
    pub(super) async fn for_target(&self, id: &str) -> Result<Desktop, Reason> {
        let chosen = {
            let mut s = self.0.lock().unwrap();
            let entries = &s.directory.entries;
            let target = if id.is_empty() {
                match &entries[..] {
                    [] => None,
                    [only] => Some(only), // legacy control plane
                    _ => return Err(Reason::LocalSessionChanged),
                }
            } else {
                Some(
                    entries
                        .iter()
                        .find(|(_, key)| key == id)
                        .ok_or(Reason::LocalSessionChanged)?,
                )
            };
            if let Some((t, key)) = target {
                // No secure worker yet: never start a user worker for the logon screen.
                if t.locked || t.logon_screen {
                    return Err(Reason::DesktopUnavailable);
                }
                if s.worker.as_ref().is_some_and(|w| w.run.is_some()) {
                    return Err(Reason::DeviceBusy);
                }
                let key = key.clone();
                s.directory.selected = Some(key.clone());
                Some(key)
            } else {
                None
            }
        };
        let Some(chosen) = chosen else {
            return self.wait_for_probe().await;
        };
        let selected_session = || {
            let state = self.0.lock().unwrap();
            let dir = &state.directory;
            if dir.selected.as_ref() != Some(&chosen) {
                return Err(Reason::LocalSessionChanged);
            }
            let current = dir.current().ok_or(Reason::LocalSessionChanged)?;
            if current.locked {
                return Err(Reason::DesktopUnavailable);
            }
            Ok(current.stamp)
        };
        let result = timeout(Duration::from_secs(4), async {
            loop {
                let stamp = selected_session()?;
                if self.instance().is_some_and(|(session, _)| session == stamp) {
                    let d = self.wait_for_probe().await?;
                    if d.session != selected_session()? {
                        return Err(Reason::LocalSessionChanged);
                    }
                    return Ok(d);
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        result.unwrap_or(Err(Reason::DesktopUnavailable))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn login(number: u32, stamp: u64) -> Target {
        Target {
            number,
            stamp,
            transport: if number == 1 { "console" } else { "rdp" },
            locked: false,
            logon_screen: false,
        }
    }

    const LOGON: ConsoleTarget = ConsoleTarget {
        number: 1,
        stamp: 90,
        logon_screen: true,
    };

    #[test]
    fn logon_screen_is_listed_only_with_the_local_switch() {
        let users = vec![login(2, 22)];
        // Old behaviour until the local administrator switch exists (step 3).
        assert_eq!(with_logon_screen(users.clone(), Some(LOGON), false), users);
        let signed_in = ConsoleTarget {
            logon_screen: false,
            ..LOGON
        };
        assert_eq!(
            with_logon_screen(users.clone(), Some(signed_in), true),
            users
        );
        assert_eq!(with_logon_screen(users.clone(), None, true), users);
        let listed = with_logon_screen(users, Some(LOGON), true);
        assert_eq!(
            listed[1],
            Target {
                number: 1,
                stamp: 90,
                transport: "console",
                locked: false,
                logon_screen: true,
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn logon_screen_is_advertised_but_never_served_by_a_user_worker() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(with_logon_screen(vec![], Some(LOGON), true));
        let status = hub.status();
        let advertised = &status.windows_desktops[0];
        assert!(advertised.logon_screen && !advertised.can_request_sas && !advertised.locked);
        // Only the secure worker (step 4) may serve it, and only step 3 may report support.
        assert!(!status.supports_secure_desktop);
        assert_eq!(
            hub.for_target(&advertised.id).await.unwrap_err(),
            Reason::DesktopUnavailable
        );
        assert!(hub.instance().is_none());
    }

    #[test]
    fn default_selection_skips_the_logon_screen() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(with_logon_screen(vec![login(6, 66)], Some(LOGON), true));
        assert_eq!(hub.target(), Some(login(6, 66)));
        hub.refresh_targets(with_logon_screen(vec![], Some(LOGON), true));
        assert_eq!(hub.target(), None);
    }

    #[test]
    fn console_changes_drop_the_old_worker_and_its_desktop_id() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let user = login(1, 11);
        hub.refresh_targets(vec![user]);
        let old_id = hub.status().windows_desktops[0].id.clone();
        let _rx = hub.attach(user.stamp).unwrap();
        hub.receive(ready_packet()).unwrap();
        assert!(hub.instance().is_some());
        // Logout or RDP taking the console: the console returns to the logon screen.
        hub.refresh_targets(with_logon_screen(vec![], Some(LOGON), true));
        assert!(
            hub.instance().is_none(),
            "old frames and input must go with the worker"
        );
        let logon_id = hub.status().windows_desktops[0].id.clone();
        assert_ne!(logon_id, old_id);
        // A new logon in the same session is a new user target with a new id.
        hub.refresh_targets(vec![login(1, 12)]);
        let ids: Vec<_> = hub
            .status()
            .windows_desktops
            .into_iter()
            .map(|d| d.id)
            .collect();
        assert!(!ids.contains(&old_id) && !ids.contains(&logon_id));
    }

    #[test]
    fn security_request_is_limited_to_approved_live_console() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let target = login(1, 11);
        hub.refresh_targets(vec![target]);
        let _rx = hub.attach(11).unwrap();
        hub.receive(ready_packet()).unwrap();
        let mut state = hub.0.lock().unwrap();
        let w = state.worker.as_mut().unwrap();
        w.run = Some(2);
        w.epoch = Epoch::Active(3);
        assert!(!w.allow_sas(target, 3));
        w.control = true;
        assert!(!w.allow_sas(target, 3));
        w.approved_frame = true;
        assert!(!w.allow_sas(login(2, 11), 3));
        assert!(!w.allow_sas(login(1, 12), 3));
        assert!(!w.allow_sas(
            Target {
                locked: true,
                ..target
            },
            3
        ));
        assert!(!w.allow_sas(target, 2));
        assert!(w.allow_sas(target, 3));
        assert!(!w.allow_sas(target, 3));
    }

    #[tokio::test(start_paused = true)]
    async fn selection_is_bound_to_the_worker_and_cannot_survive_session_reuse() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let a = login(1, 11);
        let b = login(2, 22);
        hub.refresh_targets(vec![a, b]);
        let id = hub.status().windows_desktops[1].id.clone();
        assert_eq!(
            hub.for_target("").await.unwrap_err(),
            Reason::LocalSessionChanged
        );
        let _old = hub.attach(a.stamp).unwrap();
        hub.receive(ready_packet()).unwrap();
        let change_worker = async {
            assert_eq!(hub.target().unwrap(), b);
            hub.detach();
            let _rx = hub.attach(b.stamp).unwrap();
            hub.receive(ready_packet()).unwrap();
        };
        let (result, _) = tokio::join!(biased; hub.for_target(&id), change_worker);
        assert_eq!(result.unwrap().session, 22);
        hub.refresh_targets(vec![a, Target { locked: true, ..b }]);
        assert_eq!(
            hub.for_target(&id).await.unwrap_err(),
            Reason::DesktopUnavailable
        );
        hub.refresh_targets(vec![a, login(2, 23)]);
        assert_eq!(
            hub.for_target(&id).await.unwrap_err(),
            Reason::LocalSessionChanged
        );
        assert_ne!(hub.status().windows_desktops[1].id, id);
        assert!(hub.instance().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn disappearing_target_invalidates_pending_selection_even_on_same_stamp() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let b = login(2, 22);
        hub.refresh_targets(vec![b]);
        let id = hub.status().windows_desktops[0].id.clone();
        let (result, _) = tokio::join!(biased; hub.for_target(&id), async {
            hub.refresh_targets(vec![]);
            hub.refresh_targets(vec![b]);
            let _rx=hub.attach(b.stamp).unwrap();
            hub.receive(ready_packet()).unwrap();
        });
        assert_eq!(result.unwrap_err(), Reason::LocalSessionChanged);
    }

    fn ready_packet() -> Packet {
        Packet {
            width: 640,
            height: 480,
            status: Some(AgentStatus {
                desktop_available: true,
                ..Default::default()
            }),
            ..Packet::new(Kind::Ready)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn companion_cannot_select_another_login_or_inherit_a_service_target() {
        let hub = Hub::companion();
        hub.signal(Some(DeviceState::Active));
        hub.configure(true, true, Some(5));
        hub.refresh_targets(vec![login(1, 11), login(2, 22)]);
        assert!(hub.status().windows_desktops.is_empty());
        assert_eq!(
            hub.for_target(&"a".repeat(32)).await.unwrap_err(),
            Reason::LocalSessionChanged
        );
    }
}
