//! 设备密钥、票据校验与通道身份。设计 4.1、4.5 和 4.6 节。

mod device_key;
mod ticket;

pub use device_key::{DeviceKey, SIGNAL_AUTH_CONTEXT, TlsIdentityError, ed25519_public_key};
pub use ticket::{
    CLOCK_SKEW_MS, REPLAY_RETENTION_MS, TICKET_SIGN_CONTEXT, TicketAcceptanceError, TicketError,
    TicketVerifier, TrustedKey,
};
