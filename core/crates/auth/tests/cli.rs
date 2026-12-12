//! 用 Go 生成的测试向量驱动命令行工具。

use std::process::{Command, Output};

use desk_auth::TICKET_SIGN_CONTEXT;
use desk_proto::{prost::Message, v1::SessionTicket};
use ed25519_dalek::{Signer, SigningKey};
use serde::Deserialize;

const VECTORS_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../proto/testdata/tickets.json"
);

#[derive(Deserialize)]
struct VectorFile {
    signing_key_seed_hex: String,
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
}

fn verifier_command() -> Command {
    Command::new(env!("CARGO_BIN_EXE_desk-ticket-verify"))
}

fn load_vectors() -> VectorFile {
    let text = std::fs::read_to_string(VECTORS_PATH).expect("read vectors");
    serde_json::from_str(&text).expect("parse vectors")
}

fn run_for(vector_name: &str) -> Output {
    let file = load_vectors();
    let vector = file
        .vectors
        .iter()
        .find(|v| v.name == vector_name)
        .unwrap_or_else(|| panic!("no vector named {vector_name}"));

    run_with_ticket(&file, vector, &["--device-id", &file.device_id])
}

fn run_with_ticket(file: &VectorFile, vector: &Vector, device_args: &[&str]) -> Output {
    verifier_command()
        .args(["--public-key", &file.public_key_hex])
        .args(["--key-id", &file.key_id])
        .args(device_args)
        .args(["--boot-ms", &file.boot_baseline_ms.to_string()])
        .args(["--now-ms", &vector.now_ms.to_string()])
        .args(["--ticket", &vector.ticket_hex])
        .args(["--signature", &vector.signature_hex])
        .output()
        .expect("run desk-ticket-verify")
}

fn run_modified_ticket(modify: impl FnOnce(&mut SessionTicket), device_args: &[&str]) -> Output {
    let file = load_vectors();
    let original = file
        .vectors
        .iter()
        .find(|v| v.name == "valid")
        .expect("valid vector");
    let ticket_bytes = hex::decode(&original.ticket_hex).expect("decode ticket hex");
    let mut ticket = SessionTicket::decode(ticket_bytes.as_slice()).expect("decode valid ticket");
    modify(&mut ticket);

    let seed = hex::decode(&file.signing_key_seed_hex).expect("decode signing seed");
    let key = SigningKey::from_bytes(&seed.try_into().expect("32-byte signing seed"));
    let ticket_bytes = ticket.encode_to_vec();
    let mut message = TICKET_SIGN_CONTEXT.to_vec();
    message.extend_from_slice(&ticket_bytes);
    let vector = Vector {
        name: original.name.clone(),
        ticket_hex: hex::encode(&ticket_bytes),
        signature_hex: hex::encode(key.sign(&message).to_bytes()),
        now_ms: original.now_ms,
    };
    run_with_ticket(&file, &vector, device_args)
}

fn assert_rejected(output: Output, reason: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(1));
    assert!(stderr.contains(reason), "stderr: {stderr}");
    assert!(output.stdout.is_empty());
}

#[test]
fn prints_the_ticket_and_exits_zero_for_a_valid_ticket() {
    for (vector, permission, reconnect_of) in [
        ("valid", "control", ""),
        ("valid_view_permission", "view", ""),
        ("valid_with_reconnect_of", "control", "sess-0"),
    ] {
        let output = run_for(vector);
        let stdout = String::from_utf8_lossy(&output.stdout);

        assert!(
            output.status.success(),
            "{vector}: stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty(), "{vector}");
        assert_eq!(
            stdout,
            format!(
                "session_id=sess-1\nuser_id=user-1\nusername=alice\ndevice_id=dev-1\n\
                 permission={permission}\nissued_at_ms=1800000000000\n\
                 expires_at_ms=1800000060000\nreconnect_of={reconnect_of}\n"
            ),
            "{vector}"
        );
    }
}

#[test]
fn escapes_text_fields_on_one_line_each() {
    let device_id = "dev-1\npermission=view";
    let output = run_modified_ticket(
        |ticket| {
            ticket.session_id = "会话\r\npermission=control".into();
            ticket.user_id = "user\0-\\1".into();
            ticket.username = "\"小明\"\t'用户'\u{1b}".into();
            ticket.device_id = device_id.into();
            ticket.reconnect_of = "sess-0\u{85}\u{2028}\u{2029}".into();
        },
        &["--device-id", device_id],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            r"session_id=会话\r\npermission=control",
            r"user_id=user\u{0}-\\1",
            r#"username="小明"\t'用户'\u{1b}"#,
            r"device_id=dev-1\npermission=view",
            "permission=control",
            "issued_at_ms=1800000000000",
            "expires_at_ms=1800000060000",
            r"reconnect_of=sess-0\u{85}\u{2028}\u{2029}",
        ]
    );
    assert!(stdout.ends_with('\n'));
}

#[test]
fn accepts_a_device_id_that_starts_with_dashes() {
    let output = run_modified_ticket(
        |ticket| ticket.device_id = "--node".into(),
        &["--device-id=--node"],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.lines().any(|line| line == "device_id=--node"));
}

#[test]
fn exits_non_zero_and_names_the_reason_for_a_rejected_ticket() {
    for (vector, reason) in [
        ("wrong_device", "another device"),
        ("tampered_payload", "signature does not match"),
        (
            "past_latest_acceptance_time",
            "past its latest acceptance time",
        ),
    ] {
        assert_rejected(run_for(vector), reason);
    }
}

#[test]
fn reports_a_missing_argument() {
    let output = verifier_command()
        .args(["--device-id", "dev-1"])
        .output()
        .expect("run desk-ticket-verify");

    assert_rejected(output, "missing --public-key");
}

#[test]
fn rejects_an_unknown_option() {
    for args in [&["--device", "dev-1"][..], &["--device=dev-1"]] {
        let output = verifier_command()
            .args(args)
            .output()
            .expect("run desk-ticket-verify");

        assert_rejected(output, "unknown option --device");
    }
}

#[test]
fn rejects_a_duplicate_option() {
    for args in [
        &["--device-id", "dev-1", "--device-id", "dev-2"][..],
        &["--device-id=dev-1", "--device-id", "dev-2"],
        &["--device-id", "dev-1", "--device-id=dev-2"],
    ] {
        let output = verifier_command()
            .args(args)
            .output()
            .expect("run desk-ticket-verify");

        assert_rejected(output, "duplicate option --device-id");
    }
}

#[test]
fn reports_an_option_without_a_value() {
    for args in [&["--device-id"][..], &["--device-id", "--ticket", "00"]] {
        let output = verifier_command()
            .args(args)
            .output()
            .expect("run desk-ticket-verify");

        assert_rejected(output, "missing value for --device-id");
    }
}
