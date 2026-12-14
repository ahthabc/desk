//! Two workers may share one remote session on the console: the login worker on
//! `Default` and the secure worker on every other input desktop. Each move pauses the
//! session and starts the next desktop epoch on the other worker. Secure desktop design
//! 3.1, 4.4 and 6.1. Only the service keeps a session; the desktop client runs one
//! worker in process and never moves.

use super::*;
use crate::bridge::windows_targets::{ConsoleTarget, Target};
use anyhow::Result;
use desk_proto::v1::Reason;

/// A reservation that never starts releases the console once the handshake deadline
/// (30 s) has passed. A running session ends by Stop, a reconnect reserves again.
const UNSTARTED: Duration = Duration::from_secs(45);

/// The remote session as the service binds it.
pub(crate) struct Session {
    /// The ticket carries the secure desktop permission (design 4.3) and the local switch is on.
    granted: bool,
    /// WTS clock when the console was reserved. A user that signed in later joined mid-session.
    since: i64,
    /// Session number and identity stamp of the console attachment.
    console: Option<(u32, u64)>,
    /// User sessions this session already ran on, or that were signed in when it was reserved.
    logins: Vec<u64>,
    /// The remote sent input on the secure desktop during its current visit.
    typed: bool,
    /// The worker the session loop is bound to, and the desktop it reserved or started.
    bound: Option<(Side, Desktop)>,
    /// The last started desktop epoch. Zero until the session starts.
    epoch: u32,
    /// The bound worker reported its desktop gone. Stay unavailable until the loop paused.
    moving: bool,
    reserved: Instant,
}

/// What the service starts the secure worker for. Design 3.2: no session that holds the
/// permission, no LocalSystem process on the console.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SecureTarget {
    pub number: u32,
    pub stamp: u64,
}

/// WTS logon times are FILETIMEs. Elsewhere there is no console and tests compare with zero.
#[cfg(windows)]
fn filetime() -> i64 {
    desk_capture::filetime()
}
#[cfg(not(windows))]
fn filetime() -> i64 {
    0
}

impl State {
    pub(super) fn bound(&self) -> Option<Side> {
        self.session.as_ref()?.bound.map(|(side, _)| side)
    }

