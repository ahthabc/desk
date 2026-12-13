package control

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"encoding/hex"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
	"desk/server/internal/relay"
	"github.com/coder/websocket"
	"google.golang.org/protobuf/proto"
)

func controllerDial(t *testing.T, s *Server, token string) *websocket.Conn {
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
	ws, _, err := websocket.Dial(ctx, server.URL+"/signal/controller", &websocket.DialOptions{HTTPClient: server.Client()})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		ws.CloseNow()
		select {
		case <-done:
		case <-time.After(5 * time.Second):
			t.Error("controller handler did not stop")
		}
	})
	if token != "" {
		signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_ControllerAuth{
			ControllerAuth: &deskv1.ControllerAuth{AccessToken: token},
		}})
	}
	return ws
}

type controllerFixture struct {
	s                   *Server
	id, deviceID, token string
	key                 ed25519.PrivateKey
	agent               *websocket.Conn
	req                 *deskv1.SignalMessage
}

func newControllerFixture(t *testing.T, s *Server) controllerFixture {
	t.Helper()
	u := seedUser(t, s, "remote-user", "user")
	token := accessFor(t, s, u)
	deviceID, key := signalDevice(t, s, "active")
	policy := Policy{ID: randomID(), Name: "allow desktop", SubjectType: "user", SubjectID: u.ID, TargetType: "device", TargetID: deviceID, Permission: "control"}
	if err := s.DB.Create(&policy).Error; err != nil {
		t.Fatal(err)
	}
	agent, _ := signalAuth(t, s, deviceID, key)
	out := request(t, s, "POST", "/api/client/sessions", token, map[string]string{
		"deviceId": deviceID, "permission": "control", "controllerPubkey": testDevicePublicKey(t),
	}, 200)
	st := out["ticket"].(map[string]any)
	raw, _ := hex.DecodeString(st["ticket"].(string))
	sig, _ := hex.DecodeString(st["signature"].(string))
	req := &deskv1.SignalMessage{Body: &deskv1.SignalMessage_ConnectRequest{ConnectRequest: &deskv1.ConnectRequest{
		Ticket:     &deskv1.SignedTicket{Ticket: raw, Signature: sig},
		Candidates: []string{"192.168.1.1:40000", "[::1]:443"}, RelayAddr: "malicious.example:1234",
	}}}
	return controllerFixture{s, out["sessionId"].(string), deviceID, token, key, agent, req}
}

func (f controllerFixture) connect(t *testing.T, relay string) *websocket.Conn {
	t.Helper()
	ws := controllerDial(t, f.s, f.token)
	signalWrite(t, ws, f.req)
	want := proto.CloneOf(f.req.GetConnectRequest())
	want.RelayAddr = relay
	if got := signalRead(t, f.agent).GetConnectRequest(); !proto.Equal(got, want) {
		t.Fatalf("forwarded request %v, want %v", got, want)
	}
	return ws
}

func connectReply(id string, reason deskv1.Reason, candidates ...string) *deskv1.SignalMessage {
	return &deskv1.SignalMessage{Body: &deskv1.SignalMessage_ConnectResponse{ConnectResponse: &deskv1.ConnectResponse{
		SessionId: id, Accepted: reason == 0, Reason: reason, Candidates: candidates,
	}}}
}

func requestRelay(t *testing.T, ws *websocket.Conn, id string) {
	t.Helper()
	signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_RelayRequest{RelayRequest: &deskv1.RelayRequest{SessionId: id}}})
}

func TestControllerSignalLAN(t *testing.T) {
	f := newControllerFixture(t, testServer(t))
	ws := f.connect(t, "")
	wrong, key := signalDevice(t, f.s, "active")
	other, _ := signalAuth(t, f.s, wrong, key)
	signalWrite(t, other, connectReply(f.id, deskv1.Reason_REASON_DEVICE_BUSY))
	signalWrite(t, other, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionReport{SessionReport: &deskv1.SessionReport{}}})
	if signalRead(t, other).GetSessionVerdict() == nil {
		t.Fatal("missing report verdict")
	}
	reply := connectReply(f.id, 0, "127.0.0.1:3210")
	signalWrite(t, f.agent, reply)
	if got := signalRead(t, ws); !proto.Equal(got, reply) {
		t.Fatal("wrong controller reply", got)
	}
	requestRelay(t, ws, f.id)
	if got := signalRead(t, ws); !proto.Equal(got, connectReply(f.id, deskv1.Reason_REASON_CONNECT_FAILED)) {
		t.Fatal("unexpected relay without configuration", got)
	}
}

