use super::*;
use desk_codec::Pixels;
use serde_json::Value;
use std::time::Duration;

fn snapshot(id: u64) -> Value {
    let mut b = [0; 4096];
    let n = unsafe { desk_poll(id, b.as_mut_ptr(), 4096) };
    assert!(n > 0);
    serde_json::from_slice(&b[..n as usize]).unwrap()
}

#[test]
fn invalid_origins_and_stale_handles_fail_closed() {
    for origin in ["http://host", "https://user@host", "https://host/api", ""] {
        assert_eq!(
            unsafe { desk_open(origin.as_ptr(), origin.len() as u32) },
            0
        );
    }
    assert_eq!(desk_input(0, 1, 1, 0, 0., 0.), 0);
    assert_eq!(unsafe { desk_poll(0, std::ptr::null_mut(), 0) }, 0);
    desk_close(0);
}

#[test]
fn frame_copy_respects_stride_and_forgets_previous_epoch() {
    let (shared, _) = Shared::new();
    let id = register(shared.clone());
    let px = Pixels {
        width: 2,
        height: 2,
        bgra: (0..16).collect(),
    };
    shared.lock().publish(px, true);
    let mut data = [77u8; 24];
    let (mut w, mut h) = (0, 0);
    for (capacity, stride) in [(0, 0), (19, 12), (24, 4)] {
        assert_eq!(
            unsafe { desk_frame_copy(id, data.as_mut_ptr(), capacity, stride, &mut w, &mut h) },
            -1
        );
        assert_eq!((w, h), (2, 2));
        assert_eq!(data, [77; 24]);
    }
    assert_eq!(
        unsafe { desk_frame_copy(id, data.as_mut_ptr(), 24, 12, &mut w, &mut h) },
        1
    );
    assert_eq!(&data[..8], &[0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(&data[8..12], &[77; 4]);
    assert_eq!(&data[12..20], &[8, 9, 10, 11, 12, 13, 14, 15]);
    let generation = snapshot(id)["generation"].as_u64().unwrap();
    shared.lock().clear("paused", "DESKTOP_UNAVAILABLE");
    assert_eq!(desk_input(id, generation, 1, 0, 0.5, 0.5), 0);
    assert_eq!(
        unsafe { desk_frame_copy(id, data.as_mut_ptr(), 24, 12, &mut w, &mut h) },
        0
    );
    assert_eq!((w, h), (0, 0));
    desk_close(id);
    desk_close(id);
    assert!(lookup(id).is_none());
}

#[test]
fn only_current_control_generation_accepts_events() {
    let (shared, mut rx) = Shared::new();
    let id = register(shared.clone());
    for allowed in [false, true] {
        shared.lock().publish(
            Pixels {
                width: 1,
                height: 1,
                bgra: vec![1; 4],
            },
            allowed,
        );
        let gen_id = snapshot(id)["generation"].as_u64().unwrap();
        assert_eq!(desk_input(id, gen_id, 1, 0, f64::NAN, 0.2), 0);
        assert_eq!(desk_input(id, gen_id + 1, 1, 0, 0.1, 0.2), 0);
        assert_eq!(desk_input(id, gen_id, 1, 0, 0.1, 0.2), i32::from(allowed));
        assert_eq!(rx.try_recv().is_ok(), allowed);
        shared.lock().clear("waiting", "");
    }
    desk_close(id);
}

#[test]
fn secure_desktop_flag_follows_the_current_desktop_epoch_only() {
    use desk_proto::v1::DesktopState;
    let (shared, _) = Shared::new();
    let id = register(shared.clone());
    let frame = || Pixels {
        width: 1,
        height: 1,
        bgra: vec![1; 4],
    };
    shared.lock().desktop(&DesktopState {
        available: true,
        desktop_epoch: 1,
        secure: true,
        ..Default::default()
    });
    assert_eq!(snapshot(id)["phase"], "waiting");
    assert_eq!(snapshot(id)["secure"], true);
    shared.lock().publish(frame(), true);
    assert_eq!(snapshot(id)["secure"], true);
    // A pause, even one reporting secure, never shows the label.
    shared.lock().desktop(&DesktopState {
        available: false,
        reason: desk_proto::v1::Reason::DesktopUnavailable as i32,
        secure: true,
        ..Default::default()
    });
    assert_eq!(snapshot(id)["phase"], "paused");
    assert_eq!(snapshot(id)["secure"], false);
    shared.lock().desktop(&DesktopState {
        available: true,
        desktop_epoch: 2,
        ..Default::default()
    });
    shared.lock().publish(frame(), true);
    assert_eq!(snapshot(id)["secure"], false);
    shared.lock().clear("ended", "BYE");
    assert_eq!(snapshot(id)["secure"], false);
    desk_close(id);
}

#[test]
fn ticket_request_is_single_use_and_errors_do_not_echo_credentials() {
    let origin = "https://127.0.0.1";
    let id = unsafe { desk_open(origin.as_ptr(), origin.len() as u32) };
    assert!(id > 0);
    let wait = |field: &str| {
        for _ in 0..500 {
            let s = snapshot(id);
            if s[field].as_str().is_some_and(|v| !v.is_empty()) {
                return s;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no {field}")
    };
    let s = wait("publicKey");
    assert_eq!(s["publicKey"].as_str().unwrap().len(), 64);
    let nonce = s["request"].as_u64().unwrap();
    let reply = br#"{"error":"DEVICE_OFFLINE","accessToken":"secret"}"#;
    for (n, expect) in [(nonce + 1, 0), (nonce, 1), (nonce, 0)] {
        assert_eq!(
            unsafe { desk_reply(id, n, reply.as_ptr(), reply.len() as u32) },
            expect
        );
    }
    let ended = wait("reason");
    assert_eq!(ended["reason"], "DEVICE_OFFLINE");
    assert!(!ended.to_string().contains("secret"));
    desk_close(id);
}

#[test]
fn graceful_stop_cancels_outstanding_issue_before_handle_disposal() {
    let url = "https://127.0.0.1";
    let id = unsafe { desk_open(url.as_ptr(), url.len() as u32) };
    assert!(id > 0);
    desk_stop(id);
    let mut state = snapshot(id);
    for _ in 0..100 {
        if state["phase"] == "ended" {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        state = snapshot(id);
    }
    assert_eq!(state["reason"], "BYE");
    assert_eq!(state["publicKey"], "");
    desk_close(id);
}

#[test]
fn a_chosen_private_ca_opens_a_session_and_a_file_without_one_fails_closed() {
    let origin = "https://127.0.0.1";
    let open = |ca: &[u8]| unsafe {
        desk_open_ca(
            origin.as_ptr(),
            origin.len() as u32,
            ca.as_ptr(),
            ca.len() as u32,
        )
    };
    assert_eq!(open(b"not a certificate"), 0);
    assert_eq!(
        unsafe { desk_open_ca(origin.as_ptr(), origin.len() as u32, std::ptr::null(), 1) },
        0
    );
    let ca = ca::test_support::ca_params()
        .self_signed(&rcgen::KeyPair::generate().unwrap())
        .unwrap();
    // Without a CA, and with one: both open; neither reaches a server here.
    for ca in [&[][..], &ca::test_support::pem(ca.der())] {
        let id = open(ca);
        assert!(id > 0);
        desk_stop(id);
        desk_close(id);
    }
}

#[test]
fn ca_info_reports_each_certificate_for_the_user_to_compare() {
    let ca = ca::test_support::ca_params()
        .self_signed(&rcgen::KeyPair::generate().unwrap())
        .unwrap();
    let file = ca::test_support::pem(ca.der());
    let info = |data: &[u8], dst: *mut u8, capacity: u32| unsafe {
        desk_ca_info(data.as_ptr(), data.len() as u32, dst, capacity)
    };
    assert_eq!(info(b"", std::ptr::null_mut(), 0), 0);
    assert_eq!(info(b"not a certificate", std::ptr::null_mut(), 0), 0);
    let needed = info(&file, std::ptr::null_mut(), 0);
    assert!(needed > 0);
    let mut buffer = vec![0; needed as usize - 1];
    assert_eq!(info(&file, buffer.as_mut_ptr(), buffer.len() as u32), -1);
    buffer.push(0);
    assert_eq!(
        info(&file, buffer.as_mut_ptr(), buffer.len() as u32),
        needed
    );
    let value: Value = serde_json::from_slice(&buffer).unwrap();
    let certificates = value["certificates"].as_array().unwrap();
    assert_eq!(certificates.len(), 1);
    assert_eq!(certificates[0]["subject"], "CN=Desk Test CA");
    assert_eq!(certificates[0]["issuer"], "CN=Desk Test CA");
    use sha2::{Digest, Sha256};
    let fingerprint: String = Sha256::digest(ca.der())
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    assert_eq!(certificates[0]["sha256"], fingerprint);
}

#[test]
fn windows_login_rejects_bad_addresses_and_does_not_echo_credentials() {
    let open = |host: &str| {
        let data = serde_json::json!({"host":host, "username":"local-test-user", "password":"local-test-secret"}).to_string();
        unsafe { desk_rdp_open(data.as_ptr(), data.len() as u32) }
    };
    for invalid in [
        "",
        "https://example.org",
        "u@host",
        "pc:0",
        "host:70000",
        "pc/path",
    ] {
        assert_eq!(open(invalid), 0);
    }
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let id = open(&server.local_addr().unwrap().to_string());
    assert_ne!(id, 0);
    let state = snapshot(id);
    assert_eq!(state["phase"], "connecting");
    assert!(!state.to_string().contains("local-test"));
    assert_eq!(desk_input(id, 1, 5, 4, 0., 0.), 0);
    desk_stop(id);
    for _ in 0..100 {
        if snapshot(id)["phase"] == "ended" {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(snapshot(id)["phase"], "ended");
    desk_close(id);
}
