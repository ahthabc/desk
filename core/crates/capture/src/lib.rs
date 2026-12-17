//! Activation, ticket authorization and desktop epochs belong to the worker.
//! Check local access again on both sides of every native capture.
use anyhow::{Context, Result, ensure};
use desk_codec::Pixels;
use desk_proto::v1::AgentStatus;
#[cfg(unix)]
use desk_proto::v1::Reason;

mod guard;
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(windows, path = "windows.rs")]
mod platform;

#[cfg(unix)]
pub use platform::peer_session;
#[cfg(target_os = "macos")]
pub use platform::{accessibility_granted_late, permissions};
pub use platform::{dimensions, session_id};

#[cfg(unix)]
fn unsupported() -> AgentStatus {
    AgentStatus {
        unavailable_reason: Reason::UnsupportedEnvironment as _,
        ..Default::default()
    }
}

/// The desktop a worker may touch. A login worker stays inside its own session. The secure
/// worker follows the console's input desktop wherever it is not `Default`, on one thread
/// that owns no window. Secure desktop design 3.1 and 3.4.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    Login,
    Secure,
}

/// Only the activation path may pass true.
pub fn status(scope: Scope, prompt: bool) -> AgentStatus {
    platform::check(scope, prompt).1
}

pub fn active_session(scope: Scope) -> Result<u64> {
    let (id, status) = platform::check(scope, false);
    ensure!(
        status.desktop_available,
        "desktop unavailable: {:?}",
        status.unavailable_reason()
    );
    id.context(if scope == Scope::Secure {
        "no secure desktop"
    } else {
        "no active session"
    })
}

fn pixel_bytes(w: u32, h: u32) -> Result<usize> {
    ensure!(
        w > 0 && h > 0 && (w as u64) * (h as u64) <= 64 * 1024 * 1024,
        "invalid display dimensions"
    );
    Ok((w * h * 4) as usize)
}

pub struct Capture {
    scope: Scope,
    source: platform::Source,
    frames: guard::Frames,
}
impl Capture {
    pub fn new(scope: Scope) -> Result<Self> {
        Self::open(scope, None)
    }

    /// A new attempt in the same desktop epoch. The caller may supply a
    /// previous driver error once its initial retry budget has been spent.
    #[cfg(windows)]
    pub fn retry_init(scope: Scope, previous_hr: Option<u32>) -> Result<Self> {
        Self::open(scope, previous_hr)
    }

    fn open(scope: Scope, _previous_hr: Option<u32>) -> Result<Self> {
        let session = active_session(scope)?;
        // Only Windows has a secure desktop; the check above refused the scope elsewhere.
        #[cfg(windows)]
        let source = platform::Source::for_scope(scope, _previous_hr)?;
        #[cfg(not(windows))]
        let source = platform::Source::new()?;
        Ok(Self {
            scope,
            source,
            frames: guard::Frames::new(session),
        })
    }
    pub fn capture(&mut self, force: bool) -> Result<Option<Pixels>> {
        self.frames.capture(
            force,
            || active_session(self.scope).ok(),
            || self.source.read(force),
        )
    }
}
#[cfg(any(target_os = "linux", windows, test))]
mod cursor;
#[cfg(any(target_os = "linux", test))]
mod environment;
#[cfg(target_os = "linux")]
mod logind;
#[cfg(target_os = "linux")]
pub use platform::primary;

#[cfg(any(test, windows))]
mod windows_session;
#[cfg(windows)]
pub use platform::console_session;
#[cfg(windows)]
pub use platform::{
    DesktopProbe, attach_secure, attached_secure, capture_denied, capture_hresult, current_login,
    desktop_probe, filetime, follow_secure, login, logins, logon_user, output_changed,
    session_state,
};
#[cfg(windows)]
pub use windows_session::{
    Console, ConsoleEvent, ConsoleState, Follow, Login, describe, describe_logins, transition,
};
