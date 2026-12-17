//! The commands the app starts, with exactly the words the app sends. Only
//! the ones that ask nothing of the machine and of no administrator run here.
#![cfg(windows)]

use std::process::{Command, Output};

fn agent(words: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_desk-agent"))
        .args(words)
        .output()
        .expect("desk-agent starts")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

#[test]
fn the_display_status_the_settings_ask_for_is_answered() {
    let output = agent(&["display", "status"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(
        matches!(
            text(&output.stdout).as_str(),
            "ready" | "pending" | "external" | "absent"
        ),
        "{}",
        text(&output.stdout)
    );
}

#[test]
fn a_display_word_that_is_no_action_is_refused_before_any_consent() {
    // Nothing starts elevated from here, so this can never show a prompt.
    let output = agent(&["display", "uninstall"]);
    assert!(!output.status.success());
    assert!(text(&output.stdout).is_empty(), "{}", text(&output.stdout));
}

#[test]
fn the_service_status_the_settings_ask_for_is_answered() {
    let output = agent(&["service-status"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    let fields: Vec<_> = stdout.split_whitespace().collect();
    assert_eq!(fields.len(), 3, "{stdout}");
    assert!(
        matches!(fields[0], "installed=0" | "installed=1"),
        "{stdout}"
    );
    assert!(matches!(fields[1], "running=0" | "running=1"), "{stdout}");
    // The last answer is every account's to read: whether the service is
    // enrolled, which tells the client to step aside.
    assert!(matches!(fields[2], "enrolled=0" | "enrolled=1"), "{stdout}");
    if fields[0] == "installed=0" {
        assert_eq!(&fields[1..], ["running=0", "enrolled=0"], "{stdout}");
    }
}

#[test]
fn the_account_is_described_without_asking_for_anything() {
    let output = agent(&["account"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    let fields: Vec<_> = stdout.split_whitespace().collect();
    assert_eq!(fields.len(), 4, "{stdout}");
    for (field, name) in fields
        .iter()
        .zip(["elevated", "linked", "listed", "standing"])
    {
        assert!(field.starts_with(&format!("{name}=")), "{stdout}");
    }
    for value in fields.iter().take(3) {
        assert!(value.ends_with("=0") || value.ends_with("=1"), "{stdout}");
    }
    // An administrator token already, an administrator's ordinary process, or
    // an account that would be asked for somebody else's credentials.
    let elevated = fields[0].ends_with("=1");
    let allowed = fields[..3].iter().any(|field| field.ends_with("=1"));
    assert_eq!(
        fields[3],
        match (elevated, allowed) {
            (true, _) => "standing=elevated",
            (false, true) => "standing=administrator",
            (false, false) => "standing=standard",
        },
        "{stdout}"
    );
}

#[test]
fn the_notes_of_the_service_are_for_an_administrator() {
    let output = agent(&["log"]);
    let stdout = text(&output.stdout);
    // The store admits administrators only: from anywhere else nothing of it shows.
    if !output.status.success() {
        assert!(stdout.is_empty(), "{stdout}");
        return;
    }
    assert!(
        stdout == "nothing noted" || stdout.lines().all(|line| line.contains(" UTC ")),
        "{stdout}"
    );
}
