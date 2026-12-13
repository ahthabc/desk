package pb_test

import (
	"testing"

	"google.golang.org/protobuf/proto"

	deskv1 "desk/server/internal/pb/desk/v1"
)

func TestSessionTicketRoundTrip(t *testing.T) {
	in := &deskv1.SessionTicket{
		TicketId:         []byte("0123456789abcdef"),
		KeyId:            "k1",
		SessionId:        "s1",
		UserId:           "u1",
		Username:         "alice",
		ControllerPubkey: make([]byte, 32),
		DeviceId:         "d1",
		Permission:       deskv1.Permission_PERMISSION_CONTROL,
		IssuedAtMs:       1_800_000_000_000,
		ExpiresAtMs:      1_800_000_060_000,
		ReconnectOf:      "s0",
	}

	raw, err := proto.Marshal(in)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	var out deskv1.SessionTicket
	if err := proto.Unmarshal(raw, &out); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	if !proto.Equal(in, &out) {
		t.Fatalf("round trip changed the ticket:\n in: %v\nout: %v", in, &out)
	}
}

func TestSignalMessageOneof(t *testing.T) {
	in := &deskv1.SignalMessage{
		Body: &deskv1.SignalMessage_SessionVerdict{
			SessionVerdict: &deskv1.SessionVerdict{
				Verdicts: []*deskv1.Verdict{
					{SessionId: "s1", Proceed: true},
					{SessionId: "s2", Proceed: false, Reason: deskv1.Reason_REASON_REVOKED},
				},
			},
		},
	}

	raw, err := proto.Marshal(in)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	var out deskv1.SignalMessage
	if err := proto.Unmarshal(raw, &out); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	verdicts := out.GetSessionVerdict().GetVerdicts()
	if len(verdicts) != 2 {
		t.Fatalf("got %d verdicts, want 2", len(verdicts))
	}
	if verdicts[1].GetReason() != deskv1.Reason_REASON_REVOKED {
		t.Fatalf("got reason %v, want REASON_REVOKED", verdicts[1].GetReason())
	}
}

func TestInputEventCarriesDesktopEpoch(t *testing.T) {
	in := &deskv1.InputEvent{
		DesktopEpoch: 3,
		Event:        &deskv1.InputEvent_Key{Key: &deskv1.KeyEvent{UsbHidUsage: 0x04, Down: true}},
	}

	raw, err := proto.Marshal(in)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	var out deskv1.InputEvent
	if err := proto.Unmarshal(raw, &out); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	if out.GetDesktopEpoch() != 3 || out.GetKey().GetUsbHidUsage() != 0x04 {
		t.Fatalf("unexpected event: %v", &out)
	}
}

func TestSessionEventAckRoundTrip(t *testing.T) {
	in := &deskv1.SignalMessage{
		Body: &deskv1.SignalMessage_SessionEventAck{
			SessionEventAck: &deskv1.SessionEventAck{
				SessionId:    "s1",
				Type:         deskv1.SessionEventType_SESSION_EVENT_TYPE_ESTABLISHED,
				RejectReason: deskv1.SessionEventRejectReason_SESSION_EVENT_REJECT_REASON_INVALID_EVENT,
			},
		},
	}

	var out deskv1.SignalMessage
	checkRoundTrip(t, in, &out)
	ack := out.GetSessionEventAck()
	wire, err := proto.Marshal(ack)
	if err != nil || string(wire) != "\x0a\x02s1\x10\x02\x18\x01" {
		t.Fatalf("unexpected rejection: %x %v", wire, err)
	}
	ack.RejectReason = 0
	wire, err = proto.Marshal(ack)
	if err != nil || string(wire) != "\x0a\x02s1\x10\x02" {
		t.Fatalf("changed legacy success ack: %x %v", wire, err)
	}
}

func TestAgentStatusReportsMacOSPermissionsIndependently(t *testing.T) {
	for _, tt := range []struct {
		name            string
		screenRecording deskv1.MacosPermissionStatus
		accessibility   deskv1.MacosPermissionStatus
	}{
		{"screen recording denied", deskv1.MacosPermissionStatus_MACOS_PERMISSION_STATUS_DENIED, deskv1.MacosPermissionStatus_MACOS_PERMISSION_STATUS_GRANTED},
		{"accessibility unknown", deskv1.MacosPermissionStatus_MACOS_PERMISSION_STATUS_GRANTED, deskv1.MacosPermissionStatus_MACOS_PERMISSION_STATUS_UNSPECIFIED},
	} {
		t.Run(tt.name, func(t *testing.T) {
			in := &deskv1.SignalMessage{
				Body: &deskv1.SignalMessage_AgentStatus{
					AgentStatus: &deskv1.AgentStatus{
						UnavailableReason:    deskv1.Reason_REASON_PERMISSION_NOT_GRANTED,
						MacosScreenRecording: tt.screenRecording,
						MacosAccessibility:   tt.accessibility,
					},
				},
			}

			var out deskv1.SignalMessage
			checkRoundTrip(t, in, &out)
		})
	}
}

func TestFrameHeaderTimestampRoundTrip(t *testing.T) {
	in := &deskv1.FrameHeader{
		Seq:          42,
		TimestampUs:  1_234_567,
		Keyframe:     true,
		Codec:        deskv1.VideoCodec_VIDEO_CODEC_H264,
		Width:        1920,
		Height:       1080,
		DesktopEpoch: 3,
		PayloadLen:   4096,
	}

	var out deskv1.FrameHeader
	checkRoundTrip(t, in, &out)
}

func checkRoundTrip(t *testing.T, in, out proto.Message) {
	t.Helper()
	raw, err := proto.Marshal(in)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	if err := proto.Unmarshal(raw, out); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	if !proto.Equal(in, out) {
		t.Fatalf("round trip changed the message:\n in: %v\nout: %v", in, out)
	}
}
