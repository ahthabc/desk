//! 只有设备事件循环持有 &mut Reservations。验票、桌面检查和占位之间没有 await。
use desk_auth::{TicketAcceptanceError, TicketVerifier};
use desk_proto::v1::{HelloAck, Reason, SessionTicket, SignedTicket, VideoCodec};
use tokio::time::{Duration, Instant};

/// worker 是实例代次，不能用可复用的系统进程号代替。
#[derive(Debug, Clone, Copy)]
pub struct Desktop {
    pub session: u64,
    pub worker: u64,
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
}

impl Desktop {
    fn validate(self) -> Result<Self, Reason> {
        if self.width == 0 || self.height == 0 || self.codec == VideoCodec::Unspecified {
            return Err(Reason::DesktopUnavailable);
        }
        Ok(self)
    }

    fn same_instance(self, other: Self) -> bool {
        self.session == other.session && self.worker == other.worker
    }
}

fn after_reservation(reason: Reason) -> Reason {
    match reason {
        Reason::NoActiveSession => Reason::LocalSessionChanged,
        other => other,
    }
}

struct Slot {
    ticket: SessionTicket,
    desktop: Desktop,
    deadline: Option<Instant>,
}

struct Ended {
    slot: Slot,
    reason: Reason,
    until: Instant,
}

pub(crate) struct Reservations {
    pub verifier: TicketVerifier,
    current: Option<Slot>,
    recent: Vec<Ended>,
}

impl Reservations {
    pub fn new(verifier: TicketVerifier) -> Self {
        Self {
            verifier,
            current: None,
            recent: Vec::new(),
        }
    }

    pub fn reserve(
        &mut self,
        signed: &SignedTicket,
        now_ms: i64,
        desktop: Result<Desktop, Reason>,
    ) -> Result<(SessionTicket, Instant), Reason> {
        let now = Instant::now();
        self.recent.retain(|e| e.until > now);
        if self
            .current
            .as_ref()
            .and_then(|s| s.deadline)
            .is_some_and(|d| d <= now)
        {
            self.end(Reason::ConnectFailed);
        }
        let deadline = now + Duration::from_secs(30);
        let ticket = self
            .verifier
            .accept_if(signed, now_ms, |t| {
                if self.current.is_some() {
                    return Err(Reason::DeviceBusy);
                }
                let desktop = if !t.reconnect_of.is_empty() {
                    let old = self
                        .recent
                        .iter()
                        .find(|e| {
                            e.slot.ticket.session_id == t.reconnect_of
                                && e.slot.ticket.user_id == t.user_id
                                && e.slot.ticket.desktop_id == t.desktop_id
                        })
                        .ok_or(Reason::ReconnectRefused)?;
                    if old.reason != Reason::ChannelLost {
                        return Err(old.reason);
                    }
                    let desktop = desktop.map_err(after_reservation)?.validate()?;
                    if !old.slot.desktop.same_instance(desktop) {
                        return Err(Reason::LocalSessionChanged);
                    }
                    desktop
                } else {
                    desktop?.validate()?
                };
                self.current = Some(Slot {
                    ticket: t.clone(),
                    desktop,
                    deadline: Some(deadline),
                });
                Ok(())
            })
            .map_err(|e| match e {
                TicketAcceptanceError::Reservation(reason) => reason,
                TicketAcceptanceError::Ticket(_) => Reason::TicketInvalid,
            })?;
        Ok((ticket, deadline))
    }

    pub fn hello(&mut self, desktop: Result<Desktop, Reason>) -> Result<HelloAck, Reason> {
        let slot = self.current.as_mut().ok_or(Reason::ConnectFailed)?;
        let deadline = slot.deadline.ok_or(Reason::DeviceBusy)?;
        let result = desktop.map_err(after_reservation).and_then(|d| {
            if Instant::now() >= deadline {
                return Err(Reason::ConnectFailed);
            }
            if !slot.desktop.same_instance(d) {
                return Err(Reason::LocalSessionChanged);
            }
            d.validate()?;
            slot.deadline = None;
            Ok(HelloAck {
                ok: true,
                permission: slot.ticket.permission,
                codec: d.codec as i32,
                width: d.width,
                height: d.height,
                desktop_epoch: 1,
                ..Default::default()
            })
        });
        if let Err(reason) = result {
            self.end(reason);
        }
        result
    }

    pub fn end(&mut self, reason: Reason) {
        if let Some(slot) = self.current.take() {
            self.recent.push(Ended {
                slot,
                reason,
                until: Instant::now() + Duration::from_secs(60),
            });
        }
    }
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use desk_auth::{TICKET_SIGN_CONTEXT, TrustedKey};
    use desk_proto::prost::Message;
    use ed25519_dalek::{Signer, SigningKey};

