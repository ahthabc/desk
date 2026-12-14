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

/// Only the activation path may pass true.
pub fn status(prompt: bool) -> AgentStatus {
    platform::check(prompt).1
}

pub fn active_session() -> Result<u64> {
    let (id, status) = platform::check(false);
    ensure!(
        status.desktop_available,
        "desktop unavailable: {:?}",
        status.unavailable_reason()
    );
    id.context("no active session")
}

fn pixel_bytes(w: u32, h: u32) -> Result<usize> {
    ensure!(
        w > 0 && h > 0 && (w as u64) * (h as u64) <= 64 * 1024 * 1024,
        "invalid display dimensions"
    );
    Ok((w * h * 4) as usize)
}

pub struct Capture {
    source: platform::Source,
    frames: guard::Frames,
}
impl Capture {
    pub fn new() -> Result<Self> {
        let session = active_session()?;
        let source = platform::Source::new()?;
        Ok(Self {
            source,
            frames: guard::Frames::new(session),
        })
    }
    pub fn capture(&mut self, force: bool) -> Result<Option<Pixels>> {
        self.frames
            .capture(force, || active_session().ok(), || self.source.read(force))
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
pub use platform::{current_login, login, logins, output_changed, session_state};
#[cfg(windows)]
pub use windows_session::{Console, ConsoleEvent, ConsoleState, Login, describe, transition};