func TestControllerSignalRejections(t *testing.T) {
	f := newControllerFixture(t, testServer(t))
	missing := controllerDial(t, f.s, "")
	signalWrite(t, missing, f.req)
	signalClosed(t, missing)
	signalClosed(t, controllerDial(t, f.s, "invalid"))
	admin := accessFor(t, f.s, seedUser(t, f.s, "manager", "admin"))
	signalClosed(t, controllerDial(t, f.s, admin))
	other := accessFor(t, f.s, seedUser(t, f.s, "other", "user"))
	reject := func(token string, req *deskv1.SignalMessage, reason deskv1.Reason) {
		t.Helper()
		ws := controllerDial(t, f.s, token)
		signalWrite(t, ws, req)
		if got := signalRead(t, ws).GetConnectResponse(); got.GetAccepted() || got.GetReason() != reason {
			t.Fatalf("got %v want %v", got, reason)
		}
	}
	reject(other, f.req, deskv1.Reason_REASON_NOT_AUTHORIZED)
	bad := proto.CloneOf(f.req)
	bad.GetConnectRequest().Ticket.Signature[0] ^= 1
	reject(f.token, bad, deskv1.Reason_REASON_TICKET_INVALID)
	for _, addr := range []string{"example.org:1234", "[::]:1234", "224.0.0.1:10", "127.0.0.1:0", "255.255.255.255:443"} {
		bad = proto.CloneOf(f.req)
		bad.GetConnectRequest().Candidates = []string{addr}
		reject(f.token, bad, deskv1.Reason_REASON_CONNECT_FAILED)
	}
	bad = proto.CloneOf(f.req)
	for range 31 {
		bad.GetConnectRequest().Candidates = append(bad.GetConnectRequest().Candidates, "127.0.0.1:1234")
	}
	reject(f.token, bad, deskv1.Reason_REASON_CONNECT_FAILED)
	request(t, f.s, "POST", "/api/admin/sessions/"+f.id+"/terminate", admin, nil, 200)
	reject(f.token, f.req, deskv1.Reason_REASON_REVOKED)
	if signalRead(t, f.agent).GetRevoke().GetSessionId() != f.id {
		t.Fatal("an invalid request reached device")
	}
}

func TestControllerSignalDeviceReplacement(t *testing.T) {
	f := newControllerFixture(t, testServer(t))
	ws := f.connect(t, "")
	duplicate := controllerDial(t, f.s, f.token)
	signalWrite(t, duplicate, f.req)
	if got := signalRead(t, duplicate).GetConnectResponse(); got.GetReason() != deskv1.Reason_REASON_TICKET_INVALID {
		t.Fatal("duplicate controller stole session", got)
	}
	f.agent, _ = signalAuth(t, f.s, f.deviceID, f.key)
	if got := signalRead(t, ws).GetConnectResponse(); got.GetReason() != deskv1.Reason_REASON_DEVICE_OFFLINE {
		t.Fatal("old device still owns pending request", got)
	}
	next := f.connect(t, "")
	refused := connectReply(f.id, deskv1.Reason_REASON_DEVICE_BUSY)
	signalWrite(t, f.agent, refused)
	if got := signalRead(t, next); !proto.Equal(got, refused) {
		t.Fatal("lost device rejection", got)
	}
}