    pub(crate) fn ticket(id: u8, user: &str, previous: &str) -> SignedTicket {
        let ticket = SessionTicket {
            ticket_id: vec![id; 16],
            key_id: "k".into(),
            session_id: id.to_string(),
            user_id: user.into(),
            device_id: "d".into(),
            controller_pubkey: vec![2; 32],
            permission: 1,
            issued_at_ms: 1,
            expires_at_ms: 60001,
            reconnect_of: previous.into(),
            ..Default::default()
        }
        .encode_to_vec();
        let signature = SigningKey::from_bytes(&[1; 32])
            .sign(&[TICKET_SIGN_CONTEXT, &ticket].concat())
            .to_bytes()
            .to_vec();
        SignedTicket { ticket, signature }
    }
    pub(crate) fn reservations() -> Reservations {
        let mut verifier = TicketVerifier::new(
            "d",
            vec![TrustedKey {
                key_id: "k".into(),
                key: SigningKey::from_bytes(&[1; 32]).verifying_key(),
            }],
        );
        verifier.set_boot_baseline_once(1);
        Reservations::new(verifier)
    }
    pub(crate) fn desk(worker: u64) -> Desktop {
        Desktop {
            session: 1,
            worker,
            codec: VideoCodec::H264,
            width: 800,
            height: 600,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_releases_slot_but_never_ticket() {
        let mut r = reservations();
        let a = ticket(1, "u", "");
        let b = ticket(2, "u", "");
        assert_eq!(
            r.reserve(&a, 1, Err(Reason::NoActiveSession)).unwrap_err(),
            Reason::NoActiveSession
        );
        r.reserve(&a, 1, Ok(desk(1))).unwrap();
        assert_eq!(
            r.reserve(&b, 1, Ok(desk(1))).unwrap_err(),
            Reason::DeviceBusy
        );
        tokio::time::advance(Duration::from_secs(30)).await;
        assert_eq!(r.hello(Ok(desk(1))).unwrap_err(), Reason::ConnectFailed);
        assert_eq!(
            r.reserve(&a, 80000, Ok(desk(1))).unwrap_err(),
            Reason::TicketInvalid
        );
        r.reserve(&b, 80000, Ok(desk(1))).unwrap();
        assert_eq!(
            r.hello(Ok(desk(2))).unwrap_err(),
            Reason::LocalSessionChanged
        );
        r.reserve(&ticket(3, "u", ""), 80000, Ok(desk(2))).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn reconnect_requires_same_identity_worker_and_recent_channel_loss() {
        let mut r = reservations();
        r.reserve(&ticket(1, "u", ""), 1, Ok(desk(1))).unwrap();
        assert_eq!(r.hello(Ok(desk(1))).unwrap().permission, 1);
        assert_eq!(
            r.reserve(&ticket(2, "u", ""), 1, Ok(desk(1))).unwrap_err(),
            Reason::DeviceBusy
        );
        r.end(Reason::ChannelLost);
        assert_eq!(
            r.reserve(&ticket(3, "v", "1"), 1, Ok(desk(1))).unwrap_err(),
            Reason::ReconnectRefused
        );
        let b = ticket(2, "u", "1");
        assert_eq!(
            r.reserve(&b, 1, Ok(desk(2))).unwrap_err(),
            Reason::LocalSessionChanged
        );
        r.reserve(&b, 1, Ok(desk(1))).unwrap();
        r.hello(Ok(desk(1))).unwrap();
        r.end(Reason::Revoked);
        let c = ticket(3, "u", "2");
        assert_eq!(r.reserve(&c, 1, Ok(desk(1))).unwrap_err(), Reason::Revoked);
        tokio::time::advance(Duration::from_secs(61)).await;
        assert_eq!(
            r.reserve(&c, 61001, Ok(desk(1))).unwrap_err(),
            Reason::ReconnectRefused
        );
    }

    #[tokio::test]
    async fn unavailable_geometry_does_not_consume_ticket() {
        let mut r = reservations();
        let a = ticket(1, "u", "");
        let mut invalid = desk(1);
        invalid.width = 0;
        assert_eq!(
            r.reserve(&a, 1, Ok(invalid)).unwrap_err(),
            Reason::DesktopUnavailable
        );
        r.reserve(&a, 1, Ok(desk(1))).unwrap();
        let mut changed = desk(1);
        changed.session += 1;
        assert_eq!(
            r.hello(Ok(changed)).unwrap_err(),
            Reason::LocalSessionChanged
        );
        assert_eq!(
            r.reserve(&ticket(2, "u", "1"), 1, Ok(changed)).unwrap_err(),
            Reason::LocalSessionChanged
        );
    }

    #[tokio::test]
    async fn logout_after_reservation_is_a_session_change() {
        let mut slots = reservations();
        slots
            .reserve(&ticket(1, "user", ""), 1, Ok(desk(1)))
            .unwrap();
        assert_eq!(
            slots.hello(Err(Reason::NoActiveSession)).unwrap_err(),
            Reason::LocalSessionChanged
        );
        assert_eq!(
            slots
                .reserve(&ticket(2, "user", "1"), 2, Err(Reason::NoActiveSession))
                .unwrap_err(),
            Reason::LocalSessionChanged
        );
    }
}
