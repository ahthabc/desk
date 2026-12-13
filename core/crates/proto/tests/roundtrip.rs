use desk_proto::prost::Message;
use desk_proto::v1::{
    AgentStatus, FrameHeader, MacosPermissionStatus, Permission, Reason, SessionEventAck,
    SessionEventRejectReason, SessionEventType, SessionTicket, SessionVerdict, SignalMessage,
    Verdict, VideoCodec, signal_message,
};

#[test]
fn session_ticket_round_trip() {
    let ticket = SessionTicket {
        ticket_id: b"0123456789abcdef".to_vec(),
        key_id: "k1".into(),
        session_id: "s1".into(),
        user_id: "u1".into(),
        username: "alice".into(),
        controller_pubkey: vec![0u8; 32],
        device_id: "d1".into(),
        permission: Permission::Control as i32,
        issued_at_ms: 1_800_000_000_000,
        expires_at_ms: 1_800_000_060_000,
        reconnect_of: "s0".into(),
        desktop_id: "01".repeat(16),
        secure_desktop: true,
    };

    let raw = ticket.encode_to_vec();
    let back = SessionTicket::decode(raw.as_slice()).expect("decode");

    assert_eq!(ticket, back);
    assert_eq!(back.permission(), Permission::Control);
}

#[test]
fn signal_message_oneof_round_trip() {
    let message = SignalMessage {
        body: Some(signal_message::Body::SessionVerdict(SessionVerdict {
            verdicts: vec![Verdict {
                session_id: "s2".into(),
                proceed: false,
                reason: Reason::Revoked as i32,
            }],
        })),
    };

    let raw = message.encode_to_vec();
    let back = SignalMessage::decode(raw.as_slice()).expect("decode");

    let Some(signal_message::Body::SessionVerdict(verdict)) = back.body else {
        panic!("expected a SessionVerdict body");
    };
    assert_eq!(verdict.verdicts[0].reason(), Reason::Revoked);
}

#[test]
fn session_event_ack_round_trip() {
    let message = SignalMessage {
        body: Some(signal_message::Body::SessionEventAck(SessionEventAck {
            session_id: "s1".into(),
            r#type: SessionEventType::Established as i32,
            reject_reason: SessionEventRejectReason::InvalidEvent as i32,
        })),
    };

    let back = SignalMessage::decode(message.encode_to_vec().as_slice()).expect("decode");

    assert_eq!(back, message);
    let Some(signal_message::Body::SessionEventAck(ack)) = back.body else {
        panic!("expected a SessionEventAck body");
    };
    assert_eq!(ack.r#type(), SessionEventType::Established);
    assert_eq!(ack.reject_reason(), SessionEventRejectReason::InvalidEvent);
    assert_eq!(ack.encode_to_vec(), b"\x0a\x02s1\x10\x02\x18\x01");
}

#[test]
fn legacy_event_ack_is_success() {
    let bytes = b"\x0a\x02s1\x10\x02";
    let ack = SessionEventAck::decode(&bytes[..]).expect("legacy ack");
    assert_eq!(ack.reject_reason, 0);
    assert_eq!(ack.encode_to_vec(), bytes);
}

#[test]
fn agent_status_reports_macos_permissions_independently() {
    for (screen_recording, accessibility) in [
        (
            MacosPermissionStatus::Denied,
            MacosPermissionStatus::Granted,
        ),
        (
            MacosPermissionStatus::Granted,
            MacosPermissionStatus::Unspecified,
        ),
    ] {
        let message = SignalMessage {
            body: Some(signal_message::Body::AgentStatus(AgentStatus {
                desktop_available: false,
                unavailable_reason: Reason::PermissionNotGranted as i32,
                macos_screen_recording: screen_recording as i32,
                macos_accessibility: accessibility as i32,
                remote_control_allowed: None,
                ..Default::default()
            })),
        };

        let back = SignalMessage::decode(message.encode_to_vec().as_slice()).expect("decode");

        assert_eq!(back, message);
        let Some(signal_message::Body::AgentStatus(status)) = back.body else {
            panic!("expected an AgentStatus body");
        };
        assert_eq!(status.macos_screen_recording(), screen_recording);
        assert_eq!(status.macos_accessibility(), accessibility);
    }
}

#[test]
fn frame_header_timestamp_round_trip() {
    let header = FrameHeader {
        seq: 42,
        timestamp_us: 1_234_567,
        keyframe: true,
        codec: VideoCodec::H264 as i32,
        width: 1920,
        height: 1080,
        desktop_epoch: 3,
        payload_len: 4096,
    };

    let back = FrameHeader::decode(header.encode_to_vec().as_slice()).expect("decode");

    assert_eq!(back, header);
}

#[test]
fn explicit_remote_control_off_is_distinct_from_legacy_status() {
    let legacy = AgentStatus::decode(&[][..]).unwrap();
    assert_eq!(legacy.remote_control_allowed, None);
    for allowed in [false, true] {
        let status = AgentStatus {
            remote_control_allowed: Some(allowed),
            ..Default::default()
        };
        assert_ne!(status, legacy);
        assert_eq!(
            AgentStatus::decode(status.encode_to_vec().as_slice()).unwrap(),
            status
        );
    }
}
