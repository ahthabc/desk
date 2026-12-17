//! 已授权桌面的媒体、输入、授权确认及审计。平台代码只通过 Backend 接入。
mod state;

use anyhow::Result;
use desk_codec::Encoded;
use desk_net::Desktop;
use desk_proto::v1::{AgentStatus, DeviceState, InputEvent, Reason, SessionEventType};
use tokio::{sync::mpsc, time::Instant};

/// Diagnostic correlation only. Never copy arbitrary peer-supplied text into logs.
pub(crate) fn video_sid(id: &str) -> &str {
    if id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
        &id[..8]
    } else {
        "unknown"
    }
}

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

/// What the platform backend observed in a running session, for the server's audit
/// (secure desktop design 7). The session loop numbers and reports it like a lifecycle
/// event. `at` is on the session loop's clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub kind: SessionEventType,
    /// The name of the secure desktop, or the user name of a logon on the console.
    pub detail: String,
    pub at: Instant,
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
    fn verified_grant(&self, _target: &desk_net::TicketTarget) {}
    /// Windows moves a paused session between the console's login worker and its secure
    /// worker. The session loop resumes on the next desktop only when this accepts the move.
    fn handover(&self, _previous: &Desktop, _next: &Desktop) -> bool {
        false
    }
    /// The session is bound to a Windows secure desktop: logon, lock or UAC.
    fn secure(&self) -> bool {
        false
    }
    /// What the backend observed in the session since the last call, oldest first:
    /// secure desktops entered and left, and logons on the console (design 7).
    fn facts(&self) -> Vec<Fact> {
        Vec::new()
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
    /// What a session went through and no screen could show. The Windows service writes
    /// it to the notes an administrator reads with `desk-agent log`: the first characters
    /// of the session's id, a duration and a reason, never a name or an address.
    fn noted(&self, _text: String) {}
    /// The notes for a reader on the server, oldest first: what `desk-agent log` prints.
    /// The server asks only a device whose status says `supports_service_log`.
    fn log(&self) -> Vec<String> {
        Vec::new()
    }
    /// Correlate local capture observations with this epoch's transport logs.
    fn video_epoch(&self, _tag: &str, _epoch: u32) {}
}
mod device;
mod stream;
mod wire;
pub use device::run_device;
mod controller;
pub use controller::{Controller, Update};