func TestControllerSignalRelay(t *testing.T) {
	for _, state := range []string{"issued", "reserved", "revoked", "wrong-session", "established", "policy-removed"} {
		t.Run(state, func(t *testing.T) {
			dir := t.TempDir()
			path := filepath.Join(dir, "desk.yaml")
			const addr = "relay.test:443"
			const secret = " relay key for desk test "
			if err := os.WriteFile(path, []byte("data_dir: "+filepath.Join(dir, "data")+"\norigin: https://desk.test\ntls: {cert: cert, key: key}\nrelays: [{address: '"+addr+"', secret: '"+secret+"'}, {address: other.test:443, secret: other}]\n"), 0600); err != nil {
				t.Fatal(err)
			}
			cfg, err := LoadConfig(path)
			if err != nil {
				t.Fatal(err)
			}
			s, err := OpenServer(cfg, true)
			if err != nil {
				t.Fatal(err)
			}
			db, _ := s.DB.DB()
			t.Cleanup(func() { db.Close() })
			s.Now = func() time.Time { return time.Unix(1800000000, 0) }
			f := newControllerFixture(t, s)
			ws := f.connect(t, addr)
			if state == "reserved" || state == "established" {
				signalWrite(t, f.agent, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionEvent{SessionEvent: &deskv1.SessionEvent{SessionId: f.id, AtMs: s.Now().UnixMilli(), Type: eventReserved}}})
				if ack := signalRead(t, f.agent).GetSessionEventAck(); ack.GetType() != eventReserved || ack.GetRejectReason() != 0 {
					t.Fatal(ack)
				}
			}
			signalWrite(t, f.agent, connectReply(f.id, 0))
			if !signalRead(t, ws).GetConnectResponse().GetAccepted() {
				t.Fatal("device acceptance lost")
			}
			id := f.id
			var reason deskv1.Reason
			switch state {
			case "revoked":
				admin := accessFor(t, s, seedUser(t, s, "ops", "admin"))
				request(t, s, "POST", "/api/admin/sessions/"+id+"/terminate", admin, nil, 200)
				reason = deskv1.Reason_REASON_REVOKED
			case "wrong-session":
				id = randomID()
				reason = deskv1.Reason_REASON_NOT_AUTHORIZED
			case "policy-removed":
				if err := s.DB.Where("target_id = ?", f.deviceID).Delete(&Policy{}).Error; err != nil {
					t.Fatal(err)
				}
				reason = deskv1.Reason_REASON_NOT_AUTHORIZED
			case "established":
				if err := s.recordEvent(f.deviceID, &deskv1.SessionEvent{SessionId: f.id, AtMs: s.Now().UnixMilli(), Type: eventEstablished, Path: deskv1.ConnectionPath_CONNECTION_PATH_DIRECT}); err != nil {
					t.Fatal(err)
				}
				reason = deskv1.Reason_REASON_TICKET_INVALID
			}
			requestRelay(t, ws, id)
			msg := signalRead(t, ws)
			if reason != 0 {
				if got := msg.GetConnectResponse(); got.GetReason() != reason || got.GetAccepted() {
					t.Fatalf("unexpected relay result %v, want %v", msg, reason)
				}
				return
			}
			controller, device := msg.GetRelayInfo(), signalRead(t, f.agent).GetRelayInfo()
			if controller.GetChannelId() == 0 || controller.GetChannelId() != device.GetChannelId() {
				t.Fatal("unpaired channel")
			}
			for side, info := range []*deskv1.RelayInfo{controller, device} {
				expiry := s.Now().UnixMilli() + 30000
				if info.SessionId != f.id || info.ExpiresAtMs != expiry || info.Side != uint32(side) || !bytes.Equal(info.BindToken, relay.BindToken(secret, controller.ChannelId, byte(side), expiry)) {
					t.Fatal("wrong relay binding for side", side)
				}
			}
		})
	}
}

func TestSignalShutdown(t *testing.T) {
	s := testServer(t)
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	server := httptest.NewTLSServer(s.HandlerWithContext(ctx))
	defer server.Close()
	dial := func(role string) *websocket.Conn {
		t.Helper()
		ws, _, err := websocket.Dial(t.Context(), server.URL+"/signal/"+role, &websocket.DialOptions{HTTPClient: server.Client()})
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { ws.CloseNow() })
		return ws
	}
	controller, device := dial("controller"), dial("device")
	id, key := signalDevice(t, s, "active")
	signalWrite(t, device, signalCredentials(id, key, signalRead(t, device).GetChallenge().Nonce))
	if signalRead(t, device).GetAuthOk() == nil {
		t.Fatal("missing device authentication")
	}
	cancel()
	signalClosed(t, controller)
	signalClosed(t, device)
	if s.Online(id) {
		t.Fatal("stale online device after shutdown")
	}
}

