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

const LOGIN_WINDOW: Duration = Duration::from_secs(15);

/// A lock or an unlock moves the session to the other worker within a second. A pause
/// that lasts this long is noted, and again at each interval while it lasts.
const PAUSE_NOTED: Duration = Duration::from_secs(3);
const PAUSE_REPEATED: Duration = Duration::from_secs(10);

/// An ordinary lock has its lock screen within a moment. A paused session waits this long
/// before the service asks Windows for one.
const LOCK_SETTLED: Duration = Duration::from_secs(1);

/// Evidence of a transition only. Never carries a reusable ticket or grants access.
pub(super) struct ConsoleChange {
    attachment: (u32, u64),
    at: Instant,
    previous: desk_net::TicketTarget,
}

/// The remote session as the service binds it.
pub(crate) struct Session {
    #[cfg(windows)]
    _mode_guard: Option<std::fs::File>,
    /// The ticket carries the secure desktop permission (design 4.3).
    granted: bool,
    /// WTS clock when the console was reserved. A user that signed in later joined mid-session.
    since: i64,
    /// Session number and identity stamp of the console attachment.
    console: Option<(u32, u64)>,
    /// User sessions this session already ran on, or that were signed in when it was reserved.
    logins: Vec<u64>,
    /// Console logins since the reservation that the audit already has, by stamp (design 7).
    logons: Vec<u64>,
    /// The remote sent input on the secure desktop during its current visit.
    typed: Option<Instant>,
    ticket: Option<desk_net::TicketTarget>,
    started_at_logon: bool,
    change: Option<ConsoleChange>,
    owner_approved: bool,
    /// The worker the session loop is bound to, and the desktop it reserved or started.
    bound: Option<(Side, Desktop)>,
    /// The last started desktop epoch. Zero until the session starts.
    epoch: u32,
    /// The bound worker reported its desktop gone. Stay unavailable until the loop paused.
    moving: bool,
    /// While WTS is inconclusive only the existing pipe and subscription survive.
    console_gap: Option<Instant>,
    /// When the loop paused, and when that pause is next noted for an administrator.
    paused: Option<(Instant, Instant)>,
    /// The service asked Windows for the lock screen during this wait.
    lock_screen_asked: bool,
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
    pub(super) fn invalidate_login_approval(&mut self) {
        self.pending_login = None;
        if let Some(session) = &mut self.session {
            session.change = None;
            session.started_at_logon = false;
            if session.owner_approved {
                self.notes.push_back("stage=handoff_revoked".into());
                self.release();
            }
        }
    }

    fn console_change(&self, attachment: (u32, u64)) -> Option<ConsoleChange> {
        let session = self.session.as_ref()?;
        let previous = session.ticket.as_ref()?;
        let mode = self.service_mode.as_ref()?;
        if self.allowed.is_some()
            || !self.can_activate()
            || !self.granted()
            || !session.started_at_logon
            || !self.secure()
            || session.epoch != 1
            || session.console?.0 == attachment.0
            || session.typed?.elapsed() >= LOGIN_WINDOW
            || matches!(&mode.scope, ServiceScope::LegacyLogin(account) if previous.user_id != *account)
            || self.directory.entries.len() > 1
        {
            return None;
        }
        Some(ConsoleChange {
            attachment,
            at: Instant::now(),
            previous: previous.clone(),
        })
    }

    /// The pipe can close before the next inventory poll. Record a change only
    /// if Windows already confirms it. The next inventory must agree with it.
    pub(super) fn secure_exit(&mut self, observed: Option<(u32, u64)>) {
        if self.secure.is_some() && self.secure() {
            if let Some(change) = observed.and_then(|a| self.console_change(a)) {
                self.pending_login = Some(change);
                self.notes
                    .push_back("stage=handoff_wait reason=worker_exit_console_changed".into());
            }
        }
        self.set(Side::Secure, None);
    }

    /// Consume the opportunity once, on the first authenticated Start only.
    /// The login worker's SID comes from its process handle, never a network or IPC field.
    pub(super) fn approve_login(
        &mut self,
        side: Side,
        desktop: &Desktop,
        epoch: u32,
        control: bool,
    ) -> bool {
        if side != Side::Login || epoch != 1 || self.service_mode.is_none() {
            return false;
        }
        let change = self.session.as_mut().and_then(|s| s.change.take());
        let result = self.check_login(change.as_ref(), desktop, control);
        if let Err(reason) = result {
            if change.is_some() {
                self.notes
                    .push_back(format!("stage=handoff_declined reason={reason}"));
            }
            return false;
        }
        self.session.as_mut().unwrap().owner_approved = true;
        self.notes.push_back(if change.is_some() {
            "stage=handoff_approved".into()
        } else {
            "stage=unattended_approved".into()
        });
        true
    }

