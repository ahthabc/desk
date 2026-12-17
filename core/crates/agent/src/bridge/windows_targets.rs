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
    /// WTS logon time of the user, a FILETIME. Zero on the logon screen.
    pub logon: i64,
}

impl Target {
    /// How the service's notes name it.
    pub(super) fn named(&self) -> String {
        let what = match (self.logon_screen, self.locked) {
            (true, _) => "the logon screen",
            (false, true) => "the locked desktop",
            (false, false) => "the desktop",
        };
        format!("{what} of session {}", self.number)
    }
}

/// The physical console as the service sees it, see desk_capture::Console.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ConsoleTarget {
    pub number: u32,
    pub stamp: u64,
    pub logon_screen: bool,
}

/// Add the console logon screen to the signed-in desktops. The service always lists it;
/// the server keeps it from accounts without the permission (design 4.2, revised
/// 2026-12-15).
pub(crate) fn with_logon_screen(
    mut live: Vec<Target>,
    console: Option<ConsoleTarget>,
) -> Vec<Target> {
    if let Some(c) = console.filter(|c| c.logon_screen) {
        if live.iter().all(|t| t.number != c.number) {
            live.push(Target {
                number: c.number,
                stamp: c.stamp,
                transport: "console",
                locked: false,
                logon_screen: true,
                logon: 0,
            });
        }
    }
    live
}

#[derive(Default)]
pub(super) struct Directory {
    pub(super) entries: Vec<(Target, String)>,
    pub(super) selected: Option<String>,
    /// The account name of each listed login, by the stamp of its session. It leaves the
    /// service only in the audit of a logon during a session (design 7).
    pub(super) users: HashMap<u64, String>,
}

