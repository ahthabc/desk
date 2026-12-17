package control

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
	"github.com/coder/websocket"
	"google.golang.org/protobuf/proto"
	"gorm.io/gorm"
)

func signalDial(t *testing.T, s *Server) (*websocket.Conn, *deskv1.Challenge) {
	t.Helper()
	done := make(chan struct{})
	handler := s.Handler()
	server := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		defer close(done)
		handler.ServeHTTP(w, r)
	}))
	t.Cleanup(server.Close)
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	ws, _, err := websocket.Dial(ctx, server.URL+"/signal/device", &websocket.DialOptions{HTTPClient: server.Client()})
	if err != nil {
		t.Fatal(err)
	}
	// httptest 不等待已升级的连接，先确保断线清理结束，再关闭测试数据库。
	t.Cleanup(func() {
		ws.CloseNow()
		select {
		case <-done:
		case <-time.After(5 * time.Second):
			t.Error("device signal handler did not stop")
		}
	})
	c := signalRead(t, ws).GetChallenge()
	if len(c.GetNonce()) != 32 || c.GetServerTimeMs() != s.Now().UnixMilli() {
		t.Fatalf("unexpected challenge %v", c)
	}
	return ws, c
}

func signalWrite(t *testing.T, ws *websocket.Conn, m *deskv1.SignalMessage) {
	t.Helper()
	raw, err := proto.Marshal(m)
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	if err := ws.Write(ctx, websocket.MessageBinary, raw); err != nil {
		t.Fatal(err)
	}
}

func signalRead(t *testing.T, ws *websocket.Conn) *deskv1.SignalMessage {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	kind, raw, err := ws.Read(ctx)
	if err != nil || kind != websocket.MessageBinary {
		t.Fatalf("read device signal: type=%v err=%v", kind, err)
	}
	var m deskv1.SignalMessage
	if err := proto.Unmarshal(raw, &m); err != nil {
		t.Fatal(err)
	}
	return &m
}

func signalClosed(t *testing.T, ws *websocket.Conn) {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	if _, raw, err := ws.Read(ctx); err == nil || errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("expected disconnect, got %x %v", raw, err)
	}
}

func signalCredentials(id string, key ed25519.PrivateKey, nonce []byte) *deskv1.SignalMessage {
	sig := ed25519.Sign(key, append([]byte("desk-signal-v1"), nonce...))
	return &deskv1.SignalMessage{Body: &deskv1.SignalMessage_DeviceAuth{
		DeviceAuth: &deskv1.DeviceAuth{DeviceId: id, Signature: sig},
	}}
}

func signalAuth(t *testing.T, s *Server, id string, key ed25519.PrivateKey) (*websocket.Conn, *deskv1.SignalMessage) {
	t.Helper()
	ws, c := signalDial(t, s)
	signalWrite(t, ws, signalCredentials(id, key, c.Nonce))
	return ws, signalRead(t, ws)
}

func signalDevice(t *testing.T, s *Server, state string) (string, ed25519.PrivateKey) {
	t.Helper()
	pub, key, err := ed25519.GenerateKey(nil)
	if err != nil {
		t.Fatal(err)
	}
	d := Device{ID: randomID(), State: state, PublicKey: hex.EncodeToString(pub)}
	if err := s.DB.Create(&d).Error; err != nil {
		t.Fatal(err)
	}
	return d.ID, key
}

