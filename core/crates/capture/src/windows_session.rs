//! A session number can be reused. Track both logon and connection lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Login {
    pub number: u32,
    pub transport: &'static str,
    pub logon: i64,
    pub connected: i64,
}

impl Login {
    pub fn stamp(self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }
}

pub fn classify(
    number: u32,
    console: u32,
    active: bool,
    protocol: u16,
    ica: bool,
) -> Option<&'static str> {
    if !active || number == 0 || number == u32::MAX {
        return None;
    }
    match protocol {
        0 if number == console => Some("console"),
        2 => Some("rdp"),
        1 if ica => Some("ica"),
        _ => None,
    }
}

// WTS enumeration and the console attachment can change independently.
// Only a freshly validated, logged-in console may fill an enumeration gap.
pub fn add_console(choices: &mut Vec<(Login, bool)>, console: Option<(Login, bool)>) {
    if let Some((login, locked)) = console {
        if login.transport == "console"
            && choices
                .iter()
                .all(|(other, _)| other.number != login.number)
        {
            choices.push((login, locked));
        }
    }
}

/// WTS connection state, reduced to what the console needs. The logon screen
/// runs in a connected session without a user; a signed-in console is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WtsState {
    Active,
    Connected,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleState {
    LogonScreen,
    Locked,
    Unlocked,
}

/// The session attached to the physical console, with or without a user.
/// Only the secure desktop design (docs/superpowers/specs/
/// 2026-12-13-windows-secure-desktop-design.md, 3.5) uses the logon screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Console {
    pub number: u32,
    pub connected: i64,
    pub user: Option<(Login, bool)>,
}

impl Console {
    /// Identity of the console attachment. A logon in the same session keeps it;
    /// RDP taking the console, fast user switching or number reuse changes it.
    pub fn stamp(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        ("console-attachment", self.number, self.connected).hash(&mut h);
        h.finish()
    }

    pub fn state(&self) -> ConsoleState {
        match self.user {
            None => ConsoleState::LogonScreen,
            Some((_, true)) => ConsoleState::Locked,
            Some((_, false)) => ConsoleState::Unlocked,
        }
    }
}

pub fn console(
    number: u32,
    attached: u32,
    state: WtsState,
    connected: i64,
    user: Option<(Login, bool)>,
) -> Option<Console> {
    if number != attached || number == 0 || number == u32::MAX || state == WtsState::Other {
        return None;
    }
    if user.is_some_and(|(login, _)| login.number != number) {
        return None;
    }
    Some(Console {
        number,
        connected,
        user,
    })
}

/// DXGI failures a login worker may answer with GDI when they keep coming back: a busy,
/// removed or reset GPU after a display was reattached, and desktop duplication refused
/// outright (E_ACCESSDENIED), as on a console that has no monitor.
const STARTUP_FALLBACK: [u32; 4] = [0x887A_0022, 0x887A_0005, 0x887A_0007, 0x8007_0005];

/// Whether a login worker may start reading its own desktop with GDI after DXGI failed
/// with `hr`. `previous` is the failure before it, which the worker passes only once the
/// same one has repeated; every attempt in between rechecked that the session is unlocked
/// and that `Default` receives input. A single refusal never switches: that is how a
/// desktop in transition looks. Lost access and a disconnected session never do.
pub fn login_startup_fallback(hr: u32, previous: Option<u32>) -> bool {
    previous == Some(hr) && STARTUP_FALLBACK.contains(&hr)
}

/// What the secure worker does with the desktop that receives input now. Design 3.4.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Follow {
    /// The attached desktop still receives input.
    Stay,
    /// A user desktop. The secure worker never captures or types there.
    Leave,
    /// Another secure desktop: release everything and attach to it.
    Switch(String),
    /// The input desktop cannot be opened, or this thread's own desktop is unknown.
    Denied,
}

/// `input` is the desktop receiving input in this session, `thread` the one the secure
/// worker is attached to. It serves a desktop only while that desktop is neither
/// `Default` nor out of reach.
pub fn follow(input: Option<&str>, thread: Option<&str>) -> Follow {
    match (input, thread) {
        (Some(name), _) if name.eq_ignore_ascii_case("Default") => Follow::Leave,
        (None, _) | (Some(_), None) => Follow::Denied,
        (Some(name), Some(current)) if name.eq_ignore_ascii_case(current) => Follow::Stay,
        (Some(name), Some(_)) => Follow::Switch(name.to_owned()),
    }
}

/// One line for `desk-agent console`. Never includes the user name.
pub fn describe(console: Option<&Console>) -> String {
    let Some(c) = console else {
        return "console=none".into();
    };
    let state = match c.state() {
        ConsoleState::LogonScreen => "logon-screen",
        ConsoleState::Locked => "locked",
        ConsoleState::Unlocked => "unlocked",
    };
    let logon = c
        .user
        .map(|(l, _)| format!(" logon={}", l.logon))
        .unwrap_or_default();
    format!(
        "console={} state={state}{logon} connected={} stamp={:016x}",
        c.number,
        c.connected,
        c.stamp()
    )
}