impl Directory {
    /// Every console desktop may ask for Ctrl+Alt+Delete: the server opens that per
    /// ticket and the Hub checks the ticket again on each request.
    pub(super) fn advertised(&self) -> Vec<WindowsDesktop> {
        self.entries
            .iter()
            .map(|(t, id)| WindowsDesktop {
                id: id.clone(),
                session_number: t.number,
                transport: t.transport.to_owned(),
                locked: t.locked,
                can_request_sas: t.transport == "console",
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
    /// This worker may send Ctrl+Alt+Delete now: a control session, a frame the loop
    /// approved, the live epoch on an available desktop, and at most once in five seconds.
    /// Which desktop may ask at all is the session's decision, see `State::sas`.
    pub(super) fn allow_sas(&mut self, epoch: u32) -> bool {
        if !self.control
            || !self.approved_frame
            || self.run.is_none()
            || self.epoch != Epoch::Active(epoch)
            || !self.status.desktop_available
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
    /// `console` is the attachment the service sees right now, reread every tick. Only
    /// the system service calls this; the desktop client has no console to follow.
    pub(crate) fn refresh_targets(&self, live: Vec<Target>, console: Option<ConsoleTarget>) {
        let mut s = self.0.lock().unwrap();
        if s.allowed.is_some() {
            return;
        }
        let mut live = with_logon_screen(live, console);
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
        let lost = dir.current().is_none();
        s.holds(console);
        // Before anything below may end the session: a logon is audited even then.
        s.logon_audit();
        // A session that holds the console follows it to its next desktop. Anything else
        // loses the selection, and with it every worker and the session.
        if !s.keep_selection(lost) {
            // A user worker can never serve the logon screen.
            let selected = s
                .directory
                .entries
                .iter()
                .find(|(t, _)| !t.logon_screen)
                .map(|(_, key)| key.clone());
            s.directory.selected = selected;
            s.abandon();
        }
        s.pause_wait();
        s.expires();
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
            let chosen = target.map(|(t, key)| (*t, key.clone()));
            if let Some((t, key)) = chosen {
                let granted = s.granted();
                // Without the secure desktop permission nothing changes: never a user
                // worker for the logon screen or for a locked console.
                if (t.locked || t.logon_screen) && !granted {
                    let why = if s.secure_support {
                        "the ticket carries no secure desktop permission"
                    } else {
                        "this agent has no secure desktop to serve"
                    };
                    s.notes
                        .push_back(format!("reservation for {} refused: {why}", t.named()));
                    return Err(Reason::DesktopUnavailable);
                }
                if s.worker
                    .iter()
                    .chain(s.secure.iter())
                    .any(|w| w.run.is_some())
                {
                    let note = format!(
                        "reservation for {} refused: a worker of the session before still runs",
                        t.named()
                    );
                    s.notes.push_back(note);
                    return Err(Reason::DeviceBusy);
                }
                let key = key.clone();
                s.directory.selected = Some(key.clone());
                Some((key, t, granted))
            } else {
                None
            }
        };
        let Some((chosen, target, granted)) = chosen else {
            return self.probe(Side::Login).await;
        };
        let selected = || {
            let state = self.0.lock().unwrap();
            if state.directory.selected.as_ref() != Some(&chosen) {
                return Err(Reason::LocalSessionChanged);
            }
            let current = state
                .directory
                .current()
                .ok_or(Reason::LocalSessionChanged)?;
            if (current.locked || current.logon_screen) && !granted {
                return Err(Reason::DesktopUnavailable);
            }
            Ok(current.stamp)
        };
        let result = timeout(Duration::from_secs(4), async {
            loop {
                let stamp = selected()?;
                // With the permission the secure worker serves the console's logon,
                // lock and UAC desktops, whatever the login worker reports.
                let served = if granted {
                    self.secure_desktop(target)
                } else {
                    None
                };
                if let Some(d) = served {
                    return Ok(d);
                }
                if target.logon_screen || target.locked {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    continue;
                }
                if self
                    .instance_of(Side::Login)
                    .is_some_and(|(session, _)| session == stamp)
                {
                    match self.probe(Side::Login).await {
                        Ok(d) => {
                            if selected()? != d.session {
                                return Err(Reason::LocalSessionChanged);
                            }
                            return Ok(d);
                        }
                        // A lock or a UAC prompt: the secure worker takes it from here.
                        Err(Reason::DesktopUnavailable) if granted => {}
                        Err(reason) => return Err(reason),
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        // The reservation tells the service which workers to run. One that failed must
        // not keep a secure worker alive.
        let mut s = self.0.lock().unwrap();
        match result {
            Ok(Ok(d)) => s.reserved(d),
            Ok(Err(reason)) => {
                // A worker that is up, but offers no desktop. An administrator learns what
                // it last said; the remote learns the reason only.
                if reason == Reason::DesktopUnavailable {
                    let waited = s.waiting();
                    let note = format!(
                        "reservation for {}: the workers offer no desktop; {waited}",
                        target.named()
                    );
                    s.notes.push_back(note);
                }
                s.forget();
                Err(reason)
            }
            Err(_) => {
                // The remote learns one reason. An administrator learns what it waited for.
                let waited = s.waiting();
                let note = format!(
                    "reservation for {}: no desktop within 4 s; {waited}",
                    target.named()
                );
                s.notes.push_back(note);
                s.forget();
                Err(Reason::DesktopUnavailable)
            }
        }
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
            logon: 0,
        }
    }

    const LOGON: ConsoleTarget = ConsoleTarget {
        number: 1,
        stamp: 90,
        logon_screen: true,
    };

    #[test]
    fn the_service_adds_the_console_logon_screen_and_nothing_else() {
        let users = vec![login(2, 22)];
        // A signed-in console, or no console attachment at all, adds nothing.
        let signed_in = ConsoleTarget {
            logon_screen: false,
            ..LOGON
        };
        assert_eq!(with_logon_screen(users.clone(), Some(signed_in)), users);
        assert_eq!(with_logon_screen(users.clone(), None), users);
        let listed = with_logon_screen(users, Some(LOGON));
        assert_eq!(
            listed[1],
            Target {
                number: 1,
                stamp: 90,
                transport: "console",
                locked: false,
                logon_screen: true,
                logon: 0,
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn logon_screen_needs_the_permission_and_only_the_secure_worker_serves_it() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        // The service lists the logon screen and offers Ctrl+Alt+Delete on it. The
        // server opens both per ticket, and the Hub checks the ticket again.
        hub.refresh_targets(vec![], Some(LOGON));
        let status = hub.status();
        let advertised = &status.windows_desktops[0];
        assert!(advertised.logon_screen && advertised.can_request_sas && !advertised.locked);
        assert!(status.supports_secure_desktop);
        // A ticket without the permission, or no reservation at all: never a login worker.
        assert_eq!(
            hub.for_target(&advertised.id).await.unwrap_err(),
            Reason::DesktopUnavailable
        );
        assert!(hub.instance().is_none() && hub.secure_launch().is_none());
        // Refused before any wait. The remote learns the reason; an administrator learns
        // which, once.
        assert_eq!(
            hub.take_notes(),
            [
                "reservation for the logon screen of session 1 refused: the ticket carries no secure desktop permission"
            ]
        );
        assert!(hub.take_notes().is_empty());
        // Without a console attachment there is nothing to list. The service keeps its
        // support: the server's policy, not a local switch, is what withholds it.
        hub.refresh_targets(vec![], None);
        let status = hub.status();
        assert!(status.windows_desktops.is_empty() && status.supports_secure_desktop);
    }

    fn unavailable() -> Packet {
        Packet {
            status: Some(AgentStatus {
                desktop_available: false,
                unavailable_reason: Reason::DesktopUnavailable as _,
                ..Default::default()
            }),
            ..Packet::new(Kind::Ready)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_reservation_that_waited_in_vain_says_for_what() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![], Some(LOGON));
        let id = hub.status().windows_desktops[0].id.clone();
        // The permission is in the ticket; no secure worker ever reaches the Hub.
        hub.secure_grant(true);
        assert_eq!(
            hub.secure_launch(),
            Some(SecureTarget {
                number: 1,
                stamp: 90,
            })
        );
        assert_eq!(
            hub.for_target(&id).await.unwrap_err(),
            Reason::DesktopUnavailable
        );
        assert_eq!(
            hub.take_notes(),
            [
                "reservation for the logon screen of session 1: no desktop within 4 s; permission=true console attachment=kept; secure worker wanted=true; login worker none started; secure worker none started"
            ]
        );
        assert!(hub.take_notes().is_empty());
        assert!(hub.secure_launch().is_none(), "the reservation is over");
    }

    #[test]
    fn what_a_session_went_through_is_noted_next_to_its_reservations() {
        let hub = Hub::default();
        hub.noted("session 1a2b3c4d: ended after 20 ms: Bye".to_owned());
        assert_eq!(
            hub.take_notes(),
            ["session 1a2b3c4d: ended after 20 ms: Bye"]
        );
        assert!(hub.take_notes().is_empty(), "taken once");
    }

    #[tokio::test(start_paused = true)]
    async fn the_note_quotes_the_secure_worker_that_offered_nothing() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![], Some(LOGON));
        let id = hub.status().windows_desktops[0].id.clone();
        hub.secure_grant(true);
        // Up on the console attachment, but not on a desktop it can show.
        let _secure = hub.attach_side(Side::Secure, 90).unwrap();
        hub.receive_side(Side::Secure, unavailable()).unwrap();
        assert_eq!(
            hub.for_target(&id).await.unwrap_err(),
            Reason::DesktopUnavailable
        );
        let notes = hub.take_notes();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with(
            "reservation for the logon screen of session 1: no desktop within 4 s; permission=true console attachment=kept; secure worker wanted=true; login worker none started; secure worker available=false reason=DesktopUnavailable"
        ), "{}", notes[0]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_login_worker_that_offers_nothing_is_noted_without_a_wait() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![login(2, 22)], None);
        let id = hub.status().windows_desktops[0].id.clone();
        let _user = hub.attach(22).unwrap();
        hub.receive(unavailable()).unwrap();
        assert_eq!(
            hub.for_target(&id).await.unwrap_err(),
            Reason::DesktopUnavailable
        );
        let notes = hub.take_notes();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with(
            "reservation for the desktop of session 2: the workers offer no desktop; permission=false console attachment=none; secure worker wanted=false; login worker available=false reason=DesktopUnavailable"
        ), "{}", notes[0]);
        // A reservation that gets its desktop leaves nothing to explain.
        hub.receive(ready_packet()).unwrap();
        hub.for_target(&id).await.unwrap();
        assert!(hub.take_notes().is_empty());
    }

    #[test]
    fn default_selection_skips_the_logon_screen() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![login(6, 66)], Some(LOGON));
        assert_eq!(hub.target(), Some(login(6, 66)));
        hub.refresh_targets(vec![], Some(LOGON));
        assert_eq!(hub.target(), None);
    }

    #[test]
    fn console_changes_drop_the_old_worker_and_its_desktop_id() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let user = login(1, 11);
        hub.refresh_targets(vec![user], None);
        let old_id = hub.status().windows_desktops[0].id.clone();
        let _rx = hub.attach(user.stamp).unwrap();
        hub.receive(ready_packet()).unwrap();
        assert!(hub.instance().is_some());
        // Logout or RDP taking the console: the console returns to the logon screen.
        hub.refresh_targets(vec![], Some(LOGON));
        assert!(
            hub.instance().is_none(),
            "old frames and input must go with the worker"
        );
        let logon_id = hub.status().windows_desktops[0].id.clone();
        assert_ne!(logon_id, old_id);
        // A new logon in the same session is a new user target with a new id.
        hub.refresh_targets(vec![login(1, 12)], None);
        let ids: Vec<_> = hub
            .status()
            .windows_desktops
            .into_iter()
            .map(|d| d.id)
            .collect();
        assert!(!ids.contains(&old_id) && !ids.contains(&logon_id));
    }

    #[test]
    fn security_request_needs_control_an_approved_frame_and_the_live_epoch() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![login(1, 11)], None);
        let _rx = hub.attach(11).unwrap();
        hub.receive(ready_packet()).unwrap();
        let mut state = hub.0.lock().unwrap();
        let w = state.worker.as_mut().unwrap();
        w.run = Some(2);
        w.epoch = Epoch::Active(3);
        assert!(!w.allow_sas(3));
        w.control = true;
        assert!(!w.allow_sas(3));
        w.approved_frame = true;
        assert!(!w.allow_sas(2), "a paused epoch cannot ask");
        assert!(!w.allow_sas(4));
        assert!(w.allow_sas(3));
        assert!(!w.allow_sas(3), "at most one request in five seconds");
        w.last_sas = None;
        w.status.desktop_available = false;
        assert!(!w.allow_sas(3));
    }

    #[tokio::test(start_paused = true)]
    async fn selection_is_bound_to_the_worker_and_cannot_survive_session_reuse() {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let a = login(1, 11);
        let b = login(2, 22);
        hub.refresh_targets(vec![a, b], None);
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
        hub.refresh_targets(vec![a, Target { locked: true, ..b }], None);
        assert_eq!(
            hub.for_target(&id).await.unwrap_err(),
            Reason::DesktopUnavailable
        );
        hub.refresh_targets(vec![a, login(2, 23)], None);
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
        hub.refresh_targets(vec![b], None);
        let id = hub.status().windows_desktops[0].id.clone();
        let (result, _) = tokio::join!(biased; hub.for_target(&id), async {
            hub.refresh_targets(vec![], None);
            hub.refresh_targets(vec![b], None);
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
        hub.refresh_targets(vec![login(1, 11), login(2, 22)], None);
        assert!(hub.status().windows_desktops.is_empty());
        assert_eq!(
            hub.for_target(&"a".repeat(32)).await.unwrap_err(),
            Reason::LocalSessionChanged
        );
    }
}