func TestDeviceSignalAuthentication(t *testing.T) {
	s := testServer(t)
	id, key := signalDevice(t, s, "active")
	disabled, other := signalDevice(t, s, "disabled")
	for _, tc := range []struct {
		id     string
		key    ed25519.PrivateKey
		reason deskv1.AuthRejectReason
	}{
		{randomID(), key, deskv1.AuthRejectReason_AUTH_REJECT_REASON_UNKNOWN_DEVICE},
		{disabled, other, deskv1.AuthRejectReason_AUTH_REJECT_REASON_DISABLED},
		{id, other, deskv1.AuthRejectReason_AUTH_REJECT_REASON_BAD_SIGNATURE},
	} {
		ws, msg := signalAuth(t, s, tc.id, tc.key)
		if msg.GetAuthRejected().GetReason() != tc.reason || s.Online(tc.id) {
			t.Fatalf("unexpected result for %v: %v", tc.reason, msg)
		}
		signalClosed(t, ws)
	}

	ws, c := signalDial(t, s)
	auth := signalCredentials(id, key, c.Nonce)
	signalWrite(t, ws, auth)
	ok := signalRead(t, ws).GetAuthOk()
	if ok.GetDeviceState() != deskv1.DeviceState_DEVICE_STATE_ACTIVE || ok.GetServerTimeMs() != s.Now().UnixMilli() || !s.Online(id) {
		t.Fatalf("AuthOk %v online=%v", ok, s.Online(id))
	}
	replay, second := signalDial(t, s)
	if bytes.Equal(second.Nonce, c.Nonce) {
		t.Fatal("reused challenge")
	}
	signalWrite(t, replay, auth)
	rejected := signalRead(t, replay).GetAuthRejected()
	if rejected.GetReason() != deskv1.AuthRejectReason_AUTH_REJECT_REASON_BAD_SIGNATURE || !s.Online(id) {
		t.Fatalf("replay rejection %v online=%v", rejected, s.Online(id))
	}
	signalClosed(t, replay)
	signalWrite(t, ws, auth)
	signalClosed(t, ws)
}

func TestDeviceSignalApproval(t *testing.T) {
	s := testServer(t)
	id, key := signalDevice(t, s, "pending")
	admin := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	ws, msg := signalAuth(t, s, id, key)
	if msg.GetAuthOk().GetDeviceState() != deskv1.DeviceState_DEVICE_STATE_PENDING || !s.Online(id) || s.Connectable(id) {
		t.Fatalf("pending auth %v online=%v", msg, s.Online(id))
	}
	path := "/api/admin/devices/" + id
	request(t, s, "POST", path+"/approve", admin, nil, 200)
	if signalRead(t, ws).GetDeviceApproved() == nil || !s.Online(id) || !s.Connectable(id) {
		t.Fatal("approval did not promote pending connection")
	}
	request(t, s, "POST", path+"/disable", admin, nil, 200)
	signalClosed(t, ws)
	if s.Online(id) {
		t.Fatal("disabled device stayed online")
	}
	request(t, s, "POST", path+"/enable", admin, nil, 200)
	ws, msg = signalAuth(t, s, id, key)
	if msg.GetAuthOk().GetDeviceState() != deskv1.DeviceState_DEVICE_STATE_ACTIVE || !s.Online(id) {
		t.Fatalf("enabled device could not reconnect: %v", msg)
	}
	request(t, s, "DELETE", path, admin, nil, 200)
	signalClosed(t, ws)
	_, msg = signalAuth(t, s, id, key)
	if msg.GetAuthRejected().GetReason() != deskv1.AuthRejectReason_AUTH_REJECT_REASON_UNKNOWN_DEVICE || s.Online(id) {
		t.Fatalf("unexpected response after deletion: %v", msg)
	}
}

