use desk_codec::Pixels;
#[derive(Default)]
pub(crate) struct Frames {
    session: u64,
    previous: Option<Pixels>,
}
impl Frames {
    pub fn new(session: u64) -> Self {
        Self {
            session,
            previous: None,
        }
    }
    pub fn capture(
        &mut self,
        force: bool,
        mut probe: impl FnMut() -> Option<u64>,
        read: impl FnOnce() -> anyhow::Result<Option<Pixels>>,
    ) -> anyhow::Result<Option<Pixels>> {
        anyhow::ensure!(probe() == Some(self.session), "desktop unavailable");
        let pixels = read()?;
        if probe() != Some(self.session) {
            self.previous = None;
            anyhow::bail!("desktop changed during capture");
        }
        // DXGI reports no update for unchanged frames. Reuse only a previous
        // complete image captured in this session, and only on a forced refresh.
        let Some(frame) = pixels else {
            return Ok(if force { self.previous.clone() } else { None });
        };
        if self.previous.as_ref() == Some(&frame) {
            return Ok(force.then_some(frame));
        }
        self.previous = Some(frame.clone());
        Ok(Some(frame))
    }
}

#[cfg(test)]
mod access_tests {
    use super::*;
    use desk_proto::v1::{MacosPermissionStatus, Reason};
    #[test]
    fn only_a_known_lock_with_both_permissions_offers_the_lock_screen() {
        let ready = probe(Some(9), Some(true), Some((true, true)));
        assert!(!ready.desktop_available && ready.macos_lock_screen_ready);
        assert_eq!(ready.unavailable_reason(), Reason::DesktopUnavailable);
        for (session, locked, permissions) in [
            (Some(9), None, Some((true, true))),
            (Some(9), Some(false), Some((true, true))),
            (Some(9), Some(true), Some((true, false))),
            (Some(9), Some(true), Some((false, true))),
            (None, Some(true), Some((true, true))),
            // Linux reports no permissions and has no lock screen access.
            (Some(9), Some(true), None),
        ] {
            assert!(!probe(session, locked, permissions).macos_lock_screen_ready);
        }
    }
    #[test]
    fn unknown_lock_and_denied_permissions_never_enable_a_desktop() {
        let a = probe(Some(9), None, None);
        assert!(!a.desktop_available);
        assert_eq!(a.unavailable_reason(), Reason::DesktopUnavailable);
        let a = probe(Some(9), Some(false), Some((true, false)));
        assert!(!a.desktop_available);
        assert_eq!(a.unavailable_reason(), Reason::PermissionNotGranted);
        assert_eq!(a.macos_screen_recording(), MacosPermissionStatus::Granted);
        assert_eq!(a.macos_accessibility(), MacosPermissionStatus::Denied);
        assert_eq!(
            probe(None, Some(false), None).unavailable_reason(),
            Reason::NoActiveSession
        );
        assert!(probe(Some(9), Some(false), None).desktop_available);
    }
}

pub(crate) fn probe(
    session: Option<u64>,
    locked: Option<bool>,
    permissions: Option<(bool, bool)>,
) -> desk_proto::v1::AgentStatus {
    use desk_proto::v1::{AgentStatus, MacosPermissionStatus as P, Reason};
    let mut result = AgentStatus::default();
    let denied = if let Some((screen, ax)) = permissions {
        let field = |ok| {
            if ok {
                P::Granted as i32
            } else {
                P::Denied as i32
            }
        };
        result.macos_screen_recording = field(screen);
        result.macos_accessibility = field(ax);
        !screen || !ax
    } else {
        false
    };
    let reason = if session.is_none() {
        Reason::NoActiveSession
    } else if denied {
        Reason::PermissionNotGranted
    } else if locked != Some(false) {
        Reason::DesktopUnavailable
    } else {
        Reason::Unspecified
    };
    result.desktop_available = reason == Reason::Unspecified;
    // Only a platform that reports both permissions (macOS) can serve its lock
    // screen, and only when the lock is known rather than merely unconfirmed.
    result.macos_lock_screen_ready =
        reason == Reason::DesktopUnavailable && locked == Some(true) && permissions.is_some();
    result.unavailable_reason = reason as i32;
    result
}
#[cfg(test)]
mod capture_tests {
    use super::*;
    fn frame(width: u32, height: u32) -> Pixels {
        Pixels {
            width,
            height,
            bgra: vec![10; 8],
        }
    }
    #[test]
    fn locked_before_or_during_read_never_returns_an_image() {
        let mut frames = Frames {
            session: 7,
            ..Default::default()
        };
        let mut attempts = 0;
        let denied = frames.capture(
            true,
            || None,
            || {
                attempts += 1;
                Ok(Some(frame(1, 2)))
            },
        );
        assert!(denied.is_err());
        assert_eq!(attempts, 0);
        for after in [None, Some(8)] {
            let mut checks = [Some(7), after].into_iter();
            let result = frames.capture(true, || checks.next().unwrap(), || Ok(Some(frame(1, 2))));
            assert!(result.is_err());
            assert_eq!(frames.capture(true, || Some(7), || Ok(None)).unwrap(), None);
        }
    }
    #[test]
    fn changes_in_geometry_and_forced_refreshes_are_not_suppressed() {
        let mut frames = Frames {
            session: 7,
            ..Default::default()
        };
        let mut read = |force, frame| frames.capture(force, || Some(7), || Ok(frame)).unwrap();
        assert_eq!(read(false, Some(frame(1, 2))), Some(frame(1, 2)));
        assert_eq!(read(false, Some(frame(1, 2))), None);
        assert_eq!(read(false, Some(frame(2, 1))), Some(frame(2, 1)));
        assert_eq!(read(true, None), Some(frame(2, 1)));
        assert_eq!(read(true, Some(frame(2, 1))), Some(frame(2, 1)));
    }
}