    /// The ticket's permission and the local administrator's switch together open the
    /// secure desktops. Either one alone leaves the session where older agents leave it.
    pub(super) fn granted(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.granted) && self.secure_support
    }

    /// The worker the device offers right now: the bound one while its desktop is
    /// available, otherwise the one about to take the session over.
    pub(super) fn offered(&self) -> Option<Side> {
        let bound = self.bound()?;
        [bound, bound.other()]
            .into_iter()
            .find(|side| self.side(*side).is_some_and(|w| w.status.desktop_available))
            .or(Some(bound))
            .filter(|side| self.side(*side).is_some())
    }

    /// What the session loop sees of the local desktop (design 3.1 and 6.1).
    pub(super) fn current(&self) -> Result<Desktop, Reason> {
        let Some(session) = &self.session else {
            return self
                .worker
                .as_ref()
                .ok_or(Reason::NoActiveSession)?
                .available();
        };
        let bound = session.bound.map(|(side, _)| side);
        let own = bound.and_then(|side| self.side(side));
        let other = bound.map(Side::other).and_then(|side| self.side(side));
        if session.moving {
            return Err(Reason::DesktopUnavailable);
        }
        // The bound desktop comes first: a quick lock and unlock resumes without a move.
        if let Some(w) = own.filter(|w| w.status.desktop_available) {
            return Ok(w.desktop);
        }
        // The other worker only when the loop can take it. A login desktop is offered and
        // the loop then accepts the move or ends the session. A secure desktop is offered
        // under the permission alone, so that a lock without it still only pauses.
        let accepted = other.is_some_and(|w| {
            w.status.desktop_available
                && (bound == Some(Side::Secure)
                    || session
                        .bound
                        .is_some_and(|(_, desktop)| self.handover(&desktop, &w.desktop)))
        });
        if let Some(w) = other.filter(|_| accepted) {
            return Ok(w.desktop);
        }
        match own.or(other) {
            Some(_) => Err(Reason::DesktopUnavailable),
            None => Err(Reason::NoActiveSession),
        }
    }

    /// The worker a command is for. `Start` names its desktop, the rest follows the session.
    pub(super) fn route(&self, cmd: &Command) -> Option<Side> {
        match cmd {
            Command::Start { desktop, .. } => self.owner(desktop),
            _ => Some(self.bound().unwrap_or(Side::Login)),
        }
    }

    fn owner(&self, desktop: &Desktop) -> Option<Side> {
        [Side::Login, Side::Secure].into_iter().find(|side| {
            self.side(*side).is_some_and(|w| {
                w.desktop.session == desktop.session && w.desktop.worker == desktop.worker
            })
        })
    }

    /// Let `side` start `epoch`. A worker that has not seen this session yet continues
    /// where the other one paused (design 6.1). Returns whether the service vouches for
    /// this start, so that a login worker must not ask for consent (design 4.4).
    pub(super) fn takeover(&mut self, side: Side, desktop: &Desktop, epoch: u32) -> Result<bool> {
        let Some(session) = &self.session else {
            return Ok(false);
        };
        let Some(worker) = self.side(side) else {
            return Ok(false);
        };
        let from = session.bound.map(|(side, _)| side);
        // Only a login worker that has not run yet would ask. One that already did keeps
        // its own approval for the whole run.
        let vouched = from == Some(Side::Secure) && worker.run.is_none();
        if worker.epoch.active().is_some() || worker.epoch.next_start() == Some(epoch) {
            // Already in step with the session. The caller validates this start as usual.
            return Ok(vouched && side == Side::Login);
        }
        anyhow::ensure!(
            from != Some(side) && session.epoch.checked_add(1) == Some(epoch),
            "invalid desktop epoch"
        );
        anyhow::ensure!(
            worker.desktop.session == desktop.session && worker.desktop.worker == desktop.worker,
            "desktop changed"
        );
        self.side_mut(side).unwrap().epoch = Epoch::Paused(session.epoch);
        Ok(vouched)
    }

    /// A start reached its worker. The session is bound to it from now on.
    pub(super) fn arrived(&mut self, side: Side, desktop: Desktop, epoch: u32) {
        let Some(session) = &mut self.session else {
            return;
        };
        let previous = session.bound.map(|(side, _)| side);
        session.bound = Some((side, desktop));
        session.epoch = epoch;
        session.moving = false;
        if side == Side::Login && !session.logins.contains(&desktop.session) {
            session.logins.push(desktop.session);
        }
        if previous == Some(side) {
            return;
        }
        // The video subscription follows the session to the other worker.
        let frames = previous
            .and_then(|side| self.side_mut(side))
            .and_then(|w| w.frames.take());
        if let (Some(frames), Some(worker)) = (frames, self.side_mut(side)) {
            worker.frames = Some(frames);
        }
    }

    /// The session loop paused on the bound worker. The session may now move.
    pub(super) fn paused(&mut self) {
        if let Some(session) = &mut self.session {
            session.moving = false;
        }
    }

    /// Input reached the secure worker. Only such a logon is the remote's own.
    pub(super) fn typed(&mut self, side: Side) {
        if side == Side::Secure {
            if let Some(session) = &mut self.session {
                session.typed = true;
            }
        }
    }

    /// A worker announced its desktop. Only the bound worker moves the session.
    pub(super) fn reported(&mut self, side: Side, status: &AgentStatus) {
        if self.session.is_none() {
            return;
        }
        let running = self.side(side).is_some_and(|w| w.epoch.active().is_some());
        let was = self.side(side).is_some_and(|w| w.status.desktop_available);
        let bound = self.bound();
        let Some(session) = &mut self.session else {
            return;
        };
        if side == Side::Secure && status.desktop_available && !was {
            // A new secure desktop. Only input from now on can be the remote's logon.
            session.typed = false;
        }
        session.moving |= bound == Some(side) && running && !status.desktop_available;
    }

    /// The service reread the console attachment and the local switch.
    pub(super) fn holds(&mut self, console: Option<ConsoleTarget>, secure: bool) {
        self.console = console.map(|c| (c.number, c.stamp));
        self.secure_support = secure;
        // The local administrator turned the key. The permission is gone at once.
        if let Some(session) = &mut self.session {
            session.granted &= secure;
        }
    }

    /// The selected desktop left the list. A session that holds the console may follow it
    /// to its next desktop (design 6.2): the secure worker to the user's desktop or back to
    /// its logon screen, the login worker only to that logon screen. Another attachment,
    /// another user or a missing permission ends the session.
    pub(super) fn follows_console(&mut self) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let Some((number, stamp)) = session.console else {
            return false;
        };
        if self.console != Some((number, stamp)) {
            return false;
        }
        let entries = &self.directory.entries;
        let find = |pick: fn(&Target) -> bool| {
            entries
                .iter()
                .find(|(t, _)| t.transport == "console" && t.number == number && pick(t))
                .map(|(_, key)| key.clone())
        };
        let next = match session.bound.map(|(side, _)| side) {
            Some(Side::Login) if session.granted => find(|t| t.logon_screen),
            Some(Side::Secure) => find(|t| !t.logon_screen).or_else(|| find(|t| t.logon_screen)),
            _ => None,
        };
        match next {
            Some(key) => {
                self.directory.selected = Some(key);
                true
            }
            None => false,
        }
    }

    /// A reservation that never started releases the console.
    pub(super) fn expires(&mut self) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.epoch == 0 && s.reserved.elapsed() >= UNSTARTED)
        {
            self.forget();
        }
    }

    /// Nothing is reserved or running.
    pub(super) fn forget(&mut self) {
        self.session = None;
    }

    /// The selected desktop is gone and the session cannot follow the console.
    pub(super) fn abandon(&mut self) {
        self.session = None;
        self.worker = None;
        self.secure = None;
    }

    /// Whether the session loop, paused on `previous`, may resume on `next` (design 6.1).
    /// The previous worker may be gone already; the next one must be there and available.
    pub(super) fn handover(&self, previous: &Desktop, next: &Desktop) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let Some((from, bound)) = session.bound else {
            return false;
        };
        let Some(to) = self.owner(next) else {
            return false;
        };
        if session.moving
            || (bound.session, bound.worker) != (previous.session, previous.worker)
            || !self.side(to).is_some_and(|w| w.status.desktop_available)
        {
            return false;
        }
        let console = session.console;
        match (from, to) {
            // The console locked, showed a UAC prompt or returned to its logon screen.
            (Side::Login, Side::Secure) => {
                self.granted() && console.is_some_and(|(_, stamp)| next.session == stamp)
            }
            (Side::Secure, Side::Login) => {
                let on_console = console.is_some_and(|c| self.console == Some(c));
                let login = self
                    .directory
                    .entries
                    .iter()
                    .find(|(t, _)| t.transport == "console" && t.stamp == next.session)
                    .map(|(t, _)| *t);
                // Design 4.4. The session may always return to a login it ran on before,
                // or that was signed in when it was reserved. A login that appeared since
                // is the remote's own only if the remote typed on the secure desktop:
                // someone at the keyboard who signs in does not hand over the desktop.
                let signed_in = session.granted
                    && session.typed
                    && login.is_some_and(|t| t.logon >= session.since);
                let same =
                    console.is_some_and(|(number, _)| login.is_some_and(|t| t.number == number));
                on_console && same && (signed_in || session.logins.contains(&next.session))
            }
            // The same kind of worker twice is a restart, never a handover.
            _ => false,
        }
    }

    /// Whether the worker on `side` may ask Windows for the secure attention screen on the
    /// selected desktop (design 5.1). The login worker only on its own unlocked console
    /// desktop. The secure worker also on the lock and logon screens, under the permission,
    /// and only for the console attachment it was activated on.
    pub(super) fn sas(&mut self, side: Side, target: Target, epoch: u32) -> bool {
        let Some(worker) = self.side(side) else {
            return false;
        };
        let allowed = match side {
            Side::Login => {
                !target.locked && !target.logon_screen && target.stamp == worker.desktop.session
            }
            Side::Secure => {
                self.granted() && self.console == Some((target.number, worker.desktop.session))
            }
        };
        allowed && self.side_mut(side).is_some_and(|w| w.allow_sas(epoch))
    }

    /// The session is bound to the secure worker's desktop.
    pub(super) fn secure(&self) -> bool {
        self.bound() == Some(Side::Secure)
    }

    /// The console attachment a session with the permission is on, if it is still the console.
    fn secure_wanted(&self) -> Option<SecureTarget> {
        if !self.granted() {
            return None;
        }
        let (number, stamp) = self.session.as_ref()?.console?;
        (self.console == Some((number, stamp))).then_some(SecureTarget { number, stamp })
    }

    /// The desktop the session reserved or started on.
    pub(super) fn bound_desktop(&self) -> Option<Desktop> {
        self.session.as_ref()?.bound.map(|(_, desktop)| desktop)
    }

    /// `for_target` picked a desktop. Bind the session to the worker that offers it and
    /// to the console it belongs to, if any.
    pub(super) fn reserved(&mut self, desktop: Desktop) -> Result<Desktop, Reason> {
        let side = self.owner(&desktop).unwrap_or(Side::Login);
        let on_console = self
            .directory
            .current()
            .is_some_and(|t| t.transport == "console");
        if let Some(session) = &mut self.session {
            session.bound = Some((side, desktop));
            if !on_console {
                // The permission never leaves the console, whatever the ticket says.
                session.console = None;
                session.granted = false;
            }
        }
        Ok(desktop)
    }
}

