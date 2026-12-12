//! 读取 Go 生成的跨语言测试向量，确认 Rust 的校验结果与预期一致。

use desk_auth::{TicketError, TicketVerifier, TrustedKey};
use desk_proto::v1::{Permission, SessionTicket, SignedTicket};
use serde::Deserialize;

const VECTORS_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../proto/testdata/tickets.json"
);

#[derive(Deserialize)]
struct VectorFile {
    key_id: String,
    public_key_hex: String,
    device_id: String,
    boot_baseline_ms: i64,
    vectors: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    name: String,
    ticket_hex: String,
    signature_hex: String,
    now_ms: i64,
    expect: String,
    expect_permission: Option<ExpectedPermission>,
    expect_reconnect_of: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExpectedPermission {
    View,
    Control,
}

fn label(result: &Result<SessionTicket, TicketError>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(TicketError::BadSignature) => "bad_signature",
        Err(TicketError::Malformed) => "malformed",
        Err(TicketError::UnknownKey) => "unknown_key",
        Err(TicketError::BadField(_)) => "bad_field",
        Err(TicketError::WrongDevice) => "wrong_device",
        Err(TicketError::NotYetValid) => "not_yet_valid",
        Err(TicketError::Expired) => "expired",
        Err(TicketError::NoBootBaseline) => "no_boot_baseline",
        Err(TicketError::IssuedBeforeBoot) => "issued_before_boot",
        Err(TicketError::Replayed) => "replayed",
    }
}

#[test]
fn rust_agrees_with_the_go_generated_vectors() {
    let text = std::fs::read_to_string(VECTORS_PATH)
        .unwrap_or_else(|e| panic!("read {VECTORS_PATH}: {e}"));
    let file: VectorFile = serde_json::from_str(&text).expect("parse vectors");

    let public_key: [u8; 32] = hex::decode(&file.public_key_hex)
        .expect("public key hex")
        .try_into()
        .expect("public key is 32 bytes");
    assert_eq!(file.vectors.len(), 18, "vector count");

    let trusted = TrustedKey::from_bytes(file.key_id, &public_key).expect("trusted public key");
    for vector in file.vectors {
        // 每个向量用一个新的校验器，互不影响。
        let mut verifier = TicketVerifier::new(&file.device_id, vec![trusted.clone()]);
        verifier.set_boot_baseline_once(file.boot_baseline_ms);

        let name = &vector.name;
        let signed = SignedTicket {
            ticket: hex::decode(&vector.ticket_hex)
                .unwrap_or_else(|e| panic!("vector `{name}`: ticket hex: {e}")),
            signature: hex::decode(&vector.signature_hex)
                .unwrap_or_else(|e| panic!("vector `{name}`: signature hex: {e}")),
        };
        let result = verifier.accept(&signed, vector.now_ms);
        assert_eq!(label(&result), vector.expect, "vector `{name}`: {result:?}");

        if let Ok(ticket) = result {
            let permission = match vector.expect_permission {
                Some(ExpectedPermission::View) => Permission::View,
                Some(ExpectedPermission::Control) => Permission::Control,
                None => panic!("vector `{name}`: missing expect_permission"),
            };
            let reconnect_of = vector
                .expect_reconnect_of
                .unwrap_or_else(|| panic!("vector `{name}`: missing expect_reconnect_of"));

            assert_eq!(
                ticket.permission(),
                permission,
                "vector `{name}`: permission"
            );
            assert_eq!(
                ticket.reconnect_of, reconnect_of,
                "vector `{name}`: reconnect_of"
            );
        }
    }
}