func TestDeviceSignalReplacementAndStatus(t *testing.T) {
	s := testServer(t)
	var now atomic.Int64
	now.Store(s.Now().UnixMilli())
	s.Now = func() time.Time { return time.UnixMilli(now.Load()) }
	id, key := signalDevice(t, s, "active")
	lastOnline := func() int64 {
		t.Helper()
		var row Device
		if err := s.DB.Take(&row, "id = ?", id).Error; err != nil {
			t.Fatal(err)
		}
		return row.LastOnlineMS
	}
	old, _ := signalAuth(t, s, id, key)
	if lastOnline() != now.Load() {
		t.Fatal("missing online timestamp")
	}
	now.Add(40_000)
	status := &deskv1.AgentStatus{
		UnavailableReason:    deskv1.Reason_REASON_PERMISSION_NOT_GRANTED,
		MacosScreenRecording: deskv1.MacosPermissionStatus_MACOS_PERMISSION_STATUS_DENIED,
		MacosAccessibility:   deskv1.MacosPermissionStatus_MACOS_PERMISSION_STATUS_GRANTED,
	}
	signalWrite(t, old, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_AgentStatus{AgentStatus: status}})
	waitSignal(t, func() bool { return proto.Equal(s.AgentStatus(id), status) })
	if lastOnline() == now.Load() {
		t.Fatal("status changed last online timestamp")
	}
	s.AgentStatus(id).DesktopAvailable = true
	if s.AgentStatus(id).GetDesktopAvailable() {
		t.Fatal("inventory can mutate the connected agent's status")
	}
	current, ok := signalAuth(t, s, id, key)
	signalClosed(t, old)
	s.deviceChanged(id, "disabled") // 先前操作提交后迟到的通知。
	if ok.GetAuthOk() == nil || !s.Online(id) || s.AgentStatus(id) != nil || lastOnline() != now.Load() {
		t.Fatal("stale connection or callback affected replacement")
	}
	now.Add(500)
	current.CloseNow()
	waitSignal(t, func() bool { return !s.Online(id) && lastOnline() == now.Load() })
}

func waitSignal(t *testing.T, ready func() bool) {
	t.Helper()
	deadline := time.Now().Add(2 * time.Second)
	for !ready() {
		if time.Now().After(deadline) {
			t.Fatal("timed out waiting for device state")
		}
		time.Sleep(time.Millisecond)
	}
}

func signalSession(t *testing.T) (*Server, Session, string, *websocket.Conn) {
	t.Helper()
	s, row := stateFixture(t)
	pub, key, err := ed25519.GenerateKey(nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := s.DB.Model(&Device{}).Where("id = ?", row.DeviceID).Update("public_key", hex.EncodeToString(pub)).Error; err != nil {
		t.Fatal(err)
	}
	admin := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	ws, _ := signalAuth(t, s, row.DeviceID, key)
	return s, row, admin, ws
}

func TestDeviceSignalAcknowledgesCommittedEvents(t *testing.T) {
	s, row, admin, ws := signalSession(t)
	event := &deskv1.SessionEvent{SessionId: row.ID, Type: eventReserved, AtMs: row.IssuedAtMS}
	signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionEvent{SessionEvent: event}})
	ack := signalRead(t, ws).GetSessionEventAck()
	if ack.GetRejectReason() != 0 || ack.GetSessionId() != row.ID || ack.GetType() != eventReserved || eventRow(t, s, row.ID).State != "reserved" {
		t.Fatalf("missing durable reservation or mismatched ack %v", ack)
	}
	report := &deskv1.SessionReport{Sessions: []*deskv1.ReportedSession{{SessionId: row.ID, State: deskv1.ReportedState_REPORTED_STATE_RESERVED}}}
	signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionReport{SessionReport: report}})
	verdicts := signalRead(t, ws).GetSessionVerdict().GetVerdicts()
	if len(verdicts) != 1 || verdicts[0].SessionId != row.ID || !verdicts[0].Proceed {
		t.Fatalf("invalid verdicts %v", verdicts)
	}
	request(t, s, "POST", "/api/admin/devices/"+row.DeviceID+"/disable", admin, nil, 200)
	revoked := signalRead(t, ws).GetRevoke()
	if revoked.GetSessionId() != row.ID || revoked.GetReason() != deskv1.Reason_REASON_REVOKED || eventRow(t, s, row.ID).Reason != "REVOKED" {
		t.Fatalf("disable lost revocation before disconnect %v", revoked)
	}
	if s.Online(row.DeviceID) {
		t.Fatal("disabled device still online while collecting final event")
	}
	// 下线后不再确认授权。撤销期间迟到的审计事件仍须按序确认。
	signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionReport{SessionReport: report}})
	other := &deskv1.SessionEvent{SessionId: randomID(), Type: eventReserved, AtMs: row.IssuedAtMS}
	signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionEvent{SessionEvent: other}})
	start := &deskv1.SessionEvent{SessionId: row.ID, Type: eventEstablished, Path: deskv1.ConnectionPath_CONNECTION_PATH_RELAY, AtMs: row.IssuedAtMS + 50}
	end := &deskv1.SessionEvent{SessionId: row.ID, Type: eventEnded, Reason: deskv1.Reason_REASON_REVOKED, AtMs: row.IssuedAtMS + 100}
	// 被拒的结束事件不能提前耗尽撤销后的补报窗口。
	invalidEnd := &deskv1.SessionEvent{SessionId: row.ID, Type: eventEnded, Reason: deskv1.Reason_REASON_REVOKED, AtMs: row.IssuedAtMS - 1}
	signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionEvent{SessionEvent: invalidEnd}})
	ack = signalRead(t, ws).GetSessionEventAck()
	if ack.GetSessionId() != row.ID || ack.GetType() != eventEnded || ack.GetRejectReason() != deskv1.SessionEventRejectReason_SESSION_EVENT_REJECT_REASON_INVALID_EVENT {
		t.Fatalf("missing rejection after disable: %v", ack)
	}
	for _, e := range []*deskv1.SessionEvent{event, start, end} {
		signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionEvent{SessionEvent: e}})
		ack = signalRead(t, ws).GetSessionEventAck()
		if ack.GetRejectReason() != 0 || ack.GetSessionId() != row.ID || ack.GetType() != e.Type {
			t.Fatalf("missing late %v ack after disable %v", e.Type, ack)
		}
	}
	if got := eventRow(t, s, row.ID); got.State != "ended" || got.Reason != "REVOKED" || got.StartedAtMS != start.AtMs || got.Path != "relay" || got.EndedAtMS != end.AtMs {
		t.Fatalf("missing late audit details %+v", got)
	}
	signalClosed(t, ws)
}

