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
pub use platform::{accessibility_granted_late, lock_screen_now, permissions};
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

/// What a capture or input handle may operate. A handle never crosses from one
/// to the other: locking or unlocking invalidates it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Access {
    /// The signed-in user's unlocked desktop.
    #[default]
    Desktop,
    /// The same user's macOS lock screen, for a ticket with secure desktop access.
    LockScreen,
}

impl Access {
    pub fn allowed(self, status: &AgentStatus) -> bool {
        match self {
            Self::Desktop => status.desktop_available,
            Self::LockScreen => status.macos_lock_screen_ready,
        }
    }
}

pub fn session_for(access: Access) -> Result<u64> {
    let (id, status) = platform::check(false);
    ensure!(
        access.allowed(&status),
        "{access:?} unavailable: {:?}",
        status.unavailable_reason()
    );
    id.context("no active session")
}

pub fn active_session() -> Result<u64> {
    session_for(Access::Desktop)
}

fn pixel_bytes(w: u32, h: u32) -> Result<usize> {
    ensure!(
        w > 0 && h > 0 && (w as u64) * (h as u64) <= 64 * 1024 * 1024,
        "invalid display dimensions"
    );
    Ok((w * h * 4) as usize)
}

pub struct Capture {
    access: Access,
    source: platform::Source,
    frames: guard::Frames,
}
impl Capture {
    pub fn new(access: Access) -> Result<Self> {
        let session = session_for(access)?;
        let source = platform::Source::new()?;
        Ok(Self {
            access,
            source,
            frames: guard::Frames::new(session),
        })
    }
    pub fn capture(&mut self, force: bool) -> Result<Option<Pixels>> {
        let access = self.access;
        self.frames.capture(
            force,
            || session_for(access).ok(),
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
pub use platform::{current_login, login, logins, output_changed, session_state};
#[cfg(windows)]
pub use windows_session::{Console, ConsoleEvent, ConsoleState, Login, describe, transition};

#[cfg(all(test, target_os = "macos"))]
mod lock_screen_probe {
    use super::*;
    use std::time::{Duration, Instant};

    /// Needs a person at the Mac and Screen Recording for the terminal:
    /// `cargo test -p desk-capture lock_screen_frame -- --ignored --nocapture`,
    /// then press Ctrl+Cmd+Q within 30 seconds. Unlock afterwards.
    #[test]
    #[ignore = "requires locking the Mac by hand"]
    fn lock_screen_frame() -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(30);
        while session_for(Access::LockScreen).is_err() {
            ensure!(
                Instant::now() < deadline,
                "the screen was not locked in time"
            );
            std::thread::sleep(Duration::from_millis(250));
        }
        // Let the lock screen finish its transition.
        std::thread::sleep(Duration::from_secs(2));
        let mut capture = Capture::new(Access::LockScreen)?;
        let pixels = capture.capture(true)?.context("no frame")?;
        let total = (pixels.width * pixels.height) as usize;
        let lit = pixels
            .bgra
            .chunks_exact(4)
            .filter(|px| px[..3].iter().any(|&v| v > 16))
            .count();
        let path = std::env::temp_dir().join("desk-lock-screen.ppm");
        let mut ppm = format!("P6\n{} {}\n255\n", pixels.width, pixels.height).into_bytes();
        for px in pixels.bgra.chunks_exact(4) {
            ppm.extend([px[2], px[1], px[0]]);
        }
        std::fs::write(&path, ppm)?;
        println!(
            "{}x{} lit={}% saved {}",
            pixels.width,
            pixels.height,
            lit * 100 / total.max(1),
            path.display()
        );
        ensure!(lit * 20 > total, "the lock screen frame is almost black");
        // The desktop handle must refuse the lock screen.
        ensure!(Capture::new(Access::Desktop).is_err());
        Ok(())
    }
}
