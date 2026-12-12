//! 用 Go 生成的测试向量驱动命令行工具。

use std::process::{Command, Output};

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
}

fn verifier_command() -> Command {
    Command::new(env!("CARGO_BIN_EXE_desk-ticket-verify"))
}

fn run_for(vector_name: &str) -> Output {
    let text = std::fs::read_to_string(VECTORS_PATH).expect("read vectors");
    let file: VectorFile = serde_json::from_str(&text).expect("parse vectors");
    let vector = file
        .vectors
        .iter()
        .find(|v| v.name == vector_name)
        .unwrap_or_else(|| panic!("no vector named {vector_name}"));

    verifier_command()
        .args(["--public-key", &file.public_key_hex])
        .args(["--key-id", &file.key_id])
        .args(["--device-id", &file.device_id])
        .args(["--boot-ms", &file.boot_baseline_ms.to_string()])
        .args(["--now-ms", &vector.now_ms.to_string()])
        .args(["--ticket", &vector.ticket_hex])
        .args(["--signature", &vector.signature_hex])
        .output()
        .expect("run desk-ticket-verify")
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
    let output = verifier_command()
        .args(["--device", "dev-1"])
        .output()
        .expect("run desk-ticket-verify");

    assert_rejected(output, "unknown option --device");
}

#[test]
fn rejects_a_duplicate_option() {
    let output = verifier_command()
        .args(["--device-id", "dev-1", "--device-id", "dev-2"])
        .output()
        .expect("run desk-ticket-verify");

    assert_rejected(output, "duplicate option --device-id");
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