// 安全桌面事实走同一条审计通道：入库后确认，重放再确认一次，后台按次序读到。
func TestDeviceSignalAcknowledgesSessionFacts(t *testing.T) {
	s, row, admin, ws := signalSession(t)
	if err := s.DB.Model(&Session{}).Where("id = ?", row.ID).Update("secure_desktop", true).Error; err != nil {
		t.Fatal(err)
	}
	entered := &deskv1.SessionEvent{SessionId: row.ID, Type: eventEntered, AtMs: row.IssuedAtMS + 5_000, Seq: 1, Detail: "Winlogon"}
	for range 2 {
		signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionEvent{SessionEvent: entered}})
		if ack := signalRead(t, ws).GetSessionEventAck(); ack.GetRejectReason() != 0 || ack.GetSessionId() != row.ID || ack.GetType() != eventEntered {
			t.Fatalf("fact not acknowledged %v", ack)
		}
	}
	// 许可收回后，同一会话报不出事实。
	if err := s.DB.Model(&Session{}).Where("id = ?", row.ID).Update("secure_desktop", false).Error; err != nil {
		t.Fatal(err)
	}
	logon := &deskv1.SessionEvent{SessionId: row.ID, Type: eventLogon, AtMs: row.IssuedAtMS + 8_000, Seq: 2, Detail: "alice"}
	signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionEvent{SessionEvent: logon}})
	if ack := signalRead(t, ws).GetSessionEventAck(); ack.GetType() != eventLogon ||
		ack.GetRejectReason() != deskv1.SessionEventRejectReason_SESSION_EVENT_REJECT_REASON_INVALID_EVENT {
		t.Fatalf("a fact without the grant was acknowledged %v", ack)
	}
	_, w := requestWithRecorder(t, s, "GET", "/api/admin/sessions/"+row.ID+"/events", admin, nil, 200)
	var out struct{ Data []map[string]any }
	if err := json.Unmarshal(w.Body.Bytes(), &out); err != nil || len(out.Data) != 1 {
		t.Fatalf("events %v %v", out.Data, err)
	}
	if out.Data[0]["type"] != "SECURE_DESKTOP_ENTERED" || out.Data[0]["detail"] != "Winlogon" || out.Data[0]["seq"] != float64(1) {
		t.Fatalf("event %+v", out.Data[0])
	}
	request(t, s, "GET", "/api/admin/sessions/"+randomID()+"/events", admin, nil, 200)
	request(t, s, "GET", "/api/admin/sessions/not-an-id/events", admin, nil, 400)
	ws.CloseNow()
}

