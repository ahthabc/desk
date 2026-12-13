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
