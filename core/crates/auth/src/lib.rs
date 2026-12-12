//! 设备密钥与票据校验。设计 4.1 节和 4.5 节。

mod device_key;
mod ticket;

pub use device_key::{DeviceKey, SIGNAL_AUTH_CONTEXT};
pub use ticket::{
    CLOCK_SKEW_MS, REPLAY_RETENTION_MS, TICKET_SIGN_CONTEXT, TicketAcceptanceError, TicketError,
    TicketVerifier, TrustedKey,
};