func TestDeviceSignalTerminationThenDisable(t *testing.T) {
	for _, tc := range []string{"prior", "prior-and-current"} {
		t.Run(tc, func(t *testing.T) {
			s, row, admin, ws := signalSession(t)
			request(t, s, "POST", "/api/admin/sessions/"+row.ID+"/terminate", admin, nil, 200)
			if signalRead(t, ws).GetRevoke().GetSessionId() != row.ID {
				t.Fatal("missing terminate notification")
			}
			ids := []string{row.ID}
			if tc == "prior-and-current" {
				next := row
				next.ID = randomID()
				if err := s.DB.Create(&next).Error; err != nil {
					t.Fatal(err)
				}
				ids = append(ids, next.ID)
			}
			request(t, s, "POST", "/api/admin/devices/"+row.DeviceID+"/disable", admin, nil, 200)
			if len(ids) == 2 && signalRead(t, ws).GetRevoke().GetSessionId() != ids[1] {
				t.Fatal("missing disable notification")
			}
			for _, id := range ids {
				failed := &deskv1.SessionEvent{SessionId: id, Type: eventFailed, Reason: deskv1.Reason_REASON_REVOKED, AtMs: row.IssuedAtMS + 100}
				signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionEvent{SessionEvent: failed}})
				ack := signalRead(t, ws).GetSessionEventAck()
				if ack.GetRejectReason() != 0 || ack.GetSessionId() != id || ack.GetType() != eventFailed || eventRow(t, s, id).EndedAtMS != failed.AtMs {
					t.Fatalf("missing final event after disable %v", ack)
				}
			}
			signalClosed(t, ws)
		})
	}
}

func TestDeviceSignalQueuedReports(t *testing.T) {
	s := testServer(t)
	id, key := signalDevice(t, s, "active")
	ws, _ := signalAuth(t, s, id, key)
	var ids [20]string
	func() {
		s.mu.Lock()
		defer s.mu.Unlock()
		for i := range ids {
			ids[i] = randomID()
			report := &deskv1.SessionReport{Sessions: []*deskv1.ReportedSession{{SessionId: ids[i], State: deskv1.ReportedState_REPORTED_STATE_RESERVED}}}
			signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionReport{SessionReport: report}})
		}
		// 模拟耗时的登录操作，给读取协程时间填满有界队列。
		time.Sleep(50 * time.Millisecond)
	}()
	for _, sid := range ids {
		verdicts := signalRead(t, ws).GetSessionVerdict().GetVerdicts()
		if len(verdicts) != 1 || verdicts[0].SessionId != sid || verdicts[0].Proceed {
			t.Fatalf("missing or reordered report for %s: %v", sid, verdicts)
		}
	}
}

