package main

import (
	"context"
	"crypto/ed25519"
	"errors"
	"fmt"
	"time"

	pb "desk/server/internal/pb/desk/v1"
	"github.com/coder/websocket"
	"google.golang.org/protobuf/proto"
)

// 信令按步骤收发。Challenge 和 Revoke 由服务端主动推送。
func exchange(ctx context.Context, ws *websocket.Conn, send *pb.SignalMessage) (*pb.SignalMessage, error) {
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	if send != nil {
		raw, err := proto.Marshal(send)
		if err != nil {
			return nil, err
		}
		if err := ws.Write(ctx, websocket.MessageBinary, raw); err != nil {
			return nil, err
		}
	}
	kind, raw, err := ws.Read(ctx)
	if err != nil {
		return nil, err
	}
	var m pb.SignalMessage
	if kind != websocket.MessageBinary || proto.Unmarshal(raw, &m) != nil {
		return nil, errors.New("expected a binary SignalMessage")
	}
	return &m, nil
}

func authenticate(ctx context.Context, ws *websocket.Conn, id string, key ed25519.PrivateKey) (int64, error) {
	m, err := exchange(ctx, ws, nil)
	if err != nil {
		return 0, fmt.Errorf("Challenge: %w", err)
	}
	c := m.GetChallenge()
	if len(c.GetNonce()) != 32 || c.ServerTimeMs <= 0 {
		return 0, errors.New("invalid Challenge")
	}
	auth := &pb.DeviceAuth{DeviceId: id, Signature: ed25519.Sign(key, append([]byte("desk-signal-v1"), c.Nonce...))}
	m, err = exchange(ctx, ws, &pb.SignalMessage{Body: &pb.SignalMessage_DeviceAuth{DeviceAuth: auth}})
	if err != nil {
		return 0, fmt.Errorf("DeviceAuth: %w", err)
	}
	ok := m.GetAuthOk()
	if ok.GetDeviceState() != pb.DeviceState_DEVICE_STATE_ACTIVE || ok.ServerTimeMs <= 0 {
		return 0, errors.New("expected active AuthOk")
	}
	m, err = exchange(ctx, ws, &pb.SignalMessage{Body: &pb.SignalMessage_SessionReport{SessionReport: &pb.SessionReport{}}})
	if err != nil {
		return 0, fmt.Errorf("initial SessionReport: %w", err)
	}
	if verdict := m.GetSessionVerdict(); verdict == nil || len(verdict.Verdicts) != 0 {
		return 0, errors.New("expected empty initial SessionVerdict")
	}
	return ok.ServerTimeMs, nil
}

func event(ctx context.Context, ws *websocket.Conn, e *pb.SessionEvent) error {
	m, err := exchange(ctx, ws, &pb.SignalMessage{Body: &pb.SignalMessage_SessionEvent{SessionEvent: e}})
	if err != nil {
		return fmt.Errorf("%s: %w", e.Type, err)
	}
	return checkEventAck(e, m.GetSessionEventAck())
}

func checkEventAck(e *pb.SessionEvent, ack *pb.SessionEventAck) error {
	if ack == nil || ack.GetSessionId() != e.SessionId || ack.GetType() != e.Type {
		return fmt.Errorf("missing SessionEventAck for %s", e.Type)
	}
	if ack.RejectReason != 0 {
		return fmt.Errorf("%s rejected: %s", e.Type, ack.RejectReason)
	}
	return nil
}

// 模拟被控端上报状态，不建立桌面通道。
func (a api) revoke(ctx context.Context, ws *websocket.Conn, admin, deviceID, id string) error {
	reserve := &pb.SessionEvent{SessionId: id, Type: pb.SessionEventType_SESSION_EVENT_TYPE_RESERVED, AtMs: time.Now().UnixMilli()}
	if err := event(ctx, ws, reserve); err != nil {
		return err
	}
	start := &pb.SessionEvent{SessionId: id, Type: pb.SessionEventType_SESSION_EVENT_TYPE_ESTABLISHED,
		AtMs: time.Now().UnixMilli(), Path: pb.ConnectionPath_CONNECTION_PATH_DIRECT}
	if err := event(ctx, ws, start); err != nil {
		return err
	}
	report := &pb.SessionReport{Sessions: []*pb.ReportedSession{{SessionId: id, State: pb.ReportedState_REPORTED_STATE_ESTABLISHED}}}
	m, err := exchange(ctx, ws, &pb.SignalMessage{Body: &pb.SignalMessage_SessionReport{SessionReport: report}})
	if err != nil {
		return fmt.Errorf("SessionReport: %w", err)
	}
	verdicts := m.GetSessionVerdict().GetVerdicts()
	if len(verdicts) != 1 || verdicts[0].SessionId != id || !verdicts[0].Proceed {
		return errors.New("missing authorization for established session")
	}
	if err := a.request(ctx, "POST", "/api/admin/sessions/"+id+"/terminate", admin, nil, nil, 200); err != nil {
		return err
	}
	m, err = exchange(ctx, ws, nil)
	if err != nil {
		return fmt.Errorf("Revoke: %w", err)
	}
	if revoked := m.GetRevoke(); revoked.GetSessionId() != id || revoked.GetReason() != pb.Reason_REASON_REVOKED {
		return errors.New("missing session revocation")
	}
	end := &pb.SessionEvent{SessionId: id, Type: pb.SessionEventType_SESSION_EVENT_TYPE_ENDED,
		AtMs: time.Now().UnixMilli(), Reason: pb.Reason_REASON_REVOKED}
	if err := event(ctx, ws, end); err != nil {
		return err
	}
	var page struct {
		Items []struct {
			ID, State, Reason, Path             string
			StartedAtMS, EndedAtMS, RevokedAtMS int64
		}
	}
	if err := a.request(ctx, "GET", "/api/admin/sessions?deviceId="+deviceID, admin, nil, &page, 200); err != nil {
		return err
	}
	if len(page.Items) != 1 {
		return errors.New("expected a single session audit record")
	}
	row := page.Items[0]
	if row.ID != id || row.State != "ended" || row.Reason != "REVOKED" || row.Path != "direct" ||
		row.RevokedAtMS <= 0 || row.StartedAtMS != start.AtMs || row.EndedAtMS != end.AtMs {
		return errors.New("inconsistent session audit record")
	}
	return nil
}
