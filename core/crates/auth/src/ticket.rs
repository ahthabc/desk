//! 被控端对会话票据的校验。规则见设计 4.5 节。

use std::collections::HashMap;
use std::convert::Infallible;

use desk_proto::prost::Message;
use desk_proto::v1::{Permission, SessionTicket, SignedTicket};
use ed25519_dalek::{Signature, VerifyingKey};

/// 签名时拼在票据字节前面的固定前缀。必须与服务端一致。
pub const TICKET_SIGN_CONTEXT: &[u8] = b"desk-ticket-v1";

/// 校验票据时间时允许的误差。
pub const CLOCK_SKEW_MS: i64 = 30_000;

/// 防重放记录在票据过期后还要保留多久。必须大于 `CLOCK_SKEW_MS`，
/// 这样在票据仍可能被接受的整个时间段里，记录都还在。
pub const REPLAY_RETENTION_MS: i64 = 60_000;

const TICKET_ID_LEN: usize = 16;
const PUBKEY_LEN: usize = 32;
const TICKET_LIFETIME_MS: i64 = 60_000;

/// 票据被拒绝的原因。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TicketError {
    #[error("signature does not match any trusted key")]
    BadSignature,
    #[error("ticket bytes are not a valid SessionTicket")]
    Malformed,
    #[error("key_id does not match the key that signed the ticket")]
    UnknownKey,
    #[error("ticket field `{0}` is invalid")]
    BadField(&'static str),
    #[error("ticket is for another device")]
    WrongDevice,
    #[error("ticket is not valid yet")]
    NotYetValid,
    #[error("ticket is past its latest acceptance time")]
    Expired,
    #[error("boot baseline is not set")]
    NoBootBaseline,
    #[error("ticket was issued before this process started")]
    IssuedBeforeBoot,
    #[error("ticket was already used")]
    Replayed,
}

/// 校验票据或预留会话时的拒绝原因。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TicketAcceptanceError<E> {
    #[error(transparent)]
    Ticket(#[from] TicketError),
    #[error("session reservation rejected")]
    Reservation(E),
}

/// 设备入网时保存下来的票据签名公钥。
#[derive(Debug, Clone)]
pub struct TrustedKey {
    pub key_id: String,
    pub key: VerifyingKey,
}

impl TrustedKey {
    pub fn from_bytes(
        key_id: impl Into<String>,
        bytes: &[u8; 32],
    ) -> Result<Self, ed25519_dalek::SignatureError> {
        Ok(Self {
            key_id: key_id.into(),
            key: VerifyingKey::from_bytes(bytes)?,
        })
    }
}

/// 校验票据并记住已经用过的票据。一台设备一个实例。
#[derive(Debug)]
pub struct TicketVerifier {
    device_id: String,
    keys: Vec<TrustedKey>,
    boot_baseline_ms: Option<i64>,
    /// ticket_id -> 这条记录可以清理的时间。
    seen: HashMap<[u8; TICKET_ID_LEN], i64>,
    max_purge_time_ms: i64,
}

struct CheckedTicket {
    ticket: SessionTicket,
    id: [u8; TICKET_ID_LEN],
    retain_until_ms: i64,
}

impl TicketVerifier {
    pub fn new(device_id: impl Into<String>, keys: Vec<TrustedKey>) -> Self {
        Self {
            device_id: device_id.into(),
            keys,
            boot_baseline_ms: None,
            seen: HashMap::new(),
            max_purge_time_ms: 0,
        }
    }

    /// 记下首次信令认证成功时服务端在 `AuthOk` 里给出的时间。
    pub fn set_boot_baseline_once(&mut self, server_time_ms: i64) {
        self.boot_baseline_ms.get_or_insert(server_time_ms);
    }

    pub fn boot_baseline_ms(&self) -> Option<i64> {
        self.boot_baseline_ms
    }