impl Hub {
    /// A verified ticket is about to reserve the console (design 4.3). The service may
    /// now start the secure worker for the attachment the ticket will name: the server
    /// signs the permission for console desktops only, and `reserved` checks that.
    pub(super) fn reserve(&self, granted: bool) {
        let mut s = self.0.lock().unwrap();
        let logins = s
            .directory
            .entries
            .iter()
            .filter(|(t, _)| t.transport == "console" && !t.logon_screen)
            .map(|(t, _)| t.stamp)
            .collect();
        s.session = Some(Session {
            granted,
            since: filetime(),
            console: s.console,
            logins,
            typed: false,
            bound: None,
            epoch: 0,
            moving: false,
            reserved: Instant::now(),
        });
    }

    /// The secure worker, when it is up on the console of `target`.
    pub(super) fn secure_desktop(&self, target: Target) -> Option<Desktop> {
        let s = self.0.lock().unwrap();
        if target.transport != "console" {
            return None;
        }
        let console = s.console.filter(|c| c.0 == target.number)?;
        let worker = s.secure.as_ref()?;
        (worker.desktop.session == console.1 && worker.status.desktop_available)
            .then_some(worker.desktop)
    }

    /// The console attachment to start the secure worker for, if a session needs one and
    /// none is up.
    pub(crate) fn secure_launch(&self) -> Option<SecureTarget> {
        let mut s = self.0.lock().unwrap();
        s.expires();
        if s.secure.is_some() {
            return None;
        }
        s.secure_wanted()
    }

