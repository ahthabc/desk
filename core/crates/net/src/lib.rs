//! 设备和主控的安全通道。先用 [signal::Signal] 认证，再用 [Device::accept]
//! 或 [Network::connect] 建立 [Link]。使用示例见 examples/peer.rs。

pub mod quic;
mod reservation;
mod session;
pub mod signal;
mod socket;

pub use reservation::Desktop;
pub use session::{Device, HandshakeNotice, Link, Offer, TicketTarget};
pub use socket::Network;