    /// 校验票据，包含防重放检查。可以读取票据内容而不消耗它。
    /// `now_ms` 是按服务端时间校正过的当前时间。
    pub fn check(&self, signed: &SignedTicket, now_ms: i64) -> Result<SessionTicket, TicketError> {
        Ok(self.checked_ticket(signed, now_ms)?.ticket)
    }

    /// 校验票据并立即记为已使用，适用于命令行等无需预留会话的调用方。
    pub fn accept(
        &mut self,
        signed: &SignedTicket,
        now_ms: i64,
    ) -> Result<SessionTicket, TicketError> {
        match self.accept_if(signed, now_ms, |_| Ok::<(), Infallible>(())) {
            Ok(ticket) => Ok(ticket),
            Err(TicketAcceptanceError::Ticket(error)) => Err(error),
            Err(TicketAcceptanceError::Reservation(never)) => match never {},
        }
    }

    /// 校验票据后调用 `reserve`，由调用方检查桌面、重连条件和名额并预留会话。
    /// 预留成功时消耗票据。预留失败时返回调用方的拒绝原因，票据可再次尝试。
    pub fn accept_if<E>(
        &mut self,
        signed: &SignedTicket,
        now_ms: i64,
        reserve: impl FnOnce(&SessionTicket) -> Result<(), E>,
    ) -> Result<SessionTicket, TicketAcceptanceError<E>> {
        let checked = self.checked_ticket(signed, now_ms)?;
        reserve(&checked.ticket).map_err(TicketAcceptanceError::Reservation)?;

        self.purge(now_ms);
        self.seen.insert(checked.id, checked.retain_until_ms);
        Ok(checked.ticket)
    }

    /// 清理已过保留时间的防重放记录，并保留历次清理时间的最大值。
    pub fn purge(&mut self, now_ms: i64) {
        self.max_purge_time_ms = self.max_purge_time_ms.max(now_ms);
        self.seen
            .retain(|_, retain_until_ms| *retain_until_ms >= self.max_purge_time_ms);
    }

    #[cfg(test)]
    fn seen_len(&self) -> usize {
        self.seen.len()
    }