/// One line for the logins `logins()` finds, for `desk-agent console`: the
/// desktops the Windows service would list. Never includes the user name.
pub fn describe_logins(logins: &[(Login, bool)]) -> String {
    if logins.is_empty() {
        return "logins=none".into();
    }
    logins
        .iter()
        .map(|(login, locked)| {
            format!(
                "login={} transport={} locked={locked}",
                login.number, login.transport
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleEvent {
    Attached,
    Detached,
    /// Another attachment or logon took the console. Nothing carries over.
    Replaced,
    LoggedIn,
    LoggedOut,
    Locked,
    Unlocked,
}

pub fn transition(prev: Option<&Console>, next: Option<&Console>) -> Option<ConsoleEvent> {
    use ConsoleEvent::*;
    let (a, b) = match (prev, next) {
        (None, None) => return None,
        (None, Some(_)) => return Some(Attached),
        (Some(_), None) => return Some(Detached),
        (Some(a), Some(b)) => (a, b),
    };
    if a.stamp() != b.stamp() {
        return Some(Replaced);
    }
    match (a.user, b.user) {
        (None, None) => None,
        (None, Some(_)) => Some(LoggedIn),
        (Some(_), None) => Some(LoggedOut),
        (Some((x, _)), Some((y, _))) if x.stamp() != y.stamp() => Some(Replaced),
        (Some((_, false)), Some((_, true))) => Some(Locked),
        (Some((_, true)), Some((_, false))) => Some(Unlocked),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recheck_console_when_wts_enumeration_lags_after_rdp_disconnect() {
        let console = Login {
            number: 3,
            transport: "console",
            logon: 10,
            connected: 20,
        };
        let rdp = Login {
            number: 6,
            transport: "rdp",
            ..console
        };
        let mut choices = vec![(rdp, false)];
        add_console(&mut choices, Some((console, true)));
        assert_eq!(choices, vec![(rdp, false), (console, true)]);
        add_console(&mut choices, Some((console, false)));
        assert_eq!(choices.len(), 2);
        let mut empty = vec![];
        add_console(&mut empty, None);
        add_console(&mut empty, Some((rdp, false)));
        assert!(empty.is_empty());
    }

    #[test]
    fn protocol_beats_station_name_and_console_is_strict() {
        assert_eq!(classify(4, 1, true, 2, false), Some("rdp")); // also Hyper-V enhanced
        assert_eq!(classify(4, 1, true, 1, true), Some("ica"));
        assert_eq!(classify(1, 1, true, 0, false), Some("console"));
        assert_eq!(classify(4, 1, true, 0, false), None);
        assert_eq!(classify(4, 1, true, 9, false), None);
        for sid in [0, u32::MAX] {
            assert_eq!(classify(sid, sid, true, 2, false), None);
        }
        for proto in [0, 1, 2] {
            assert_eq!(classify(1, 1, false, proto, true), None);
        }
    }
    fn user(number: u32, logon: i64) -> Login {
        Login {
            number,
            transport: "console",
            logon,
            connected: 20,
        }
    }

    #[test]
    fn console_needs_the_attached_session_and_a_usable_state() {
        use WtsState::*;
        let c = console(1, 1, Connected, 20, None).unwrap();
        assert_eq!(c.state(), ConsoleState::LogonScreen);
        assert!(console(1, 1, Active, 20, None).is_some());
        // Disconnected or another session than the one attached to the console.
        assert!(console(1, 1, Other, 20, None).is_none());
        assert!(console(2, 1, Connected, 20, None).is_none());
        for sid in [0, u32::MAX] {
            assert!(console(sid, sid, Connected, 20, None).is_none());
        }
        let locked = console(1, 1, Active, 20, Some((user(1, 10), true))).unwrap();
        assert_eq!(locked.state(), ConsoleState::Locked);
        let open = console(1, 1, Active, 20, Some((user(1, 10), false))).unwrap();
        assert_eq!(open.state(), ConsoleState::Unlocked);
        // A user record from another session is never attached to the console.
        assert!(console(1, 1, Active, 20, Some((user(4, 10), false))).is_none());
    }

    #[test]
    fn console_stamp_tracks_attachment_not_the_signed_in_user() {
        use WtsState::*;
        let logon = console(1, 1, Connected, 20, None).unwrap();
        let signed_in = console(1, 1, Active, 20, Some((user(1, 10), false))).unwrap();
        assert_eq!(logon.stamp(), signed_in.stamp());
        // Reattach after RDP or fast user switching, or a reused session number.
        assert_ne!(
            logon.stamp(),
            console(1, 1, Connected, 21, None).unwrap().stamp()
        );
        assert_ne!(
            logon.stamp(),
            console(2, 2, Connected, 20, None).unwrap().stamp()
        );
        // Never collides with the user target of the same session.
        assert_ne!(signed_in.stamp(), user(1, 10).stamp());
    }

    #[test]
    fn logins_are_listed_without_names_and_none_is_said() {
        let rdp = Login {
            number: 2,
            transport: "rdp",
            logon: 10,
            connected: 20,
        };
        assert_eq!(describe_logins(&[]), "logins=none");
        assert_eq!(
            describe_logins(&[(rdp, false), (user(3, 11), true)]),
            "login=2 transport=rdp locked=false login=3 transport=console locked=true"
        );
    }

    #[test]
    fn console_transitions_cover_login_lock_logout_and_replacement() {
        use ConsoleEvent::*;
        use WtsState::*;
        let logon = console(1, 1, Connected, 20, None);
        let open = console(1, 1, Active, 20, Some((user(1, 10), false)));
        let locked = console(1, 1, Active, 20, Some((user(1, 10), true)));
        let relogin = console(1, 1, Active, 20, Some((user(1, 30), false)));
        let rdp_back = console(1, 1, Connected, 25, None);
        let t = |a: &Option<Console>, b: &Option<Console>| transition(a.as_ref(), b.as_ref());
        assert_eq!(t(&logon, &logon), None);
        assert_eq!(t(&logon, &open), Some(LoggedIn));
        assert_eq!(t(&open, &locked), Some(Locked));
        assert_eq!(t(&locked, &open), Some(Unlocked));
        assert_eq!(t(&open, &logon), Some(LoggedOut));
        assert_eq!(t(&locked, &logon), Some(LoggedOut));
        // Same attachment, a different logon: the old user's grant must not carry over.
        assert_eq!(t(&open, &relogin), Some(Replaced));
        assert_eq!(t(&open, &rdp_back), Some(Replaced));
        assert_eq!(t(&open, &None), Some(Detached));
        assert_eq!(t(&None, &logon), Some(Attached));
        assert_eq!(t(&None, &None), None);
    }

    #[test]
    fn diagnostic_line_shows_state_and_attachment_but_no_user_name() {
        use WtsState::*;
        assert_eq!(describe(None), "console=none");
        let logon = console(1, 1, Connected, 20, None).unwrap();
        assert_eq!(
            describe(Some(&logon)),
            format!(
                "console=1 state=logon-screen connected=20 stamp={:016x}",
                logon.stamp()
            )
        );
        let locked = console(1, 1, Active, 20, Some((user(1, 10), true))).unwrap();
        assert!(describe(Some(&locked)).contains("state=locked logon=10"));
        let open = console(1, 1, Active, 20, Some((user(1, 10), false))).unwrap();
        assert!(describe(Some(&open)).contains("state=unlocked logon=10"));
    }

    #[test]
    fn secure_worker_leaves_the_user_desktop_and_follows_only_secure_ones() {
        use Follow::*;
        // Whatever the worker is attached to, a user desktop is never served.
        for thread in [
            None,
            Some("Winlogon"),
            Some("Default"),
            Some("Screen-saver"),
        ] {
            assert_eq!(follow(Some("Default"), thread), Leave);
            assert_eq!(follow(Some("default"), thread), Leave);
            // Nor is a desktop Windows does not let it open.
            assert_eq!(follow(None, thread), Denied);
        }
        assert_eq!(follow(Some("Winlogon"), None), Denied);
        assert_eq!(follow(Some("Winlogon"), Some("Winlogon")), Stay);
        assert_eq!(follow(Some("Winlogon"), Some("winlogon")), Stay);
        // Logon, lock and UAC all share `Winlogon`. A screen saver is another desktop
        // with the same rule: release, attach, and wait for a new desktop epoch.
        assert_eq!(
            follow(Some("Screen-saver"), Some("Winlogon")),
            Switch("Screen-saver".into())
        );
        assert_eq!(
            follow(Some("Winlogon"), Some("Screen-saver")),
            Switch("Winlogon".into())
        );
    }

    #[test]
    fn a_login_worker_starts_with_gdi_only_when_the_same_startup_failure_repeats() {
        // A busy, removed or reset GPU, and desktop duplication refused outright.
        for hr in [0x887A_0022, 0x887A_0005, 0x887A_0007, 0x8007_0005] {
            assert!(login_startup_fallback(hr, Some(hr)));
            // The first failure never switches, nor does one that follows another.
            assert!(!login_startup_fallback(hr, None));
            assert!(!login_startup_fallback(hr, Some(hr ^ 1)));
        }
        // Lost access, a disconnected session, a wrong call or a denied resource end the
        // attempt however often they repeat.
        for hr in [0x887A_0026, 0x887A_0028, 0x887A_0001, 0x887A_002B] {
            assert!(!login_startup_fallback(hr, Some(hr)));
        }
    }

    #[test]
    fn reconnect_and_relogin_invalidate_the_session_even_if_number_is_reused() {
        let a = Login {
            number: 4,
            transport: "rdp",
            logon: 3,
            connected: 4,
        };
        assert_ne!(a.stamp(), Login { connected: 5, ..a }.stamp());
        assert_ne!(a.stamp(), Login { logon: 6, ..a }.stamp());
    }
}
