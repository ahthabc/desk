//! 已授权桌面的媒体、输入、授权确认及审计。平台代码只通过 Backend 接入。
mod state;

use anyhow::Result;
use desk_codec::Encoded;
use desk_net::Desktop;
use desk_proto::v1::{AgentStatus, DeviceState, InputEvent, Reason};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub enum Command {
    Start {
        epoch: u32,
        desktop: Desktop,
        username: String,
        control: bool,
        /// The signed ticket grants secure desktop access. The backend alone
        /// decides whether this epoch serves the lock screen.
        secure: bool,
    },
    Capture {
        force: bool,
        bitrate: u32,
        fps: u32,
        epoch: u32,
    },
    Input(InputEvent),
    Pause,
    Stop,
}

/// 本地 IPC 实现必须非阻塞，且在身份不符时拒绝执行任何命令。
pub trait Backend: Send + Sync {
    fn status(&self) -> AgentStatus;
    fn desktop(&self) -> Result<Desktop, Reason>;
    /// 仅在首次预留前等待已绑定的桌面报告，后续检查必须立即返回。
    fn initial_desktop(
        &self,
        target: &str,
    ) -> impl Future<Output = Result<Desktop, Reason>> + Send {
        std::future::ready(if target.is_empty() {
            self.desktop()
        } else {
            Err(Reason::LocalSessionChanged)
        })
    }
    fn instance(&self) -> Option<(u64, u64)> {
        self.desktop().ok().map(|d| (d.session, d.worker))
    }
    /// The reserved desktop's lock screen, for a session with secure desktop
    /// access. Unavailable unless the platform and the local switch both allow it.
    fn lock_screen(&self) -> Result<Desktop, Reason> {
        Err(Reason::DesktopUnavailable)
    }
    fn command(&self, cmd: Command) -> Result<()>;
    fn subscribe(&self) -> mpsc::Receiver<(u32, Encoded)>;
    fn signal(&self, _state: Option<DeviceState>) {}
    fn rejected(&self, _reason: desk_proto::v1::AuthRejectReason) {}
    fn deleted(&self) {}
    fn advertise(&self, _addr: &str) -> bool {
        true
    }
    fn acknowledged(&self, _event: &desk_proto::v1::SessionEvent, _reason: i32) {}
}
/// The desktop this session may use now, and whether it is the lock screen.
/// Only a secure grant reaches past a locked desktop.
pub(crate) fn current<B: Backend + ?Sized>(
    backend: &B,
    secure: bool,
) -> Result<(Desktop, bool), Reason> {
    match backend.desktop() {
        Err(Reason::DesktopUnavailable) if secure => backend.lock_screen().map(|d| (d, true)),
        other => other.map(|d| (d, false)),
    }
}

mod device;
mod stream;
mod wire;
pub use device::run_device;
mod controller;
pub use controller::{Controller, Update};

#[cfg(test)]
mod current_tests {
    use super::*;

    struct Fake(Result<Desktop, Reason>, Result<Desktop, Reason>);
    impl Backend for Fake {
        fn status(&self) -> AgentStatus {
            AgentStatus::default()
        }
        fn desktop(&self) -> Result<Desktop, Reason> {
            self.0
        }
        fn lock_screen(&self) -> Result<Desktop, Reason> {
            self.1
        }
        fn command(&self, _: Command) -> Result<()> {
            Ok(())
        }
        fn subscribe(&self) -> mpsc::Receiver<(u32, Encoded)> {
            mpsc::channel(1).1
        }
    }

    #[test]
    fn only_a_secure_grant_reaches_past_a_locked_desktop() {
        let d = Desktop {
            session: 1,
            worker: 2,
            width: 8,
            height: 8,
            codec: desk_proto::v1::VideoCodec::Vp9,
        };
        let reach = |b: &Fake, secure| current(b, secure).map(|(d, lock)| (d.worker, lock));
        let locked = Fake(Err(Reason::DesktopUnavailable), Ok(d));
        assert_eq!(reach(&locked, false), Err(Reason::DesktopUnavailable));
        assert_eq!(reach(&locked, true), Ok((2, true)));
        let open = Fake(Ok(d), Err(Reason::DesktopUnavailable));
        assert_eq!(reach(&open, true), Ok((2, false)));
        // Other reasons end the session rather than fall back to the lock screen.
        let gone = Fake(Err(Reason::NoActiveSession), Ok(d));
        assert_eq!(reach(&gone, true), Err(Reason::NoActiveSession));
    }
}