    fn checked_ticket(
        &self,
        signed: &SignedTicket,
        now_ms: i64,
    ) -> Result<CheckedTicket, TicketError> {
        // 规则 1：先对原始字节验签，通过之后才解析。
        let signature =
            Signature::from_slice(&signed.signature).map_err(|_| TicketError::BadSignature)?;
        let mut message = Vec::with_capacity(TICKET_SIGN_CONTEXT.len() + signed.ticket.len());
        message.extend_from_slice(TICKET_SIGN_CONTEXT);
        message.extend_from_slice(&signed.ticket);
        let signer = self
            .keys
            .iter()
            .find(|trusted| trusted.key.verify_strict(&message, &signature).is_ok())
            .ok_or(TicketError::BadSignature)?;

        let ticket =
            SessionTicket::decode(signed.ticket.as_slice()).map_err(|_| TicketError::Malformed)?;
        if ticket.key_id.is_empty() || ticket.key_id != signer.key_id {
            return Err(TicketError::UnknownKey);
        }

        let id: [u8; TICKET_ID_LEN] = ticket
            .ticket_id
            .as_slice()
            .try_into()
            .map_err(|_| TicketError::BadField("ticket_id"))?;
        if ticket.controller_pubkey.len() != PUBKEY_LEN {
            return Err(TicketError::BadField("controller_pubkey"));
        }
        match Permission::try_from(ticket.permission) {
            Ok(Permission::View) | Ok(Permission::Control) => {}
            _ => return Err(TicketError::BadField("permission")),
        }
        if !ticket.desktop_id.is_empty()
            && (ticket.desktop_id.len() != 32
                || !ticket
                    .desktop_id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
        {
            return Err(TicketError::BadField("desktop_id"));
        }
        // 安全桌面授权不能用于仅查看票据，也不能随默认桌面改变目标。
        if ticket.secure_desktop
            && (ticket.permission() != Permission::Control || ticket.desktop_id.is_empty())
        {
            return Err(TicketError::BadField("secure_desktop"));
        }
        if ticket.session_id.is_empty() {
            return Err(TicketError::BadField("session_id"));
        }
        if ticket.user_id.is_empty() {
            return Err(TicketError::BadField("user_id"));
        }
        if ticket.issued_at_ms < 0 {
            return Err(TicketError::BadField("issued_at_ms"));
        }
        if ticket.issued_at_ms.checked_add(TICKET_LIFETIME_MS) != Some(ticket.expires_at_ms) {
            return Err(TicketError::BadField("expires_at_ms"));
        }

        let latest_acceptance_ms = ticket
            .expires_at_ms
            .checked_add(CLOCK_SKEW_MS)
            .ok_or(TicketError::BadField("expires_at_ms"))?;
        let retain_until_ms = ticket
            .expires_at_ms
            .checked_add(REPLAY_RETENTION_MS)
            .ok_or(TicketError::BadField("expires_at_ms"))?;

        // 规则 2：目标设备是本机。
        if ticket.device_id.is_empty() || ticket.device_id != self.device_id {
            return Err(TicketError::WrongDevice);
        }

        // 规则 3：时间窗口，两端各允许 CLOCK_SKEW_MS 的误差。
        if now_ms < 0 {
            return Err(TicketError::BadField("now_ms"));
        }
        if now_ms < ticket.issued_at_ms - CLOCK_SKEW_MS {
            return Err(TicketError::NotYetValid);
        }
        // 即使校正后的时间回拨，清理过防重放记录的票据也保持过期。
        if now_ms.max(self.max_purge_time_ms) > latest_acceptance_ms {
            return Err(TicketError::Expired);
        }

        // 规则 4：重启前签发的票据不能再使用。
        let baseline = self.boot_baseline_ms.ok_or(TicketError::NoBootBaseline)?;
        if baseline < 0 {
            return Err(TicketError::BadField("boot_baseline_ms"));
        }
        if ticket.issued_at_ms < baseline {
            return Err(TicketError::IssuedBeforeBoot);
        }

        // 规则 5：在保留期内，同一个 ID 只能预留一次会话。
        if self
            .seen
            .get(&id)
            .is_some_and(|&until_ms| until_ms >= now_ms)
        {
            return Err(TicketError::Replayed);
        }

        Ok(CheckedTicket {
            ticket,
            id,
            retain_until_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    /// 测试里的「票据签发时间」。
    const T0: i64 = 1_800_000_000_000;
    const EXPIRES: i64 = T0 + 60_000;

    fn signing_key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn base_ticket() -> SessionTicket {
        SessionTicket {
            ticket_id: vec![7u8; 16],
            key_id: "test-key".into(),
            session_id: "sess-1".into(),
            user_id: "user-1".into(),
            username: "alice".into(),
            controller_pubkey: vec![9u8; 32],
            device_id: "dev-1".into(),
            permission: Permission::Control as i32,
            issued_at_ms: T0,
            expires_at_ms: EXPIRES,
            reconnect_of: String::new(),
            desktop_id: String::new(),
            secure_desktop: false,
        }
    }

    fn sign(key: &SigningKey, ticket: &SessionTicket) -> SignedTicket {
        let raw = ticket.encode_to_vec();
        sign_bytes(key, raw)
    }

    fn sign_bytes(key: &SigningKey, raw: Vec<u8>) -> SignedTicket {
        let mut message = TICKET_SIGN_CONTEXT.to_vec();
        message.extend_from_slice(&raw);
        SignedTicket {
            ticket: raw,
            signature: key.sign(&message).to_bytes().to_vec(),
        }
    }

    const BOOT: i64 = T0 - 5_000;

    fn verifier() -> TicketVerifier {
        let trusted = TrustedKey {
            key_id: "test-key".into(),
            key: signing_key(1).verifying_key(),
        };
        let mut verifier = TicketVerifier::new("dev-1", vec![trusted]);
        verifier.set_boot_baseline_once(BOOT);
        verifier
    }

    fn accept_with(
        mutate: impl FnOnce(&mut SessionTicket),
        now_ms: i64,
    ) -> Result<SessionTicket, TicketError> {
        let mut ticket = base_ticket();
        mutate(&mut ticket);
        verifier().accept(&sign(&signing_key(1), &ticket), now_ms)
    }

    #[test]
    fn accepts_a_valid_ticket() {
        let ticket = accept_with(|_| {}, T0 + 1_000).expect("valid ticket");
        assert_eq!(ticket.session_id, "sess-1");
        assert_eq!(ticket.permission(), Permission::Control);
    }

    #[test]
    fn secure_desktop_requires_control_and_an_explicit_target() {
        for (permission, bound) in [
            (Permission::View, true),
            (Permission::View, false),
            (Permission::Control, false),
            (Permission::Control, true),
        ] {
            let result = accept_with(
                |ticket| {
                    ticket.secure_desktop = true;
                    ticket.permission = permission as i32;
                    ticket.desktop_id = if bound { "a".repeat(32) } else { String::new() };
                },
                T0,
            );
            if permission == Permission::Control && bound {
                assert!(result.unwrap().secure_desktop);
            } else {
                assert_eq!(result, Err(TicketError::BadField("secure_desktop")));
            }
        }
        assert!(accept_with(|t| t.permission = Permission::View as i32, T0).is_ok());
    }

    #[test]
    fn rejects_a_tampered_payload() {
        let mut signed = sign(&signing_key(1), &base_ticket());
        let last = signed.ticket.len() - 1;
        signed.ticket[last] ^= 0x01;

        assert_eq!(
            verifier().accept(&signed, T0 + 1_000),
            Err(TicketError::BadSignature)
        );
    }

    #[test]
    fn checks_the_signature_before_parsing() {
        let raw = vec![0xff];
        let trusted = sign_bytes(&signing_key(1), raw.clone());
        let untrusted = sign_bytes(&signing_key(2), raw);

        assert_eq!(verifier().accept(&trusted, T0), Err(TicketError::Malformed));
        assert_eq!(
            verifier().accept(&untrusted, T0),
            Err(TicketError::BadSignature)
        );
    }

    #[test]
    fn rejects_a_ticket_signed_by_an_untrusted_key() {
        let signed = sign(&signing_key(2), &base_ticket());

        assert_eq!(
            verifier().accept(&signed, T0 + 1_000),
            Err(TicketError::BadSignature)
        );
    }

    #[test]
    fn rejects_a_signature_of_the_wrong_length() {
        let mut signed = sign(&signing_key(1), &base_ticket());
        signed.signature.truncate(10);

        assert_eq!(
            verifier().accept(&signed, T0 + 1_000),
            Err(TicketError::BadSignature)
        );
    }

    #[test]
    fn rejects_a_signature_made_without_the_context_prefix() {
        let raw = base_ticket().encode_to_vec();
        let signed = SignedTicket {
            signature: signing_key(1).sign(&raw).to_bytes().to_vec(),
            ticket: raw,
        };

        assert_eq!(
            verifier().accept(&signed, T0 + 1_000),
            Err(TicketError::BadSignature)
        );
    }

    #[test]
    fn rejects_a_key_id_that_differs_from_the_signing_key() {
        let result = accept_with(|t| t.key_id = "other-key".into(), T0 + 1_000);
        assert_eq!(result, Err(TicketError::UnknownKey));
    }

    #[test]
    fn rejects_an_empty_key_id_even_when_the_trusted_key_id_is_empty() {
        let mut ticket = base_ticket();
        ticket.key_id.clear();

        let mut verifier = verifier();
        verifier.keys[0].key_id.clear();

        let result = verifier.accept(&sign(&signing_key(1), &ticket), T0 + 1_000);
        assert_eq!(result, Err(TicketError::UnknownKey));
    }

    #[test]
    fn rejects_bad_fields() {
        type BadFieldCase = (&'static str, fn(&mut SessionTicket));

        let cases: &[BadFieldCase] = &[
            ("ticket_id", |t| t.ticket_id = vec![1, 2, 3]),
            ("controller_pubkey", |t| t.controller_pubkey = vec![1]),
            ("permission", |t| {
                t.permission = Permission::Unspecified as i32
            }),
            ("permission", |t| t.permission = 99),
            ("desktop_id", |t| t.desktop_id = "a".repeat(31)),
            ("desktop_id", |t| t.desktop_id = "Z".repeat(32)),
            ("session_id", |t| t.session_id.clear()),
            ("user_id", |t| t.user_id.clear()),
            ("issued_at_ms", |t| {
                t.issued_at_ms = -1;
                t.expires_at_ms = 59_999;
            }),
            ("expires_at_ms", |t| t.expires_at_ms = -1),
            ("expires_at_ms", |t| t.expires_at_ms = t.issued_at_ms),
            ("expires_at_ms", |t| t.expires_at_ms -= 1),
            ("expires_at_ms", |t| t.expires_at_ms += 1),
            ("expires_at_ms", |t| {
                t.issued_at_ms = i64::MAX - 60_000;
                t.expires_at_ms = i64::MAX;
            }),
            ("expires_at_ms", |t| {
                t.issued_at_ms = i64::MAX - 90_000;
                t.expires_at_ms = i64::MAX - 30_000;
            }),
            ("expires_at_ms", |t| {
                t.issued_at_ms = i64::MAX;
                t.expires_at_ms = i64::MAX;
            }),
        ];

        for &(field, mutate) in cases {
            assert_eq!(
                accept_with(mutate, T0 + 1_000),
                Err(TicketError::BadField(field)),
                "field {field}"
            );
        }
    }

    #[test]
    fn rejects_a_negative_current_time() {
        let result = accept_with(
            |t| {
                t.issued_at_ms = 0;
                t.expires_at_ms = 60_000;
            },
            -1,
        );

        assert_eq!(result, Err(TicketError::BadField("now_ms")));
    }

    #[test]
    fn accepts_a_ticket_near_the_maximum_replay_retention_time() {
        let result = accept_with(
            |t| {
                t.issued_at_ms = i64::MAX - 120_000;
                t.expires_at_ms = i64::MAX - 60_000;
            },
            i64::MAX - 30_000,
        );

        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn rejects_a_ticket_for_another_device() {
        let result = accept_with(|t| t.device_id = "dev-other".into(), T0 + 1_000);
        assert_eq!(result, Err(TicketError::WrongDevice));
    }

    #[test]
    fn rejects_an_empty_device_id_even_when_the_local_device_id_is_empty() {
        let mut ticket = base_ticket();
        ticket.device_id.clear();

        let mut verifier = verifier();
        verifier.device_id.clear();

        let result = verifier.accept(&sign(&signing_key(1), &ticket), T0 + 1_000);
        assert_eq!(result, Err(TicketError::WrongDevice));
    }

    #[test]
    fn accepts_up_to_the_skew_before_issue() {
        assert!(accept_with(|_| {}, T0 - CLOCK_SKEW_MS).is_ok());
        assert_eq!(
            accept_with(|_| {}, T0 - CLOCK_SKEW_MS - 1),
            Err(TicketError::NotYetValid)
        );
    }

    #[test]
    fn accepts_up_to_the_skew_after_expiry() {
        assert!(accept_with(|_| {}, EXPIRES + CLOCK_SKEW_MS).is_ok());
        assert_eq!(
            accept_with(|_| {}, EXPIRES + CLOCK_SKEW_MS + 1),
            Err(TicketError::Expired)
        );
    }

    fn ticket_with_id(id: u8) -> SessionTicket {
        let mut ticket = base_ticket();
        ticket.ticket_id = vec![id; 16];
        ticket
    }

    #[test]
    fn rejects_everything_until_the_boot_baseline_is_set() {
        let trusted = TrustedKey {
            key_id: "test-key".into(),
            key: signing_key(1).verifying_key(),
        };
        let mut v = TicketVerifier::new("dev-1", vec![trusted]);

        let result = v.accept(&sign(&signing_key(1), &base_ticket()), T0 + 1_000);

        assert_eq!(result, Err(TicketError::NoBootBaseline));
    }

    #[test]
    fn boot_baseline_is_only_set_once() {
        let mut v = verifier();
        v.set_boot_baseline_once(BOOT + 999_999);

        assert_eq!(v.boot_baseline_ms(), Some(BOOT));
    }

    #[test]
    fn accepts_a_ticket_issued_exactly_at_the_boot_baseline() {
        let result = accept_with(
            |t| {
                t.issued_at_ms = BOOT;
                t.expires_at_ms = BOOT + 60_000;
            },
            BOOT + 1_000,
        );
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn rejects_a_ticket_issued_one_millisecond_before_the_boot_baseline() {
        let result = accept_with(
            |t| {
                t.issued_at_ms = BOOT - 1;
                t.expires_at_ms = BOOT - 1 + 60_000;
            },
            BOOT + 1_000,
        );
        assert_eq!(result, Err(TicketError::IssuedBeforeBoot));
    }

    #[test]
    fn rejects_a_replayed_ticket() {
        let mut v = verifier();
        let signed = sign(&signing_key(1), &base_ticket());

        assert!(v.accept(&signed, T0 + 1_000).is_ok());
        assert_eq!(v.accept(&signed, T0 + 2_000), Err(TicketError::Replayed));
    }

    #[test]
    fn still_rejects_a_replay_at_the_latest_acceptance_time() {
        // 过期后 30 秒内票据仍可能被接受，这段时间里防重放记录必须还在。
        let mut v = verifier();
        let signed = sign(&signing_key(1), &base_ticket());

        assert!(v.accept(&signed, T0 + 1_000).is_ok());
        assert_eq!(
            v.accept(&signed, EXPIRES + CLOCK_SKEW_MS),
            Err(TicketError::Replayed)
        );
    }

    #[test]
    fn a_rejected_ticket_is_not_recorded_as_used() {
        let mut v = verifier();
        let signed = sign(&signing_key(1), &base_ticket());

        assert_eq!(
            v.accept(&signed, T0 - CLOCK_SKEW_MS - 1),
            Err(TicketError::NotYetValid)
        );
        assert!(v.accept(&signed, T0 + 1_000).is_ok());
    }

    #[test]
    fn different_tickets_do_not_collide() {
        let mut v = verifier();

        assert!(
            v.accept(&sign(&signing_key(1), &ticket_with_id(1)), T0 + 1_000)
                .is_ok()
        );
        assert!(
            v.accept(&sign(&signing_key(1), &ticket_with_id(2)), T0 + 1_000)
                .is_ok()
        );
    }

    #[test]
    fn purge_keeps_records_until_the_retention_time_and_drops_them_after() {
        let mut v = verifier();
        assert!(
            v.accept(&sign(&signing_key(1), &base_ticket()), T0 + 1_000)
                .is_ok()
        );

        v.purge(EXPIRES + REPLAY_RETENTION_MS);
        assert_eq!(v.seen_len(), 1);

        v.purge(EXPIRES + REPLAY_RETENTION_MS + 1);
        assert_eq!(v.seen_len(), 0);
    }

    #[test]
    fn a_purged_ticket_cannot_be_reused_after_the_clock_moves_back() {
        let mut verifier = verifier();
        let signed = sign(&signing_key(1), &base_ticket());
        assert!(verifier.accept(&signed, T0).is_ok());

        verifier.purge(EXPIRES + REPLAY_RETENTION_MS + 1);
        assert_eq!(verifier.seen_len(), 0);
        verifier.purge(T0);

        let check_error = verifier.check(&signed, T0).err();
        let mut called = false;
        let accept_error = verifier
            .accept_if(&signed, T0, |_| {
                called = true;
                Ok::<(), ()>(())
            })
            .err();

        assert_eq!(
            (check_error, accept_error, called),
            (
                Some(TicketError::Expired),
                Some(TicketAcceptanceError::Ticket(TicketError::Expired)),
                false,
            )
        );
    }

    #[test]
    fn purge_does_not_make_a_future_ticket_valid() {
        let mut verifier = verifier();
        let signed = sign(&signing_key(1), &base_ticket());
        verifier.purge(T0);

        assert_eq!(
            verifier.check(&signed, T0 - CLOCK_SKEW_MS - 1),
            Err(TicketError::NotYetValid)
        );
    }

    #[test]
    fn rejects_a_negative_boot_baseline() {
        let trusted = TrustedKey {
            key_id: "test-key".into(),
            key: signing_key(1).verifying_key(),
        };
        let mut verifier = TicketVerifier::new("dev-1", vec![trusted]);
        verifier.set_boot_baseline_once(-1);

        assert_eq!(
            verifier.accept(&sign(&signing_key(1), &base_ticket()), T0),
            Err(TicketError::BadField("boot_baseline_ms")),
        );
    }

    #[test]
    fn checking_a_ticket_does_not_consume_it() {
        let mut verifier = verifier();
        let ticket = base_ticket();
        let signed = sign(&signing_key(1), &ticket);

        assert_eq!(verifier.check(&signed, T0), Ok(ticket.clone()));
        assert_eq!(verifier.check(&signed, T0), Ok(ticket.clone()));
        assert_eq!(verifier.accept(&signed, T0), Ok(ticket));
        assert_eq!(verifier.check(&signed, T0), Err(TicketError::Replayed));
    }

    #[test]
    fn reservation_failure_leaves_the_ticket_available() {
        #[derive(Debug, PartialEq, Eq)]
        enum Rejection {
            DeviceBusy,
        }

        let mut verifier = verifier();
        let ticket = base_ticket();
        let signed = sign(&signing_key(1), &ticket);

        let rejected = verifier.accept_if(&signed, T0, |checked| {
            assert_eq!(checked, &ticket);
            Err(Rejection::DeviceBusy)
        });
        assert_eq!(
            rejected,
            Err(TicketAcceptanceError::Reservation(Rejection::DeviceBusy))
        );
        assert_eq!(verifier.check(&signed, T0), Ok(ticket.clone()));

        let accepted = verifier.accept_if(&signed, T0, |checked| {
            assert_eq!(checked, &ticket);
            Ok::<(), Rejection>(())
        });
        assert_eq!(accepted, Ok(ticket));

        let replay = verifier.accept_if(&signed, T0, |_| -> Result<(), Rejection> {
            panic!("a replay cannot reserve a session");
        });
        assert_eq!(
            replay,
            Err(TicketAcceptanceError::Ticket(TicketError::Replayed))
        );
    }

    #[test]
    fn a_bad_signature_cannot_reserve_a_session() {
        let signed = sign(&signing_key(2), &base_ticket());
        let result = verifier().accept_if(&signed, T0, |_| -> Result<(), ()> {
            panic!("an unverified ticket cannot reserve a session");
        });

        assert_eq!(
            result,
            Err(TicketAcceptanceError::Ticket(TicketError::BadSignature))
        );
    }
}