    /// Whether the session still needs the secure worker it has on `target`. The service
    /// closes the pipe as soon as this turns false: the permission is gone, the console
    /// attachment changed, or the reservation never started.
    pub(crate) fn secure_needed(&self, target: SecureTarget) -> bool {
        let mut s = self.0.lock().unwrap();
        s.expires();
        s.secure_wanted() == Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use desk_proto::v1::{InputEvent, KeyEvent, input_event::Event};

    const CONSOLE: ConsoleTarget = ConsoleTarget {
        number: 1,
        stamp: 90,
        logon_screen: false,
    };
    const SCREEN: ConsoleTarget = ConsoleTarget {
        logon_screen: true,
        ..CONSOLE
    };
    const ATTACHMENT: SecureTarget = SecureTarget {
        number: 1,
        stamp: 90,
    };

    /// A signed-in console user. `-1` signed in before any session, `i64::MAX` during one.
    fn console_user(stamp: u64, logon: i64) -> Target {
        Target {
            number: 1,
            stamp,
            transport: "console",
            locked: false,
            logon_screen: false,
            logon,
        }
    }

    fn report(available: bool) -> Packet {
        Packet {
            width: 640,
            height: 480,
            status: Some(AgentStatus {
                desktop_available: available,
                unavailable_reason: if available {
                    Reason::Unspecified
                } else {
                    Reason::DesktopUnavailable
                } as _,
                ..Default::default()
            }),
            ..Packet::new(Kind::Ready)
        }
    }

    fn frame(session: u64, epoch: u32) -> Packet {
        Packet {
            session,
            epoch,
            keyframe: true,
            video: vec![1],
            ..Packet::new(Kind::Frame)
        }
    }

    fn start(hub: &Hub, desktop: Desktop, epoch: u32) -> Result<()> {
        hub.command(Command::Start {
            desktop,
            epoch,
            username: "alice".into(),
            control: true,
        })
    }

    fn key(hub: &Hub, epoch: u32) -> Result<()> {
        hub.command(Command::Input(InputEvent {
            desktop_epoch: epoch,
            event: Some(Event::Key(KeyEvent {
                usb_hid_usage: 0x04,
                down: true,
            })),
        }))
    }

    fn listed(hub: &Hub, logon_screen: bool) -> String {
        hub.status()
            .windows_desktops
            .into_iter()
            .find(|d| d.logon_screen == logon_screen)
            .map(|d| d.id)
            .unwrap_or_default()
    }

    fn offered(hub: &Hub, side: Side) -> Desktop {
        hub.0.lock().unwrap().side(side).unwrap().desktop
    }

    /// A granted session running on the signed-in user's desktop. Both workers are up:
    /// the secure worker idles while `Default` receives input.
    async fn signed_in() -> Result<(Hub, mpsc::Receiver<Packet>, mpsc::Receiver<Packet>, Desktop)> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![console_user(11, -1)], Some(CONSOLE), true);
        assert!(hub.status().supports_secure_desktop);
        assert!(
            hub.secure_launch().is_none(),
            "no reservation, no secure worker"
        );
        hub.secure_grant(true);
        assert_eq!(hub.secure_launch(), Some(ATTACHMENT));
        let mut user = hub.attach(11).unwrap();
        hub.receive(report(true))?;
        let reserved = hub.for_target(&listed(&hub, false)).await.unwrap();
        assert_eq!(reserved.session, 11);
        let secure = hub.attach_side(Side::Secure, 90).unwrap();
        hub.receive_side(Side::Secure, report(false))?;
        let desktop = hub.desktop().unwrap();
        start(&hub, desktop, 1)?;
        let first = user.try_recv()?;
        assert_eq!((first.kind(), first.epoch), (Kind::Start, 1));
        assert!(
            !first.consented,
            "a session that starts on a user desktop asks as before"
        );
        Ok((hub, user, secure, desktop))
    }

    #[tokio::test(start_paused = true)]
    async fn a_lock_moves_a_granted_session_to_the_secure_worker_and_unlock_brings_it_back()
    -> Result<()> {
        let (hub, mut user, mut secure, desktop) = signed_in().await?;
        let mut frames = hub.subscribe();
        key(&hub, 1)?;
        let input = user.try_recv()?;
        assert_eq!(input.kind(), Kind::Input);
        let run = input.session;
        assert_ne!(run, 0);
        assert!(!hub.secure());

        // Lock. The user worker reports its desktop gone, then the secure one appears.
        hub.receive(report(false))?;
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        hub.receive_side(Side::Secure, report(true))?;
        // The loop has not paused yet: the session stays on the desktop it was bound to.
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        assert!(!hub.handover(&desktop, &offered(&hub, Side::Secure)));
        assert_eq!(
            hub.instance(),
            Some((desktop.session, desktop.worker)),
            "an unavailable desktop must not look like a lost session"
        );
        hub.command(Command::Pause)?;
        assert_eq!(user.try_recv()?.kind(), Kind::Pause);

        // Paused: the secure worker takes the console attachment over.
        let lock = hub.desktop().unwrap();
        assert_eq!(lock.session, 90);
        assert_ne!(lock.worker, desktop.worker);
        assert!(hub.handover(&desktop, &lock));
        start(&hub, lock, 2)?;
        assert!(hub.secure(), "the loop announces a secure epoch");
        let started = secure.try_recv()?;
        assert_eq!(started.kind(), Kind::Start);
        assert_eq!(
            started.epoch, 2,
            "the other worker continues the session's epochs"
        );
        assert_ne!(started.session, run);
        assert_eq!(hub.instance(), Some((lock.session, lock.worker)));
        // The user worker is left paused. Nothing of the old epoch reaches anyone.
        key(&hub, 1)?;
        assert!(user.try_recv().is_err());
        assert!(secure.try_recv().is_err());
        key(&hub, 2)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Input);
        hub.receive(frame(run, 1))?;
        assert!(frames.try_recv().is_err());
        hub.receive_side(Side::Secure, frame(started.session, 2))?;
        assert!(frames.try_recv()?.1.keyframe);

        // Unlock: the secure worker leaves, the same login worker resumes.
        hub.receive_side(Side::Secure, report(false))?;
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        hub.command(Command::Pause)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Pause);
        // The user unlocked locally: their worker has its desktop back.
        hub.receive(report(true))?;
        let back = hub.desktop().unwrap();
        assert_eq!(
            (back.session, back.worker),
            (desktop.session, desktop.worker)
        );
        assert!(hub.handover(&lock, &back));
        start(&hub, back, 3)?;
        let resumed = user.try_recv()?;
        assert_eq!(
            (resumed.kind(), resumed.epoch, resumed.session),
            (Kind::Start, 3, run)
        );
        assert!(
            !resumed.consented,
            "a login worker that already ran keeps its own approval"
        );
        assert!(!hub.secure());

        // The end reaches both workers, and the secure worker is no longer wanted.
        hub.command(Command::Stop)?;
        assert_eq!(user.try_recv()?.kind(), Kind::Stop);
        assert_eq!(secure.try_recv()?.kind(), Kind::Stop);
        assert!(hub.secure_launch().is_none() && !hub.secure());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn without_the_permission_a_lock_only_pauses() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![console_user(11, -1)], Some(CONSOLE), true);
        hub.secure_grant(false);
        assert!(
            hub.secure_launch().is_none(),
            "view-only or ungranted: no SYSTEM worker"
        );
        let mut user = hub.attach(11).unwrap();
        hub.receive(report(true))?;
        let desktop = hub.for_target(&listed(&hub, false)).await.unwrap();
        start(&hub, desktop, 1)?;
        assert_eq!(user.try_recv()?.kind(), Kind::Start);
        // A secure worker that happens to be up is ignored.
        let _secure = hub.attach_side(Side::Secure, 90).unwrap();
        hub.receive_side(Side::Secure, report(true))?;
        hub.receive(report(false))?;
        hub.command(Command::Pause)?;
        assert_eq!(user.try_recv()?.kind(), Kind::Pause);
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        assert!(!hub.handover(&desktop, &offered(&hub, Side::Secure)));
        assert!(!hub.secure() && hub.secure_launch().is_none());
        Ok(())
    }

    /// The remote holds the logon screen and a user appears. `typed`: the remote sent
    /// input there. `logon`: when that user signed in.
    async fn signed_in_during(
        typed: bool,
        logon: i64,
    ) -> Result<(Hub, mpsc::Receiver<Packet>, Desktop, Desktop)> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![], Some(SCREEN), true);
        hub.secure_grant(true);
        let mut secure = hub.attach_side(Side::Secure, 90).unwrap();
        hub.receive_side(Side::Secure, report(true))?;
        let screen = hub.for_target(&listed(&hub, true)).await.unwrap();
        assert_eq!(screen.session, 90);
        assert!(hub.secure());
        start(&hub, screen, 1)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Start);
        if typed {
            key(&hub, 1)?;
            assert_eq!(secure.try_recv()?.kind(), Kind::Input);
        }
        // The console is now the user's desktop. The selection follows it.
        hub.refresh_targets(vec![console_user(11, logon)], Some(CONSOLE), true);
        assert_eq!(hub.target(), Some(console_user(11, logon)));
        hub.receive_side(Side::Secure, report(false))?;
        hub.command(Command::Pause)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Pause);
        let user = hub.attach(11).unwrap();
        hub.receive(report(true))?;
        let desktop = hub.desktop().unwrap();
        assert_eq!(desktop.session, 11);
        Ok((hub, user, screen, desktop))
    }

    #[tokio::test(start_paused = true)]
    async fn the_remote_logon_continues_without_a_local_question() -> Result<()> {
        let (hub, mut user, screen, desktop) = signed_in_during(true, i64::MAX).await?;
        assert!(hub.handover(&screen, &desktop));
        start(&hub, desktop, 2)?;
        let started = user.try_recv()?;
        assert_eq!((started.kind(), started.epoch), (Kind::Start, 2));
        assert!(
            started.consented,
            "the service vouches: the only person who could answer is the remote"
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_logon_the_remote_did_not_type_ends_the_session() -> Result<()> {
        // Someone at the keyboard signed in while the remote was connected.
        let (hub, _user, screen, desktop) = signed_in_during(false, i64::MAX).await?;
        assert!(!hub.handover(&screen, &desktop));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_logon_older_than_the_reservation_is_not_the_remote_logon() -> Result<()> {
        // The directory had not listed it yet when the ticket reserved the logon screen.
        let (hub, _user, screen, desktop) = signed_in_during(true, -1).await?;
        assert!(!hub.handover(&screen, &desktop));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_locked_console_is_served_by_the_secure_worker_and_unlocks_into_its_own_login()
    -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(
            vec![Target {
                locked: true,
                ..console_user(11, -1)
            }],
            Some(CONSOLE),
            true,
        );
        // Without the permission a locked console stays closed, as before.
        hub.secure_grant(false);
        assert_eq!(
            hub.for_target(&listed(&hub, false)).await.unwrap_err(),
            Reason::DesktopUnavailable
        );
        hub.secure_grant(true);
        let mut secure = hub.attach_side(Side::Secure, 90).unwrap();
        hub.receive_side(Side::Secure, report(true))?;
        let screen = hub.for_target(&listed(&hub, false)).await.unwrap();
        assert_eq!(
            screen.session, 90,
            "the reservation names the console attachment"
        );
        start(&hub, screen, 1)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Start);
        // Unlock: the login that was signed in when the session was reserved.
        hub.refresh_targets(vec![console_user(11, -1)], Some(CONSOLE), true);
        hub.receive_side(Side::Secure, report(false))?;
        hub.command(Command::Pause)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Pause);
        let mut user = hub.attach(11).unwrap();
        hub.receive(report(true))?;
        let desktop = hub.desktop().unwrap();
        assert!(
            hub.handover(&screen, &desktop),
            "no input is needed to get back to the session's own login"
        );
        start(&hub, desktop, 2)?;
        let started = user.try_recv()?;
        assert_eq!((started.kind(), started.epoch), (Kind::Start, 2));
        assert!(started.consented);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn ctrl_alt_delete_on_lock_and_logon_screens_needs_the_permission() -> Result<()> {
        // On the logon screen.
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![], Some(SCREEN), true);
        hub.secure_grant(true);
        let mut secure = hub.attach_side(Side::Secure, 90).unwrap();
        hub.receive_side(Side::Secure, report(true))?;
        let screen = hub.for_target(&listed(&hub, true)).await.unwrap();
        start(&hub, screen, 1)?;
        let run = secure.try_recv()?.session;
        hub.receive_side(Side::Secure, frame(run, 1))?;
        let selected = hub.target().unwrap();
        assert!(hub.0.lock().unwrap().sas(Side::Secure, selected, 1));
        assert!(
            !hub.0.lock().unwrap().sas(Side::Secure, selected, 1),
            "once in five seconds"
        );
        assert!(!hub.0.lock().unwrap().sas(
            Side::Secure,
            Target {
                number: 2,
                ..selected
            },
            1
        ));
        hub.command(Command::Pause)?;
        assert!(!hub.0.lock().unwrap().sas(Side::Secure, selected, 1));

        // Without the permission a lock is closed to everyone, as before.
        let (hub, user, secure, _desktop) = signed_in().await?;
        hub.refresh_targets(vec![console_user(11, -1)], None, false);
        hub.receive(report(false))?;
        hub.command(Command::Pause)?;
        let locked = Target {
            locked: true,
            ..console_user(11, -1)
        };
        assert!(!hub.0.lock().unwrap().sas(Side::Login, locked, 1));
        assert!(!hub.0.lock().unwrap().sas(Side::Secure, locked, 1));
        drop((user, secure));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn another_attachment_or_another_login_ends_the_session() -> Result<()> {
        // Fast user switching: the console shows another session's logon screen.
        let (hub, user, secure, _desktop) = signed_in().await?;
        hub.receive(report(false))?;
        hub.command(Command::Pause)?;
        hub.refresh_targets(
            vec![],
            Some(ConsoleTarget {
                stamp: 91,
                ..SCREEN
            }),
            true,
        );
        assert!(
            hub.instance().is_none(),
            "nothing carries over to another attachment"
        );
        assert!(hub.secure_launch().is_none() && !hub.secure());
        drop((user, secure));

        // A new login in the same session number is another user's desktop.
        let (hub, user, secure, _desktop) = signed_in().await?;
        hub.refresh_targets(vec![console_user(12, i64::MAX)], Some(CONSOLE), true);
        assert!(hub.instance().is_none());
        assert!(hub.secure_launch().is_none());
        drop((user, secure));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn turning_the_local_switch_off_withdraws_the_permission() -> Result<()> {
        let (hub, user, secure, desktop) = signed_in().await?;
        hub.refresh_targets(vec![console_user(11, -1)], None, false);
        assert!(hub.secure_launch().is_none());
        assert!(!hub.status().supports_secure_desktop);
        hub.receive(report(false))?;
        hub.command(Command::Pause)?;
        hub.receive_side(Side::Secure, report(true))?;
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        assert!(!hub.handover(&desktop, &offered(&hub, Side::Secure)));
        drop((user, secure));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn the_permission_never_leaves_the_console() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let rdp = Target {
            number: 2,
            stamp: 22,
            transport: "rdp",
            locked: false,
            logon_screen: false,
            logon: -1,
        };
        hub.refresh_targets(vec![rdp], Some(CONSOLE), true);
        hub.secure_grant(true);
        let mut remote = hub.attach(22).unwrap();
        hub.receive(report(true))?;
        let desktop = hub.for_target(&listed(&hub, false)).await.unwrap();
        assert_eq!(desktop.session, 22);
        assert!(hub.secure_launch().is_none());
        start(&hub, desktop, 1)?;
        assert_eq!(remote.try_recv()?.kind(), Kind::Start);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_reservation_that_never_starts_releases_the_console() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![], Some(SCREEN), true);
        hub.secure_grant(true);
        assert_eq!(hub.secure_launch(), Some(ATTACHMENT));
        assert!(hub.secure_needed(ATTACHMENT));
        tokio::time::advance(UNSTARTED).await;
        assert!(
            hub.secure_launch().is_none(),
            "released on the first read after the deadline"
        );
        // The service reads the same answer on the pipe's liveness poll.
        assert!(!hub.secure_needed(ATTACHMENT));
        hub.refresh_targets(vec![], Some(SCREEN), true);
        assert!(hub.secure_launch().is_none());
        assert!(hub.instance().is_none());
        Ok(())
    }

    /// A granted reservation on a locked console, with the service's end of the secure
    /// worker's pipe in the Hub. The worker's end is returned for the test to drive.
    async fn reserved_pipe() -> Result<(
        Hub,
        tokio::task::JoinHandle<Result<()>>,
        tokio::io::DuplexStream,
    )> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(
            vec![Target {
                locked: true,
                ..console_user(11, -1)
            }],
            Some(CONSOLE),
            true,
        );
        hub.secure_grant(true);
        let target = hub.secure_launch().unwrap();
        assert_eq!(target, ATTACHMENT);
        let (service, mut process) = tokio::io::duplex(4096);
        let pipe = tokio::spawn({
            let hub = hub.clone();
            async move { hub.bridge_secure(service, target, || true).await }
        });
        assert_eq!(
            Packet::read(&mut process, 4096)
                .await
                .context("activate")?
                .kind(),
            Kind::Activate
        );
        Ok((hub, pipe, process))
    }

    async fn closes(pipe: tokio::task::JoinHandle<Result<()>>) -> Result<()> {
        let ended = timeout(Duration::from_secs(1), pipe).await??;
        assert_eq!(ended.unwrap_err().to_string(), "local session changed");
        Ok(())
    }

    /// Let `time` pass and the service poll the pipe meanwhile. Moving the clock does
    /// not poll other tasks; without the yield the polls would run in one burst later.
    async fn passes(time: Duration) {
        tokio::time::advance(time).await;
        tokio::task::yield_now().await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_secure_pipe_stays_while_the_session_runs_and_closes_with_it() -> Result<()> {
        let (hub, pipe, mut process) = reserved_pipe().await?;
        // A worker that is up must not look like one nobody needs (design 3.2).
        passes(Duration::from_secs(2)).await;
        assert!(!pipe.is_finished(), "the reservation holds the permission");
        report(true).send(&mut process).await?;
        let reported = |hub: &Hub| {
            hub.0
                .lock()
                .unwrap()
                .side(Side::Secure)
                .is_some_and(|w| w.status.desktop_available)
        };
        for _ in 0..100 {
            if reported(&hub) {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            reported(&hub),
            "the worker's report did not reach the service"
        );
        let screen = hub.for_target(&listed(&hub, false)).await.unwrap();
        start(&hub, screen, 1)?;
        assert_eq!(
            Packet::read(&mut process, 4096)
                .await
                .context("start")?
                .kind(),
            Kind::Start
        );
        passes(Duration::from_secs(2)).await;
        assert!(
            !pipe.is_finished(),
            "the running session holds the permission"
        );
        assert!(hub.secure_launch().is_none(), "and needs only one worker");
        hub.command(Command::Stop)?;
        assert_eq!(
            Packet::read(&mut process, 4096)
                .await
                .context("stop")?
                .kind(),
            Kind::Stop
        );
        closes(pipe).await?;
        assert!(
            hub.0.lock().unwrap().side(Side::Secure).is_none(),
            "the worker is detached with its pipe"
        );
        assert!(hub.secure_launch().is_none(), "nothing starts a new one");
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn turning_the_local_switch_off_closes_the_secure_pipe() -> Result<()> {
        let (hub, pipe, _process) = reserved_pipe().await?;
        passes(Duration::from_secs(2)).await;
        assert!(!pipe.is_finished());
        // The local administrator turned the switch off.
        hub.refresh_targets(
            vec![Target {
                locked: true,
                ..console_user(11, -1)
            }],
            None,
            false,
        );
        closes(pipe).await?;
        assert!(hub.secure_launch().is_none(), "nothing restarts the worker");
        drop(hub);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_restarted_worker_is_not_a_handover() -> Result<()> {
        let (hub, _user, _secure, desktop) = signed_in().await?;
        // The login worker died. The service starts another one for the same login.
        hub.detach();
        let mut next = hub.attach(11).unwrap();
        hub.receive(report(true))?;
        let again = hub.desktop().unwrap();
        assert_eq!(again.session, desktop.session);
        assert_ne!(again.worker, desktop.worker);
        assert!(!hub.handover(&desktop, &again));
        assert!(!hub.handover(&again, &offered(&hub, Side::Secure)));
        hub.command(Command::Stop)?;
        assert_eq!(next.try_recv()?.kind(), Kind::Stop);
        Ok(())
    }
}
