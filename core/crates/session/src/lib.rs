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
    /// The verified ticket names a desktop and carries, or does not carry, the Windows
    /// secure desktop permission. Sent once before each reservation (design 4.4).
    fn secure_grant(&self, _granted: bool) {}
    /// Windows moves a paused session between the console's login worker and its secure
    /// worker. The session loop resumes on the next desktop only when this accepts the move.
    fn handover(&self, _previous: &Desktop, _next: &Desktop) -> bool {
        false
    }
    /// The session is bound to a Windows secure desktop: logon, lock or UAC.
    fn secure(&self) -> bool {
        false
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
mod device;
mod stream;
mod wire;
pub use device::run_device;
mod controller;
pub use controller::{Controller, Update};