func TestControllerSignalAuthorizationWindow(t *testing.T) {
	s := testServer(t)
	start := s.Now().UnixMilli()
	var clock atomic.Int64
	clock.Store(start)
	s.Now = func() time.Time { return time.UnixMilli(clock.Load()) }
	f := newControllerFixture(t, s)
	reject := func(reason deskv1.Reason) {
		t.Helper()
		ws := controllerDial(t, s, f.token)
		signalWrite(t, ws, f.req)
		if got := signalRead(t, ws); !proto.Equal(got, connectReply(f.id, reason)) {
			t.Fatal("unexpected controller verdict", got)
		}
	}
	clock.Store(start + 90001)
	reject(deskv1.Reason_REASON_TICKET_INVALID)
	clock.Store(start + 90000)
	ws := f.connect(t, "")
	signalWrite(t, f.agent, connectReply(f.id, 0, "[ff02::1]:99"))
	if got := signalRead(t, ws).GetConnectResponse(); got.GetReason() != deskv1.Reason_REASON_CONNECT_FAILED {
		t.Fatal("bad device candidate was forwarded", got)
	}
	signalClosed(t, ws)
	if err := s.recordEvent(f.deviceID, &deskv1.SessionEvent{SessionId: f.id, Type: eventReserved, AtMs: clock.Load()}); err != nil {
		t.Fatal(err)
	}
	reject(deskv1.Reason_REASON_TICKET_INVALID)
}

func TestControllerSignalRevokeAndRetry(t *testing.T) {
	f := newControllerFixture(t, testServer(t))
	admin := accessFor(t, f.s, seedUser(t, f.s, "ops", "admin"))
	t.Run("disconnect before response", func(t *testing.T) { f.connect(t, "").CloseNow() })
	ws := f.connect(t, "")
	request(t, f.s, "POST", "/api/admin/sessions/"+f.id+"/terminate", admin, nil, 200)
	if got := signalRead(t, ws); !proto.Equal(got, connectReply(f.id, deskv1.Reason_REASON_REVOKED)) {
		t.Fatal("revocation did not cancel pending request", got)
	}
	if got := signalRead(t, f.agent).GetRevoke(); got.GetSessionId() != f.id {
		t.Fatal("revocation did not reach device", got)
	}
}

func TestControllerSignalRelayAfterReservationDeadline(t *testing.T) {
	s := testServer(t)
	s.relayAddrs = []string{"relay.test:443"}
	s.relaySecrets = map[string]string{"relay.test:443": "test relay key"}
	var clock atomic.Int64
	clock.Store(s.Now().UnixMilli())
	s.Now = func() time.Time { return time.UnixMilli(clock.Load()) }
	f := newControllerFixture(t, s)
	ws := f.connect(t, "relay.test:443")
	if err := s.recordEvent(f.deviceID, &deskv1.SessionEvent{SessionId: f.id, Type: eventReserved, AtMs: clock.Load()}); err != nil {
		t.Fatal(err)
	}
	signalWrite(t, f.agent, connectReply(f.id, 0))
	if !signalRead(t, ws).GetConnectResponse().GetAccepted() {
		t.Fatal("missing accepted reply")
	}
	clock.Add(30001)
	requestRelay(t, ws, f.id)
	if got := signalRead(t, ws); !proto.Equal(got, connectReply(f.id, deskv1.Reason_REASON_TICKET_INVALID)) {
		t.Fatal("relay allocated outside the handshake window", got.GetRelayInfo() != nil)
	}
}

func TestControllerSignalDisabledBetweenIssueAndConnect(t *testing.T) {
	s := testServer(t)
	f := newControllerFixture(t, s)
	admin := accessFor(t, s, seedUser(t, s, "ops", "admin"))
	row := eventRow(t, s, f.id)
	request(t, s, "PATCH", "/api/admin/users/"+row.UserID, admin, map[string]bool{"disabled": true}, 200)
	signalClosed(t, controllerDial(t, s, f.token))
	if got := signalRead(t, f.agent).GetRevoke(); got.GetSessionId() != f.id {
		t.Fatal("disabled account kept a live ticket")
	}
	if got := eventRow(t, s, f.id); got.Reason != "REVOKED" || !got.terminal() {
		t.Fatal("issued session is still authorized")
	}
}