func TestDeviceSignalRejectsInvalidMessages(t *testing.T) {
	s := testServer(t)
	id, key := signalDevice(t, s, "active")
	for _, tc := range []struct {
		name string
		kind websocket.MessageType
		raw  []byte
	}{
		{"text", websocket.MessageText, []byte("invalid")},
		{"bad protobuf", websocket.MessageBinary, []byte{0xff}},
		{"too large", websocket.MessageBinary, make([]byte, (64<<10)+1)},
		{"wrong direction", websocket.MessageBinary, []byte{0x72, 0}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ws, _ := signalAuth(t, s, id, key)
			ctx, cancel := context.WithTimeout(t.Context(), 2*time.Second)
			defer cancel()
			if err := ws.Write(ctx, tc.kind, tc.raw); err != nil {
				t.Fatal(err)
			}
			signalClosed(t, ws)
		})
	}
}

func TestDeviceSignalHeartbeat(t *testing.T) {
	s := testServer(t)
	s.hub.interval = 60 * time.Millisecond
	silent, key := signalDevice(t, s, "active")
	ws, _ := signalAuth(t, s, silent, key)
	// 客户端不读帧时不会回应 ping。
	waitSignal(t, func() bool { return !s.Online(silent) })
	signalClosed(t, ws)

	id, key := signalDevice(t, s, "active")
	ws, _ = signalAuth(t, s, id, key)
	s.mu.Lock()
	unlock := time.AfterFunc(5*s.hub.interval, s.mu.Unlock)
	defer func() {
		if unlock.Stop() {
			s.mu.Unlock()
		}
	}()
	report := &deskv1.SessionReport{Sessions: []*deskv1.ReportedSession{
		{SessionId: randomID(), State: deskv1.ReportedState_REPORTED_STATE_RESERVED},
	}}
	signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionReport{SessionReport: report}})
	// 报告在等待数据库锁，收发心跳仍须独立工作。
	if signalRead(t, ws).GetSessionVerdict() == nil || !s.Online(id) {
		t.Fatal("lost responsive device")
	}
}

func TestDeviceSignalBackpressure(t *testing.T) {
	h := newDeviceHub()
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	p := &devicePeer{id: randomID(), active: true, ctx: ctx, cancel: cancel, out: make(chan deviceDelivery, 1)}
	h.peers[p.id] = p
	done := make(chan bool, 1)
	go func() {
		h.revokeBatch(p.id, []string{"established", "reserved", "issued"}, false)
		online := h.online(p.id)
		h.revokeBatch(p.id, []string{"another"}, false)
		done <- online
	}()
	select {
	case online := <-done:
		if !online {
			t.Fatal("a single change exhausted an empty notification queue")
		}
		if h.online(p.id) {
			t.Fatal("saturated device stayed online after a lost revoke")
		}
	case <-time.After(time.Second):
		t.Fatal("saturated device blocked notification")
	}
}

func TestDeviceSignalStaleApprovalCannotPreemptDeletion(t *testing.T) {
	s := testServer(t)
	id, key := signalDevice(t, s, "active")
	ws, _ := signalAuth(t, s, id, key)
	if err := s.DB.Delete(&Device{}, "id = ?", id).Error; err != nil {
		t.Fatal(err)
	}
	// 删除已提交，但审批的回调比删除的撤销通知先运行。
	s.deviceChanged(id, "active")
	sid := randomID()
	s.hub.revokeBatch(id, []string{sid}, true)
	s.deviceChanged(id, "deleted")
	if signalRead(t, ws).GetRevoke().GetSessionId() != sid || s.Online(id) {
		t.Fatal("stale approval lost the deletion's revoke")
	}
}

