//! 设备密钥与票据校验。设计 4.1 节和 4.5 节。

mod ticket;

pub use ticket::{
    CLOCK_SKEW_MS, REPLAY_RETENTION_MS, TICKET_SIGN_CONTEXT, TicketAcceptanceError, TicketError,
    TicketVerifier, TrustedKey,
};