    fn check_login(
        &self,
        change: Option<&ConsoleChange>,
        desktop: &Desktop,
        control: bool,
    ) -> Result<(), &'static str> {
        let session = self.session.as_ref().ok_or("no_session")?;
        let ticket = session.ticket.as_ref().ok_or("no_ticket")?;
        let mode = self.service_mode.as_ref().ok_or("not_configured")?;
        // Do not rely on the monitor's last poll for an unattended Start.
        #[cfg(windows)]
        if let Some((store, binding)) = &self.service_store {
            if crate::windows::approval::read(store, binding).as_ref() != Some(mode) {
                return Err("revoked");
            }
        }
        if self.allowed.is_some()
            || !self.can_activate()
            || !self.granted()
            || !control
            || !ticket.secure_desktop
            || ticket.user_id.is_empty()
            || ticket.session_id.is_empty()
            || ticket.desktop_id.is_empty()
        {
            return Err("grant");
        }
        if let ServiceScope::LegacyLogin(account) = &mode.scope {
            if change.is_none() || &ticket.user_id != account {
                return Err("limited");
            }
        }
        let attachment = session.console.ok_or("desktop")?;
        if let Some(change) = change {
            if ticket.user_id != change.previous.user_id
                || ticket.session_id == change.previous.session_id
                || ticket.desktop_id == change.previous.desktop_id
                || ticket.issued_at_ms <= change.previous.issued_at_ms
                || change.at.elapsed() >= LOGIN_WINDOW
                || attachment != change.attachment
            {
                return Err("grant");
            }
        }
        let [(target, id)] = self.directory.entries.as_slice() else {
            return Err("inventory");
        };
        let worker = self.worker.as_ref().ok_or("worker")?;
        if session.epoch != 0
            || self.bound() != Some(Side::Login)
            || worker.run.is_some()
            || !worker.status.desktop_available
            || worker.desktop.worker != desktop.worker
            || worker.desktop.session != desktop.session
            || id != &ticket.desktop_id
            || self.directory.selected.as_ref() != Some(id)
            || target.stamp != desktop.session
            || target.transport != "console"
            || target.locked
            || target.logon_screen
            || target.number != attachment.0
            || session.console != self.console
        {
            return Err("desktop");
        }
        if worker.owner_sid.as_ref() != Some(&mode.owner) {
            return Err("windows_account");
        }
        Ok(())
    }

    pub(super) fn bound(&self) -> Option<Side> {
        self.session.as_ref()?.bound.map(|(side, _)| side)
    }

    /// The ticket's permission opens the secure desktops, in the Windows service. Without
    /// it the session stays where older agents leave it: a lock only pauses.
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
        if session.moving || session.console_gap.is_some() {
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
        anyhow::ensure!(session.console_gap.is_none(), "console not yet verified");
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
        let first = session.epoch == 0;
        session.bound = Some((side, desktop));
        session.epoch = epoch;
        session.moving = false;
        session.paused = None;
        session.lock_screen_asked = false;
        if side == Side::Login && !session.logins.contains(&desktop.session) {
            session.logins.push(desktop.session);
        }
        // Audit (design 7). A visit to the secure desktop begins with the session or on
        // arriving from the user's desktop. A start that repeats an epoch is no visit.
        let visit = match side {
            Side::Secure if first || previous == Some(Side::Login) => {
                Some(SessionEventType::SecureDesktopEntered)
            }
            Side::Login if previous == Some(Side::Secure) => {
                Some(SessionEventType::SecureDesktopLeft)
            }
            _ => None,
        };
        if let Some(kind) = visit {
            let name = self
                .side(Side::Secure)
                .map(|w| w.desktop_name.clone())
                .unwrap_or_default();
            self.note(kind, name);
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
            let now = Instant::now();
            session.paused.get_or_insert((now, now + PAUSE_NOTED));
        }
    }

    /// The session stays paused: neither worker offers a desktop the loop may take. The
    /// remote sees only a waiting page, so an administrator is told what Windows and each
    /// worker last reported. Fixed words and numbers, never a name or a key.
    pub(super) fn pause_wait(&mut self) {
        let now = Instant::now();
        let due = self.session.as_mut().and_then(|session| {
            let (since, next) = session.paused.as_mut()?;
            if now < *next {
                return None;
            }
            *next = now + PAUSE_REPEATED;
            Some((now.duration_since(*since), session.epoch))
        });
        let (Some((waited, epoch)), Some(trace)) = (due, &self.video_probe) else {
            return;
        };
        let bound = match self.bound() {
            Some(Side::Login) => "login",
            Some(Side::Secure) => "secure",
            None => "none",
        };
        // The selected desktop as the service itself last read it from Windows.
        let target = match self.directory.current() {
            None => "none",
            Some(t) if t.logon_screen => "logon_screen",
            Some(t) if t.locked => "locked",
            Some(_) => "unlocked",
        };
        let line = format!(
            "video sid={} epoch={epoch} stage=pause_wait paused_ms={} bound={bound} target={target}; {}",
            trace.tag,
            waited.as_millis(),
            self.waiting()
        );
        self.notes.push_back(line);
    }

    /// Windows can call the console locked while the input stays on the user's `Default`
    /// desktop: after an idle lock, or once the lock screen of a console without a display
    /// timed out. Then neither worker has a desktop to offer. A session that holds the
    /// permission and waits there, to start or to resume, has the service ask Windows for
    /// the secure attention screen once per wait; the secure worker shows what comes.
    /// Nothing is typed into `Default`, and Windows alone decides whether it answers.
    pub(super) fn lock_screen_due(&mut self) -> Option<(Target, (u32, u64))> {
        let wanted = self.secure_wanted()?;
        let target = self.directory.current()?;
        if target.transport != "console"
            || target.number != wanted.number
            || !target.locked
            || target.logon_screen
        {
            return None;
        }
        let worker = self.secure.as_ref()?;
        if worker.desktop.session != wanted.stamp
            || worker.status.desktop_available
            || worker.probe.as_ref()?.input_default != Some(true)
        {
            return None;
        }
        let session = self.session.as_mut()?;
        let wait = match session.paused {
            Some((since, _)) if since.elapsed() >= LOCK_SETTLED => "pause",
            Some(_) => return None,
            None if session.bound.is_none() => "reservation",
            None => return None,
        };
        if std::mem::replace(&mut session.lock_screen_asked, true) {
            return None;
        }
        self.notes.push_back(format!(
            "stage=lock_screen_requested session={} wait={wait}",
            wanted.number
        ));
        Some((target, (wanted.number, wanted.stamp)))
    }

    /// Input reached the secure worker. Only such a logon is the remote's own.
    pub(super) fn typed(&mut self, side: Side) {
        if side == Side::Secure {
            if let Some(session) = &mut self.session {
                session.typed = Some(Instant::now());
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
            session.typed = None;
        }
        session.moving |= bound == Some(side) && running && !status.desktop_available;
    }

    /// The service reread the console attachment. From the first reading on, this Hub is
    /// the Windows service: it can run the secure worker, and the server's device policy
    /// alone decides which tickets carry the permission (design 4.2, revised 2026-12-15).
    pub(super) fn holds(&mut self, console: Option<ConsoleTarget>) {
        self.console = console.map(|c| (c.number, c.stamp));
        self.secure_support = true;
        if self.pending_login.as_ref().is_some_and(|change| {
            Some(change.attachment) != self.console
                || change.at.elapsed() >= LOGIN_WINDOW
                || self.directory.entries.len() > 1
        }) {
            self.pending_login = None;
        }
    }

    pub(super) fn rechecking_console(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.console_gap.is_some())
    }

    /// Enumeration and the active console are sampled separately during unlock.
    /// Do not interpret a missing sample as either a new identity or authorization.
    pub(super) fn keep_selection(&mut self, lost: bool) -> bool {
        let running = self
            .session
            .as_ref()
            .filter(|s| s.granted && s.epoch != 0 && self.secure() && self.secure.is_some());
        let Some(session) = running else {
            return !lost || self.follows_console();
        };
        let Some(expected) = session.console else {
            return false;
        };
        if self.console.is_some_and(|current| current != expected)
            || session
                .console_gap
                .is_some_and(|since| since.elapsed() >= CONSOLE_RECHECK)
        {
            return false;
        }
        if self.console == Some(expected) && (!lost || self.follows_console()) {
            if self.session.as_mut().unwrap().console_gap.take().is_some() {
                if let Some(trace) = &self.video_probe {
                    self.notes.push_back(format!(
                        "video sid={} epoch={} stage=console_restored",
                        trace.tag, trace.epoch
                    ));
                }
            }
            return true;
        }
        if !self.rechecking_console() {
            let session = self.session.as_mut().unwrap();
            session.console_gap = Some(Instant::now());
            let worker = self.secure.as_mut().unwrap();
            session.moving |= worker.epoch.active().is_some();
            worker.status.desktop_available = false;
            worker.status.unavailable_reason = Reason::DesktopUnavailable as _;
            worker.approved_frame = false;
            if let Some(trace) = &self.video_probe {
                self.notes.push_back(format!(
                    "video sid={} epoch={} stage=console_wait",
                    trace.tag, trace.epoch
                ));
            }
        }
        true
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
        if self.session.is_some() {
            self.pending_login = self.console.and_then(|a| self.console_change(a));
            if self.pending_login.is_some() {
                self.notes
                    .push_back("stage=handoff_wait reason=console_number_changed".into());
            }
        }
        // Distinguish directory invalidation from worker exit. Do not log
        // desktop keys, user identities or the attachment stamps themselves.
        if let (Some(session), Some(trace)) = (&self.session, &self.video_probe) {
            if session.epoch != 0 && session.epoch == trace.epoch {
                let reason = match (session.console, self.console) {
                    (None, _) => "target_removed",
                    (Some(_), None) => "console_unavailable",
                    (Some((old, _)), Some((new, _))) if old != new => "console_number_changed",
                    (Some(old), Some(new)) if old != new => "attachment_changed",
                    _ => "target_unavailable",
                };
                self.notes.push_back(format!(
                    "video sid={} epoch={} stage=target_lost reason={reason}",
                    trace.tag, trace.epoch
                ));
            }
        }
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
            || session.console_gap.is_some()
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
                // Returning through a later lock/UAC must not extend a standing
                // approval to a different Windows user.
                if session.owner_approved
                    && !self.service_mode.as_ref().is_some_and(|mode| {
                        self.worker.as_ref().and_then(|w| w.owner_sid.as_ref()) == Some(&mode.owner)
                    })
                {
                    return false;
                }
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
                    && session.typed.is_some()
                    && login.is_some_and(|t| t.logon >= session.since);
                let same =
                    console.is_some_and(|(number, _)| login.is_some_and(|t| t.number == number));
                on_console && same && (signed_in || session.logins.contains(&next.session))
            }
            // The same kind of worker twice is a restart, never a handover.
            _ => false,
        }
    }

    /// A login that appeared on the console since the session reserved it is audited with
    /// its user's name (design 7), whoever typed it. Whether the session may follow that
    /// login is `handover`'s decision, and one that ends here is still audited first.
    pub(super) fn logon_audit(&mut self) {
        let fresh: Vec<(u64, String)> = {
            let Some(session) = &self.session else {
                return;
            };
            if !session.console.is_some_and(|c| self.console == Some(c)) {
                return;
            }
            self.directory
                .entries
                .iter()
                .filter(|(t, _)| {
                    t.transport == "console"
                        && !t.logon_screen
                        && t.logon >= session.since
                        && !session.logons.contains(&t.stamp)
                })
                .map(|(t, _)| {
                    (
                        t.stamp,
                        self.directory
                            .users
                            .get(&t.stamp)
                            .cloned()
                            .unwrap_or_default(),
                    )
                })
                .collect()
        };
        if let Some(session) = &mut self.session {
            session.logons.extend(fresh.iter().map(|(stamp, _)| *stamp));
        }
        for (_, user) in fresh {
            self.note(SessionEventType::Logon, user);
        }
    }

    /// Queue an audit fact for the session loop (design 7). The oldest go first when a
    /// session moves more often than the loop collects.
    fn note(&mut self, kind: SessionEventType, detail: String) {
        const LIMIT: usize = 64;
        if self.facts.len() == LIMIT {
            self.facts.pop_front();
        }
        self.facts.push_back(Fact {
            kind,
            detail,
            at: Instant::now(),
        });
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

    /// One line for the service's notes: what stood between a reservation and the desktop
    /// it waited for. The permission, whether the console attachment of the ticket still
    /// stands, whether the service was to start a secure worker, and what each worker last
    /// said, also after it is gone.
    pub(super) fn waiting(&self) -> String {
        let reserved = self.session.as_ref().and_then(|s| s.console);
        let attachment = match (reserved, self.console) {
            (None, _) => "none",
            (Some(reserved), Some(now)) if reserved == now => "kept",
            _ => "changed",
        };
        let said = |side: Side| match self.side(side) {
            Some(worker) => worker.describe(),
            None => self.last_report[side as usize]
                .as_deref()
                .unwrap_or("none started")
                .to_owned(),
        };
        format!(
            "permission={} console attachment={attachment}; secure worker wanted={}; login worker {}; secure worker {}",
            self.granted(),
            self.secure_wanted().is_some(),
            said(Side::Login),
            said(Side::Secure),
        )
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
        let screen = self.directory.entries.len() == 1
            && self.directory.current().is_some_and(|t| t.logon_screen);
        if let Some(session) = &mut self.session {
            session.started_at_logon = screen
                && side == Side::Secure
                && session.ticket.as_ref().is_some_and(|ticket| {
                    Some(&ticket.desktop_id) == self.directory.selected.as_ref()
                });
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
    #[cfg(test)]
    pub(super) fn secure_grant(&self, granted: bool) {
        self.reserve(granted, None);
    }

    #[cfg(windows)]
    pub(crate) fn service_store(&self, store: &crate::Store, binding: String) {
        self.0.lock().unwrap().service_store = Some((crate::Store(store.0.clone()), binding));
    }

    pub(crate) fn service_mode(&self, approval: Option<ServiceMode>) {
        let mut s = self.0.lock().unwrap();
        if s.service_mode != approval {
            s.invalidate_login_approval();
            s.service_mode = approval;
        }
    }

    /// A verified ticket is about to reserve the console (design 4.3). The service may
    /// now start the secure worker for the attachment the ticket will name: the server
    /// signs the permission for console desktops only, and `reserved` checks that.
    pub(super) fn reserve(&self, granted: bool, ticket: Option<desk_net::TicketTarget>) {
        let mut s = self.0.lock().unwrap();
        #[cfg(windows)]
        let guard = if let Some(path) = s.service_store.as_ref().map(|(store, _)| store.0.clone()) {
            // The local mode dialog and a service session must never overlap.
            s.expires();
            if s.session.as_ref().is_some_and(|session| session.epoch == 0) {
                s.forget();
            }
            let Ok(guard) = crate::Store(path).lock("unattended.lock") else {
                s.pending_login = None;
                return;
            };
            Some(guard)
        } else {
            None
        };
        let logins = s
            .directory
            .entries
            .iter()
            .filter(|(t, _)| t.transport == "console" && !t.logon_screen)
            .map(|(t, _)| t.stamp)
            .collect();
        s.session = Some(Session {
            #[cfg(windows)]
            _mode_guard: guard,
            granted,
            since: filetime(),
            console: s.console,
            logins,
            logons: Vec::new(),
            typed: None,
            ticket,
            started_at_logon: false,
            change: s.pending_login.take(),
            owner_approved: false,
            bound: None,
            epoch: 0,
            moving: false,
            console_gap: None,
            paused: None,
            lock_screen_asked: false,
            reserved: Instant::now(),
        });
    }

    /// The console to ask Windows for the lock screen on, at most once per wait. See
    /// `State::lock_screen_due`.
    pub(crate) fn lock_screen_due(&self) -> Option<(Target, (u32, u64))> {
        self.0.lock().unwrap().lock_screen_due()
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
        if s.secure.is_some() || s.rechecking_console() {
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
        if let Some(session) = &s.session {
            if let Some(since) = session.console_gap {
                return since.elapsed() < CONSOLE_RECHECK
                    && s.granted()
                    && s.secure()
                    && s.secure.is_some()
                    && session.console == Some((target.number, target.stamp));
            }
        }
        s.secure_wanted() == Some(target)
    }

    /// The lines a reservation left for an administrator, oldest first, each taken once.
    /// Only the service writes them; the remote is told nothing beyond the reason code.
    pub(crate) fn take_notes(&self) -> Vec<String> {
        let mut s = self.0.lock().unwrap();
        s.notes.drain(..).collect()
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
        hub.refresh_targets(vec![console_user(11, -1)], Some(CONSOLE));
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
    async fn a_pause_neither_worker_ends_is_noted_with_what_each_last_saw() -> Result<()> {
        let (hub, mut user, _secure, desktop) = signed_in().await?;
        hub.video_epoch("a6289861", 1);
        hub.take_notes();
        let poll = || hub.refresh_targets(vec![console_user(11, -1)], Some(CONSOLE));
        // The login worker withdraws its desktop while the secure worker has none: Windows
        // still calls the session locked although `Default` receives input again.
        hub.receive(Packet {
            probe: Some(DesktopProbe {
                lock: Some(0),
                thread_default: Some(true),
                input_default: Some(true),
                receiving: Some(true),
            }),
            ..report(false)
        })?;
        poll();
        assert!(
            hub.take_notes().is_empty(),
            "nothing before the loop paused"
        );
        hub.command(Command::Pause)?;
        assert_eq!(user.try_recv()?.kind(), Kind::Pause);
        tokio::time::advance(Duration::from_millis(2900)).await;
        poll();
        assert!(
            hub.take_notes().is_empty(),
            "a lock and unlock handover is shorter"
        );
        tokio::time::advance(Duration::from_millis(200)).await;
        poll();
        let said = "bound=login target=unlocked; permission=true console attachment=kept; secure worker wanted=true; login worker available=false reason=DesktopUnavailable pending=false size=640x480 capturing=false attached=\"\" wts=locked thread=default input=default io=true; secure worker available=false reason=DesktopUnavailable pending=false size=0x0 capturing=false attached=\"\"";
        assert_eq!(
            hub.take_notes(),
            [format!(
                "video sid=a6289861 epoch=1 stage=pause_wait paused_ms=3100 {said}"
            )]
        );
        poll();
        assert!(hub.take_notes().is_empty(), "said once, then at intervals");
        tokio::time::advance(Duration::from_secs(10)).await;
        poll();
        assert_eq!(
            hub.take_notes(),
            [format!(
                "video sid=a6289861 epoch=1 stage=pause_wait paused_ms=13100 {said}"
            )]
        );
        // The desktop is back: the next epoch ends the wait and its notes.
        hub.receive(report(true))?;
        start(&hub, hub.desktop().unwrap(), 2)?;
        assert_eq!(hub.desktop().unwrap().worker, desktop.worker);
        tokio::time::advance(Duration::from_secs(30)).await;
        poll();
        assert!(hub.take_notes().is_empty());
        Ok(())
    }

    /// What a worker reports while Windows keeps input on the user's `Default` desktop.
    fn on_default(available: bool) -> Packet {
        Packet {
            probe: Some(DesktopProbe {
                lock: Some(0),
                thread_default: Some(false),
                input_default: Some(true),
                receiving: Some(true),
            }),
            ..report(available)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_console_locked_on_the_user_desktop_is_asked_for_its_lock_screen() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let locked = Target {
            locked: true,
            ..console_user(11, -1)
        };
        let poll = || hub.refresh_targets(vec![locked], Some(CONSOLE));
        poll();
        assert!(hub.lock_screen_due().is_none(), "no session waits for it");
        hub.secure_grant(true);
        let _secure = hub.attach_side(Side::Secure, 90).unwrap();
        // Windows calls the console locked, but no secure desktop took the input: the
        // secure worker has nothing to show and the login worker may not show a lock.
        hub.receive_side(Side::Secure, on_default(false))?;
        let id = listed(&hub, false);
        let service = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            poll();
            assert_eq!(hub.lock_screen_due(), Some((locked, (1, 90))));
            poll();
            assert!(hub.lock_screen_due().is_none(), "asked once per wait");
            assert_eq!(
                hub.take_notes(),
                ["stage=lock_screen_requested session=1 wait=reservation"]
            );
            // Windows answered: the lock screen has the input and the secure worker shows it.
            hub.receive_side(Side::Secure, report(true))
        };
        let (reserved, answered) = tokio::join!(hub.for_target(&id), service);
        answered?;
        assert_eq!(reserved.unwrap().session, 90);
        assert!(
            hub.lock_screen_due().is_none(),
            "the reservation has its desktop"
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn the_lock_screen_is_asked_for_only_under_the_permission_and_on_default() -> Result<()> {
        let locked = Target {
            locked: true,
            ..console_user(11, -1)
        };
        for (granted, secure) in [(false, on_default(false)), (true, report(false))] {
            let hub = Hub::default();
            hub.signal(Some(DeviceState::Active));
            hub.refresh_targets(vec![locked], Some(CONSOLE));
            hub.secure_grant(granted);
            let _secure = hub.attach_side(Side::Secure, 90).unwrap();
            // Without a probe nothing says where the input is.
            hub.receive_side(Side::Secure, secure)?;
            let id = listed(&hub, false);
            let service = async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                hub.refresh_targets(vec![locked], Some(CONSOLE));
                hub.lock_screen_due()
            };
            let (reserved, due) = tokio::join!(hub.for_target(&id), service);
            assert_eq!(reserved.unwrap_err(), Reason::DesktopUnavailable);
            assert!(due.is_none());
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_paused_by_a_lock_that_shows_no_lock_screen_asks_for_it() -> Result<()> {
        let (hub, mut user, mut secure, _desktop) = signed_in().await?;
        hub.take_notes();
        let locked = Target {
            locked: true,
            ..console_user(11, -1)
        };
        let poll = || hub.refresh_targets(vec![locked], Some(CONSOLE));
        // Idle lock: the login worker withdraws its desktop, the input stays on `Default`.
        hub.receive(on_default(false))?;
        hub.receive_side(Side::Secure, on_default(false))?;
        poll();
        assert!(hub.lock_screen_due().is_none(), "the session still runs");
        hub.command(Command::Pause)?;
        assert_eq!(user.try_recv()?.kind(), Kind::Pause);
        poll();
        assert!(
            hub.lock_screen_due().is_none(),
            "an ordinary lock reaches its lock screen within a moment"
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        poll();
        assert_eq!(hub.lock_screen_due(), Some((locked, (1, 90))));
        assert_eq!(
            hub.take_notes(),
            ["stage=lock_screen_requested session=1 wait=pause"]
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        poll();
        assert!(hub.lock_screen_due().is_none(), "asked once per pause");

        // The lock screen came. The session moves to it, and a later pause may ask again.
        hub.receive_side(Side::Secure, report(true))?;
        let lock = hub.desktop().unwrap();
        start(&hub, lock, 2)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Start);
        hub.receive_side(Side::Secure, on_default(false))?;
        hub.command(Command::Pause)?;
        tokio::time::advance(Duration::from_secs(1)).await;
        poll();
        assert_eq!(hub.lock_screen_due(), Some((locked, (1, 90))));

        // Unlocked, or the input already on a secure desktop: nothing to ask for.
        let (hub, _user, _secure, _desktop) = signed_in().await?;
        hub.receive(on_default(false))?;
        hub.receive_side(Side::Secure, on_default(false))?;
        hub.command(Command::Pause)?;
        tokio::time::advance(Duration::from_secs(1)).await;
        hub.refresh_targets(vec![console_user(11, -1)], Some(CONSOLE));
        assert!(
            hub.lock_screen_due().is_none(),
            "Windows does not call it locked"
        );
        poll();
        hub.receive_side(
            Side::Secure,
            Packet {
                probe: Some(DesktopProbe {
                    lock: Some(0),
                    thread_default: Some(false),
                    input_default: Some(false),
                    receiving: Some(true),
                }),
                ..report(false)
            },
        )?;
        assert!(
            hub.lock_screen_due().is_none(),
            "a secure desktop has the input"
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn without_the_permission_a_lock_only_pauses() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![console_user(11, -1)], Some(CONSOLE));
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
        hub.refresh_targets(vec![], Some(SCREEN));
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
        hub.refresh_targets(vec![console_user(11, logon)], Some(CONSOLE));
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
    async fn capture_denial_before_directory_refresh_keeps_the_subscription_until_handover()
    -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![], Some(SCREEN));
        hub.secure_grant(true);
        let mut secure = hub.attach_side(Side::Secure, SCREEN.stamp)?;
        hub.receive_side(Side::Secure, secure_report(true))?;
        let screen = hub.for_target(&listed(&hub, true)).await.unwrap();
        hub.video_epoch("847aa7b2", 1);
        start(&hub, screen, 1)?;
        let run = secure.try_recv()?.session;
        let mut frames = hub.subscribe();
        hub.receive_side(Side::Secure, frame(run, 1))?;
        assert_eq!(frames.try_recv()?.0, 1);
        key(&hub, 1)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Input);
        hub.receive_side(
            Side::Secure,
            Packet {
                session: run,
                epoch: 1,
                sample: Some(VideoSample {
                    stage: VideoStage::CaptureDenied as _,
                    ..Default::default()
                }),
                ..Packet::new(Kind::VideoNote)
            },
        )?;
        assert!(
            hub.take_notes()
                .iter()
                .any(|line| line.contains("stage=capture_denied_pause"))
        );
        hub.receive_side(Side::Secure, secure_report(false))?;
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        hub.command(Command::Pause)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Pause);
        hub.refresh_targets(vec![], Some(SCREEN));
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        assert!(!frames.is_closed());
        hub.refresh_targets(vec![console_user(11, i64::MAX)], Some(CONSOLE));
        let mut user = hub.attach(11)?;
        hub.receive(report(true))?;
        let desktop = hub.desktop().unwrap();
        assert!(hub.handover(&screen, &desktop));
        start(&hub, desktop, 2)?;
        let login = user.try_recv()?;
        hub.receive_side(Side::Secure, frame(run, 1))?;
        hub.receive(frame(login.session, 2))?;
        assert_eq!(frames.try_recv()?.0, 2);
        Ok(())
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

    /// The secure worker's report, naming the desktop it is attached to.
    fn secure_report(available: bool) -> Packet {
        Packet {
            desktop: "Winlogon".into(),
            ..report(available)
        }
    }

    fn audit(hub: &Hub) -> Vec<(SessionEventType, String)> {
        hub.facts()
            .into_iter()
            .map(|fact| (fact.kind, fact.detail))
            .collect()
    }

    /// The remote holds the logon screen, then a user signs in on the console. `typed`:
    /// the remote sent input there. The console is now the user's desktop and the loop
    /// has paused.
    async fn logon_during(typed: bool) -> Result<(Hub, mpsc::Receiver<Packet>, Desktop, Desktop)> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![], Some(SCREEN));
        hub.secure_grant(true);
        let mut secure = hub.attach_side(Side::Secure, 90).unwrap();
        hub.receive_side(Side::Secure, secure_report(true))?;
        let screen = hub.for_target(&listed(&hub, true)).await.unwrap();
        start(&hub, screen, 1)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Start);
        if typed {
            key(&hub, 1)?;
            assert_eq!(secure.try_recv()?.kind(), Kind::Input);
        }
        // Windows signed a user in. The service reads the console again and asks its name.
        hub.logon_users([(11, "alice".into())]);
        hub.refresh_targets(vec![console_user(11, i64::MAX)], Some(CONSOLE));
        hub.receive_side(Side::Secure, secure_report(false))?;
        hub.command(Command::Pause)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Pause);
        let user = hub.attach(11).unwrap();
        hub.receive(report(true))?;
        let desktop = hub.desktop().unwrap();
        assert_eq!(desktop.session, 11);
        Ok((hub, user, screen, desktop))
    }

    #[tokio::test(start_paused = true)]
    async fn a_logon_during_the_session_is_audited_with_the_users_name_once() -> Result<()> {
        let (hub, mut user, screen, desktop) = logon_during(true).await?;
        assert_eq!(
            audit(&hub),
            [
                (SessionEventType::SecureDesktopEntered, "Winlogon".into()),
                (SessionEventType::Logon, "alice".into()),
            ],
            "a session that begins on the logon screen enters it too"
        );
        // Every later reading of the console sees the same login.
        hub.refresh_targets(vec![console_user(11, i64::MAX)], Some(CONSOLE));
        assert!(audit(&hub).is_empty(), "one login, one audit event");
        // The session follows the remote's own logon and leaves the secure desktop.
        assert!(hub.handover(&screen, &desktop));
        start(&hub, desktop, 2)?;
        assert_eq!(user.try_recv()?.kind(), Kind::Start);
        assert_eq!(
            audit(&hub),
            [(SessionEventType::SecureDesktopLeft, "Winlogon".into())]
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_logon_someone_else_typed_is_audited_too() -> Result<()> {
        // Someone at the keyboard signed in. The session ends; the logon is on record.
        let (hub, _user, screen, desktop) = logon_during(false).await?;
        assert!(!hub.handover(&screen, &desktop));
        assert_eq!(
            audit(&hub).last(),
            Some(&(SessionEventType::Logon, "alice".into()))
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_lock_and_unlock_are_audited_and_an_unlocked_user_did_not_log_on() -> Result<()> {
        let (hub, mut user, mut secure, desktop) = signed_in().await?;
        assert!(
            audit(&hub).is_empty(),
            "a session on a user's desktop enters nothing"
        );
        // The console locked. The user signed in before the session.
        hub.logon_users([(11, "alice".into())]);
        hub.refresh_targets(
            vec![Target {
                locked: true,
                ..console_user(11, -1)
            }],
            Some(CONSOLE),
        );
        hub.receive(report(false))?;
        hub.receive_side(Side::Secure, secure_report(true))?;
        hub.command(Command::Pause)?;
        assert_eq!(user.try_recv()?.kind(), Kind::Pause);
        let lock = hub.desktop().unwrap();
        assert!(hub.handover(&desktop, &lock));
        start(&hub, lock, 2)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Start);
        assert_eq!(
            audit(&hub),
            [(SessionEventType::SecureDesktopEntered, "Winlogon".into())]
        );
        // Unlocked: back on the same user's desktop, which is no logon.
        hub.receive_side(Side::Secure, secure_report(false))?;
        hub.command(Command::Pause)?;
        hub.receive(report(true))?;
        let back = hub.desktop().unwrap();
        assert!(hub.handover(&lock, &back));
        start(&hub, back, 3)?;
        assert_eq!(user.try_recv()?.kind(), Kind::Start);
        assert_eq!(
            audit(&hub),
            [(SessionEventType::SecureDesktopLeft, "Winlogon".into())]
        );
        drop(secure);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_that_starts_on_a_locked_console_enters_the_secure_desktop() -> Result<()> {
        let (hub, pipe, mut process) = reserved_pipe().await?;
        secure_report(true).send(&mut process).await?;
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
        assert!(reported(&hub));
        let screen = hub.for_target(&listed(&hub, false)).await.unwrap();
        start(&hub, screen, 1)?;
        assert_eq!(
            Packet::read(&mut process, 4096)
                .await
                .context("start")?
                .kind(),
            Kind::Start
        );
        assert_eq!(
            audit(&hub),
            [(SessionEventType::SecureDesktopEntered, "Winlogon".into())]
        );
        hub.command(Command::Stop)?;
        assert_eq!(
            audit(&hub),
            [],
            "a session that ends on the secure desktop never left it"
        );
        closes(pipe).await?;
        Ok(())
    }

    #[test]
    fn the_logon_screen_is_reported_with_the_desktop_the_server_may_hide() -> Result<()> {
        let hub = Hub::default();
        assert_eq!(hub.status().windows_logon_screen, None, "nothing read yet");
        // The console sits at its logon screen. The service lists it; the server keeps
        // it from accounts whose tickets carry no permission.
        hub.logon_screen(Some(true));
        hub.refresh_targets(vec![], Some(SCREEN));
        let status = hub.status();
        assert_eq!(status.windows_logon_screen, Some(true));
        assert_eq!(status.windows_desktops.len(), 1);
        assert!(status.supports_secure_desktop);
        // RDP took the console: nothing to report and nothing to list.
        hub.logon_screen(None);
        hub.refresh_targets(vec![], None);
        let status = hub.status();
        assert_eq!(status.windows_logon_screen, None);
        assert!(status.windows_desktops.is_empty());
        assert!(
            status.supports_secure_desktop,
            "the server's policy withholds access, never a local switch"
        );
        Ok(())
    }

    #[test]
    fn the_audit_keeps_the_latest_facts_of_a_session_that_keeps_moving() {
        let hub = Hub::default();
        {
            let mut state = hub.0.lock().unwrap();
            for _ in 0..70 {
                state.note(SessionEventType::SecureDesktopEntered, "Winlogon".into());
            }
        }
        assert_eq!(hub.facts().len(), 64);
        assert!(hub.facts().is_empty(), "collected once");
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
        hub.refresh_targets(vec![console_user(11, -1)], Some(CONSOLE));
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
        hub.refresh_targets(vec![], Some(SCREEN));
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
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let locked = Target {
            locked: true,
            ..console_user(11, -1)
        };
        hub.refresh_targets(vec![locked], Some(CONSOLE));
        hub.secure_grant(false);
        let user = hub.attach(11).unwrap();
        hub.receive(report(true))?;
        let secure = hub.attach_side(Side::Secure, 90).unwrap();
        hub.receive_side(Side::Secure, report(true))?;
        assert!(!hub.0.lock().unwrap().sas(Side::Login, locked, 1));
        assert!(!hub.0.lock().unwrap().sas(Side::Secure, locked, 1));
        drop((user, secure));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn transient_console_gap_pauses_and_preserves_the_video_subscription() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        let user = console_user(11, -1);
        hub.refresh_targets(
            vec![Target {
                locked: true,
                ..user
            }],
            Some(CONSOLE),
        );
        hub.secure_grant(true);
        let mut secure = hub.attach_side(Side::Secure, ATTACHMENT.stamp).unwrap();
        hub.receive_side(Side::Secure, report(true))?;
        let lock = hub.for_target(&listed(&hub, false)).await.unwrap();
        hub.video_epoch("0123abcd", 1);
        start(&hub, lock, 1)?;
        let run = secure.try_recv()?.session;
        let mut frames = hub.subscribe();
        hub.refresh_targets(vec![], None);
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        assert_eq!(hub.instance(), Some((lock.session, lock.worker)));
        assert!(hub.secure_needed(ATTACHMENT));
        assert!(hub.secure_launch().is_none());
        hub.receive_side(Side::Secure, report(true))?;
        hub.receive_side(Side::Secure, frame(run, 1))?;
        key(&hub, 1)?;
        assert!(frames.try_recv().is_err() && !frames.is_closed());
        assert!(secure.try_recv().is_err());
        hub.command(Command::Pause)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Pause);
        hub.receive_side(Side::Secure, report(true))?;
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        // The console comes back before the directory can enumerate its user.
        hub.refresh_targets(vec![], Some(CONSOLE));
        assert_eq!(hub.desktop().unwrap_err(), Reason::DesktopUnavailable);
        hub.refresh_targets(vec![user], Some(CONSOLE));
        let notes = hub.take_notes();
        assert_eq!(
            notes
                .iter()
                .filter(|s| s.contains("stage=console_wait"))
                .count(),
            1
        );
        assert_eq!(
            notes
                .iter()
                .filter(|s| s.contains("stage=console_restored"))
                .count(),
            1
        );
        let mut login = hub.attach(user.stamp)?;
        hub.receive(report(true))?;
        let target = hub.desktop().unwrap();
        assert!(hub.handover(&lock, &target));
        start(&hub, target, 2)?;
        let cmd = login.try_recv()?;
        assert!(cmd.consented && cmd.epoch == 2);
        hub.receive_side(Side::Secure, frame(run, 1))?;
        hub.receive(frame(cmd.session, 2))?;
        assert_eq!(frames.try_recv()?.0, 2);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn unresolved_or_replaced_console_never_resumes_the_paused_session() -> Result<()> {
        for replacement in [
            None,
            Some(ConsoleTarget {
                stamp: 91,
                ..SCREEN
            }),
        ] {
            let hub = Hub::default();
            hub.signal(Some(DeviceState::Active));
            hub.refresh_targets(vec![], Some(SCREEN));
            hub.secure_grant(true);
            let mut secure = hub.attach_side(Side::Secure, ATTACHMENT.stamp).unwrap();
            hub.receive_side(Side::Secure, report(true))?;
            let screen = hub.for_target(&listed(&hub, true)).await.unwrap();
            start(&hub, screen, 1)?;
            secure.try_recv()?;
            hub.refresh_targets(vec![], None);
            assert!(hub.secure_needed(ATTACHMENT));
            if replacement.is_none() {
                tokio::time::advance(Duration::from_secs(6)).await;
            }
            hub.refresh_targets(vec![], replacement);
            assert!(hub.instance().is_none());
            assert!(!hub.secure_needed(ATTACHMENT));
            assert!(secure.is_closed());
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_console_number_after_logon_requires_a_new_approval() -> Result<()> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![], Some(SCREEN));
        hub.secure_grant(true);
        let mut secure = hub.attach_side(Side::Secure, SCREEN.stamp).unwrap();
        hub.receive_side(Side::Secure, report(true))?;
        let screen = hub.for_target(&listed(&hub, true)).await.unwrap();
        hub.video_epoch("0123abcd", 1);
        start(&hub, screen, 1)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Start);
        key(&hub, 1)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Input);

        // A previously signed-in desktop becomes the console in Windows session 2.
        let user = Target {
            number: 2,
            ..console_user(22, -1)
        };
        let console = ConsoleTarget {
            number: 2,
            stamp: 91,
            ..CONSOLE
        };
        hub.refresh_targets(vec![user], Some(console));
        assert!(hub.take_notes().iter().any(|line| line
            == "video sid=0123abcd epoch=1 stage=target_lost reason=console_number_changed"));
        assert!(hub.instance().is_none());
        assert!(!hub.secure_needed(ATTACHMENT));
        let mut login = hub.attach(user.stamp)?;
        hub.receive(report(true))?;
        hub.secure_grant(true);
        let desktop = hub.for_target(&listed(&hub, false)).await.unwrap();
        assert!(!hub.handover(&screen, &desktop));
        start(&hub, desktop, 1)?;
        let cmd = login.try_recv()?;
        assert_eq!(cmd.kind(), Kind::Start);
        assert!(!cmd.consented);
        Ok(())
    }

    const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";
    const OWNER: &str = "S-1-5-21-123-456-789-1000";

    async fn switched(
        input: bool,
        early_exit: Option<(u32, u64)>,
    ) -> Result<(Hub, Target, desk_net::TicketTarget)> {
        switch_with(ServiceScope::LegacyLogin(ACCOUNT.into()), input, early_exit).await
    }

    async fn switch_with(
        scope: ServiceScope,
        input: bool,
        early_exit: Option<(u32, u64)>,
    ) -> Result<(Hub, Target, desk_net::TicketTarget)> {
        let hub = Hub::default();
        hub.signal(Some(DeviceState::Active));
        hub.service_mode(Some(ServiceMode {
            owner: OWNER.into(),
            scope,
        }));
        hub.refresh_targets(vec![], Some(SCREEN));
        let mut grant = desk_net::TicketTarget {
            user_id: ACCOUNT.into(),
            session_id: "before".into(),
            issued_at_ms: 100,
            desktop_id: listed(&hub, true),
            secure_desktop: true,
        };
        hub.verified_grant(&grant);
        let mut secure = hub.attach_side(Side::Secure, SCREEN.stamp)?;
        hub.receive_side(Side::Secure, report(true))?;
        let screen = hub.for_target(&grant.desktop_id).await.unwrap();
        start(&hub, screen, 1)?;
        assert_eq!(secure.try_recv()?.kind(), Kind::Start);
        if input {
            key(&hub, 1)?;
            assert_eq!(secure.try_recv()?.kind(), Kind::Input);
        }
        hub.receive_side(Side::Secure, report(false))?;
        hub.command(Command::Pause)?;
        if early_exit.is_some() {
            hub.0.lock().unwrap().secure_exit(early_exit);
            hub.command(Command::Stop)?;
        } else {
            hub.detach_side(Side::Secure);
        }
        let user = Target {
            number: 2,
            ..console_user(22, -1)
        };
        hub.refresh_targets(
            vec![user],
            Some(ConsoleTarget {
                number: 2,
                stamp: 91,
                ..CONSOLE
            }),
        );
        hub.command(Command::Stop)?;
        grant.desktop_id = listed(&hub, false);
        grant.session_id = "after".into();
        grant.issued_at_ms += 1000;
        Ok((hub, user, grant))
    }

    async fn new_start(
        hub: &Hub,
        user: Target,
        grant: &desk_net::TicketTarget,
        sid: &str,
    ) -> Result<(bool, mpsc::Receiver<Packet>)> {
        let mut login = hub.attach_peer(Side::Login, user.stamp, Some(sid.into()))?;
        hub.receive(report(true))?;
        hub.verified_grant(grant);
        let desktop = hub.for_target(&listed(hub, false)).await.unwrap();
        start(hub, desktop, 1)?;
        let cmd = login.try_recv()?;
        assert_eq!(cmd.kind(), Kind::Start);
        Ok((cmd.consented, login))
    }

    #[tokio::test(start_paused = true)]
    async fn service_unattended_revalidates_new_grant_for_the_same_owner() -> Result<()> {
        for case in [
            "ok",
            "early",
            "sid",
            "controller",
            "grant",
            "stale",
            "expired",
            "revoked",
        ] {
            let early = (case == "early").then_some((2, 91));
            let (hub, user, mut grant) =
                switch_with(ServiceScope::ServerPolicy, true, early).await?;
            let mut sid = OWNER;
            match case {
                "sid" => sid = "S-1-5-21-1-2-3-4",
                "controller" => grant.user_id = "other".into(),
                "grant" => grant.secure_desktop = false,
                "stale" => grant.session_id = "before".into(),
                "expired" => tokio::time::advance(LOGIN_WINDOW).await,
                "revoked" => hub.service_mode(None),
                _ => (),
            }
            let (approved, login) = new_start(&hub, user, &grant, sid).await?;
            assert_eq!(approved, matches!(case, "ok" | "early"), "{case}");
            if approved {
                assert!(
                    hub.take_notes()
                        .iter()
                        .any(|s| s == "stage=handoff_approved")
                );
                hub.service_mode(None);
                assert!(login.is_closed());
                assert!(hub.instance().is_none());
            }
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn same_service_mode_controls_initial_console_access() -> Result<()> {
        for case in [
            "ok",
            "rdp",
            "no_permission",
            "no_mode",
            "wrong_owner",
            "legacy",
        ] {
            let hub = Hub::default();
            hub.signal(Some(DeviceState::Active));
            if case != "no_mode" {
                hub.service_mode(Some(ServiceMode {
                    owner: OWNER.into(),
                    scope: if case == "legacy" {
                        ServiceScope::LegacyLogin(ACCOUNT.into())
                    } else {
                        ServiceScope::ServerPolicy
                    },
                }));
            }
            let mut user = console_user(22, -1);
            if case == "rdp" {
                user.transport = "rdp";
            }
            hub.refresh_targets(vec![user], Some(CONSOLE));
            let grant = desk_net::TicketTarget {
                user_id: ACCOUNT.into(),
                session_id: "current".into(),
                issued_at_ms: 100,
                desktop_id: listed(&hub, false),
                secure_desktop: case != "no_permission",
            };
            let sid = if case == "wrong_owner" {
                "other"
            } else {
                OWNER
            };
            let (approved, _login) = new_start(&hub, user, &grant, sid).await?;
            assert_eq!(approved, case == "ok", "{case}");
        }
        Ok(())
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn service_rereads_the_unattended_setting_before_start() -> Result<()> {
        for revoked in [true, false] {
            let (hub, user, grant) = switch_with(ServiceScope::ServerPolicy, true, None).await?;
            let dir = tempfile::tempdir()?;
            let store = crate::Store(dir.path().to_owned());
            let approval = serde_json::json!({
                "use_server_policy": true, "owner": OWNER, "enrollment": "binding"
            });
            std::fs::write(
                store.0.join("unattended-v1.json"),
                serde_json::to_vec(&approval)?,
            )?;
            hub.service_store(&store, "binding".into());
            if revoked {
                crate::windows::approval::remove(&store)?;
            }
            let (ok, _login) = new_start(&hub, user, &grant, OWNER).await?;
            assert_eq!(ok, !revoked);
        }
        Ok(())
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn service_mode_dialog_and_remote_reservations_exclude_one_another() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = crate::Store(dir.path().to_owned());
        let hub = Hub::default();
        hub.service_store(&store, "test".into());
        hub.signal(Some(DeviceState::Active));
        hub.refresh_targets(vec![], Some(SCREEN));
        let configuring = store.lock("unattended.lock")?;
        hub.secure_grant(true);
        assert!(matches!(
            hub.initial_desktop(&listed(&hub, true)).await,
            Err(Reason::DeviceBusy)
        ));
        assert!(hub.secure_launch().is_none());
        drop(configuring);
        hub.secure_grant(true);
        assert!(hub.secure_launch().is_some());
        assert!(store.lock("unattended.lock").is_err());
        hub.command(Command::Stop)?;
        assert!(store.lock("unattended.lock").is_ok());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn matched_post_login_approval_is_revocable_and_single_use() -> Result<()> {
        for offline in [true, false] {
            let (hub, user, mut grant) = switched(true, None).await?;
            let (approved, login) = new_start(&hub, user, &grant, OWNER).await?;
            assert!(approved);
            assert!(
                hub.take_notes()
                    .iter()
                    .any(|line| line == "stage=handoff_approved")
            );
            if offline {
                hub.signal(None);
                hub.signal(Some(DeviceState::Active));
            } else {
                hub.service_mode(None);
                hub.service_mode(Some(ServiceMode {
                    owner: OWNER.into(),
                    scope: ServiceScope::LegacyLogin(ACCOUNT.into()),
                }));
            }
            assert!(login.is_closed());
            assert!(hub.instance().is_none());
            grant.session_id = "third".into();
            grant.issued_at_ms += 100;
            assert!(!new_start(&hub, user, &grant, OWNER).await?.0);
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn post_login_needs_fresh_grant_exact_accounts_and_console() -> Result<()> {
        for case in [
            "idle",
            "account",
            "sid",
            "session",
            "time",
            "expired",
            "revoked",
            "permission",
            "desktop",
            "new_attachment",
            "rdp",
            "multiple",
            "offline",
        ] {
            let (hub, user, mut grant) = switched(case != "idle", None).await?;
            let mut sid = OWNER;
            let console = ConsoleTarget {
                number: 2,
                stamp: 91,
                ..CONSOLE
            };
            match case {
                "idle" => (),
                "account" => grant.user_id = "other".into(),
                "sid" => sid = "S-1-5-21-123-456-789-1001",
                "session" => grant.session_id = "before".into(),
                "time" => grant.issued_at_ms = 100,
                "expired" => tokio::time::advance(LOGIN_WINDOW).await,
                "revoked" => hub.service_mode(None),
                "permission" => grant.secure_desktop = false,
                "desktop" => grant.desktop_id = "wrong".into(),
                "new_attachment" => hub.refresh_targets(
                    vec![user],
                    Some(ConsoleTarget {
                        stamp: 92,
                        ..console
                    }),
                ),
                "rdp" => hub.refresh_targets(
                    vec![Target {
                        transport: "rdp",
                        ..user
                    }],
                    Some(console),
                ),
                "multiple" => hub.refresh_targets(
                    vec![
                        user,
                        Target {
                            number: 3,
                            stamp: 44,
                            transport: "rdp",
                            ..user
                        },
                    ],
                    Some(console),
                ),
                "offline" => {
                    hub.signal(None);
                    hub.signal(Some(DeviceState::Active));
                }
                _ => unreachable!(),
            }
            assert!(!new_start(&hub, user, &grant, sid).await?.0, "{case}");
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn early_secure_exit_needs_the_same_new_attachment_at_inventory() -> Result<()> {
        for observed in [(2, 91), (2, 92), (1, 90), (3, 91)] {
            let (hub, user, grant) = switched(true, Some(observed)).await?;
            assert_eq!(
                new_start(&hub, user, &grant, OWNER).await?.0,
                observed == (2, 91)
            );
        }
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
        );
        assert!(
            hub.instance().is_none(),
            "nothing carries over to another attachment"
        );
        assert!(hub.secure_launch().is_none() && !hub.secure());
        drop((user, secure));

        // A new login in the same session number is another user's desktop.
        let (hub, user, secure, _desktop) = signed_in().await?;
        hub.refresh_targets(vec![console_user(12, i64::MAX)], Some(CONSOLE));
        assert!(hub.instance().is_none());
        assert!(hub.secure_launch().is_none());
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
        hub.refresh_targets(vec![rdp], Some(CONSOLE));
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
        hub.refresh_targets(vec![], Some(SCREEN));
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
        hub.refresh_targets(vec![], Some(SCREEN));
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
    async fn a_missing_console_keeps_only_the_paused_pipe_until_stop() -> Result<()> {
        let (hub, pipe, mut process) = reserved_pipe().await?;
        hub.receive_side(Side::Secure, report(true))?;
        let screen = hub.for_target(&listed(&hub, false)).await.unwrap();
        start(&hub, screen, 1)?;
        assert_eq!(Packet::read(&mut process, 4096).await?.kind(), Kind::Start);
        hub.refresh_targets(vec![], None);
        hub.command(Command::Pause)?;
        assert_eq!(Packet::read(&mut process, 4096).await?.kind(), Kind::Pause);
        passes(Duration::from_millis(750)).await;
        assert!(!pipe.is_finished());
        assert!(!hub.secure_needed(SecureTarget {
            number: 2,
            stamp: 91
        }));
        assert!(start(&hub, screen, 2).is_err());
        hub.command(Command::Stop)?;
        assert_eq!(Packet::read(&mut process, 4096).await?.kind(), Kind::Stop);
        closes(pipe).await?;
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_lost_console_attachment_closes_the_secure_pipe() -> Result<()> {
        let (hub, pipe, _process) = reserved_pipe().await?;
        passes(Duration::from_secs(2)).await;
        assert!(!pipe.is_finished());
        // Nothing on this machine withdraws the permission: rereading an unchanged
        // console keeps the worker the ticket asked for.
        hub.refresh_targets(
            vec![Target {
                locked: true,
                ..console_user(11, -1)
            }],
            Some(CONSOLE),
        );
        passes(Duration::from_secs(2)).await;
        assert!(!pipe.is_finished());
        // RDP took the console: the attachment the reservation was made for is gone.
        hub.refresh_targets(
            vec![Target {
                locked: true,
                ..console_user(11, -1)
            }],
            None,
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