func TestDeviceSignalRejectedEventsDoNotBlockReplay(t *testing.T) {
	s, row, _, ws := signalSession(t)
	other := row
	other.ID, other.DeviceID = randomID(), randomID()
	if err := s.DB.Create(&other).Error; err != nil {
		t.Fatal(err)
	}
	const invalid = deskv1.SessionEventRejectReason_SESSION_EVENT_REJECT_REASON_INVALID_EVENT
	const unknown = deskv1.SessionEventRejectReason_SESSION_EVENT_REJECT_REASON_UNKNOWN_SESSION
	send := func(e *deskv1.SessionEvent, want deskv1.SessionEventRejectReason) {
		t.Helper()
		signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionEvent{SessionEvent: e}})
		ack := signalRead(t, ws).GetSessionEventAck()
		if ack == nil || ack.SessionId != e.SessionId || ack.Type != e.Type || ack.RejectReason != want {
			t.Fatalf("missing or mismatched ack for %v: %v", e, ack)
		}
	}
	now := row.IssuedAtMS
	send(&deskv1.SessionEvent{SessionId: row.ID, Type: eventReserved, AtMs: now}, 0)
	before := eventRow(t, s, row.ID)
	late := &deskv1.SessionEvent{SessionId: row.ID, Type: eventEstablished, AtMs: now + 30_001, Path: deskv1.ConnectionPath_CONNECTION_PATH_DIRECT}
	send(late, invalid)
	send(late, invalid)
	send(&deskv1.SessionEvent{SessionId: randomID(), Type: eventReserved, AtMs: now}, unknown)
	send(&deskv1.SessionEvent{SessionId: other.ID, Type: eventReserved, AtMs: now}, unknown)
	send(&deskv1.SessionEvent{SessionId: "bad\x00id", Type: eventReserved, AtMs: now}, invalid)
	if eventRow(t, s, row.ID) != before || eventRow(t, s, other.ID) != other {
		t.Fatal("rejected event changed audit data")
	}
	report := &deskv1.SessionReport{Sessions: []*deskv1.ReportedSession{
		{SessionId: row.ID, State: deskv1.ReportedState_REPORTED_STATE_RESERVED},
	}}
	signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionReport{SessionReport: report}})
	if v := signalRead(t, ws).GetSessionVerdict().GetVerdicts(); len(v) != 1 || !v[0].Proceed {
		t.Fatalf("authorization blocked after rejected events: %v", v)
	}
	failed := &deskv1.SessionEvent{SessionId: row.ID, Type: eventFailed, AtMs: now + 31_000, Reason: deskv1.Reason_REASON_CONNECT_FAILED}
	send(failed, 0)
	send(failed, 0)
	if got := eventRow(t, s, row.ID); got.State != "failed" || got.EndedAtMS != failed.AtMs || !s.Online(row.DeviceID) {
		t.Fatalf("lost later event or connection: %+v", got)
	}
}

func TestDeviceSignalDatabaseFailureRetriedWithoutAck(t *testing.T) {
	s := testServer(t)
	id, key := signalDevice(t, s, "active")
	row := Session{ID: randomID(), DeviceID: id, State: "issued", IssuedAtMS: s.Now().UnixMilli()}
	if err := s.DB.Create(&row).Error; err != nil {
		t.Fatal(err)
	}
	var failOnce atomic.Bool
	failOnce.Store(true)
	if err := s.DB.Callback().Update().After("gorm:update").Register("test:fail_session_once", func(tx *gorm.DB) {
		if _, ok := tx.Statement.Dest.(*Session); ok && failOnce.Swap(false) {
			tx.AddError(errors.New("temporary database error"))
		}
	}); err != nil {
		t.Fatal(err)
	}
	msg := &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionEvent{SessionEvent: &deskv1.SessionEvent{
		SessionId: row.ID, Type: eventReserved, AtMs: row.IssuedAtMS,
	}}}
	ws, _ := signalAuth(t, s, id, key)
	signalWrite(t, ws, msg)
	signalClosed(t, ws)
	if failOnce.Load() || eventRow(t, s, row.ID) != row {
		t.Fatal("expected failed write to roll back")
	}
	ws, _ = signalAuth(t, s, id, key)
	signalWrite(t, ws, msg)
	ack := signalRead(t, ws).GetSessionEventAck()
	if ack.GetRejectReason() != 0 || ack.GetSessionId() != row.ID || ack.GetType() != eventReserved || eventRow(t, s, row.ID).State != "reserved" {
		t.Fatalf("replayed event failed: %v", ack)
	}
}
