package main

import (
	"crypto/ed25519"
	"crypto/rand"
	"crypto/tls"
	"encoding/hex"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	deskv1 "desk/server/internal/pb/desk/v1"
	"desk/server/internal/ticket"
)

func TestLocalClientRequiresThisRunsCertificate(t *testing.T) {
	dir := t.TempDir()
	client, _, err := localClient(dir, "127.0.0.1")
	if err != nil {
		t.Fatal(err)
	}
	pair, err := tls.LoadX509KeyPair(filepath.Join(dir, "cert.pem"), filepath.Join(dir, "key.pem"))
	if err != nil {
		t.Fatal(err)
	}
	s := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/redirect":
			http.Redirect(w, r, "/", http.StatusTemporaryRedirect)
		case "/login":
			w.WriteHeader(http.StatusUnauthorized)
			io.WriteString(w, `{"code":401,"message":"sensitive-token"}`)
		case "/sessions":
			w.WriteHeader(http.StatusForbidden)
			io.WriteString(w, `{"code":403,"data":{"ticket":"sensitive-token"}}`)
		default:
			io.WriteString(w, `{"code":0,"data":{"id":"device"}}`)
		}
	}))
	s.TLS = &tls.Config{Certificates: []tls.Certificate{pair}}
	s.StartTLS()
	defer s.Close()
	a := api{http: client, origin: s.URL}
	var row struct{ ID string }
	if err := a.request(t.Context(), "GET", "/", "", nil, &row, 200); err != nil || row.ID != "device" {
		t.Fatalf("request using local certificate failed: %v", err)
	}
	if err := a.request(t.Context(), "GET", "/redirect", "", nil, nil, 200); err == nil {
		t.Fatal("client followed a redirect")
	}
	if err := a.request(t.Context(), "POST", "/login", "", nil, nil, 200); err == nil || strings.Contains(err.Error(), "sensitive-token") {
		t.Fatal("client accepted a denial or exposed the response")
	}
	if err := a.request(t.Context(), "POST", "/sessions", "", nil, nil, 403); err == nil || strings.Contains(err.Error(), "sensitive-token") {
		t.Fatal("denied session still returned a ticket")
	}
	a.http, _, err = localClient(t.TempDir(), "127.0.0.1")
	if err != nil {
		t.Fatal(err)
	}
	if err := a.request(t.Context(), "GET", "/", "", nil, nil, 200); err == nil {
		t.Fatal("client trusted another run's certificate")
	}
}

func TestTicketBindsControllerAndRustOutput(t *testing.T) {
	_, key, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	signer, err := ticket.NewSignerFromSeed(key.Seed())
	if err != nil {
		t.Fatal(err)
	}
	controller, _, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	signed, err := signer.Sign(&deskv1.SessionTicket{
		TicketId: make([]byte, 16), SessionId: "s", UserId: "u", Username: "alice", DeviceId: "d",
		ControllerPubkey: controller, Permission: deskv1.Permission_PERMISSION_CONTROL, IssuedAtMs: 1000, ExpiresAtMs: 61000,
	})
	if err != nil {
		t.Fatal(err)
	}
	device := enrollment{DeviceID: "d", KeyID: signer.KeyID(), TicketPublicKey: hex.EncodeToString(signer.PublicKey())}
	result := issuedSession{SessionID: "s"}
	result.Ticket.Ticket = hex.EncodeToString(signed.Ticket)
	result.Ticket.Signature = hex.EncodeToString(signed.Signature)
	const output = "session_id=s\nuser_id=u\nusername=alice\ndevice_id=d\npermission=control\nissued_at_ms=1000\nexpires_at_ms=61000\nreconnect_of=\n"
	if err := result.check(device, "u", controller, output); err != nil {
		t.Fatal(err)
	}
	for _, field := range strings.Split(strings.TrimSuffix(output, "\n"), "\n") {
		if err := result.check(device, "u", controller, strings.Replace(output, field, field+"x", 1)); err == nil {
			t.Errorf("ignored inconsistent %s", field)
		}
	}
	if err := result.check(device, "u", signer.PublicKey(), output); err == nil {
		t.Fatal("accepted another controller's ticket")
	}
	result.Ticket.Signature = strings.Repeat("00", ed25519.SignatureSize)
	if err := result.check(device, "u", controller, output); err == nil {
		t.Fatal("accepted bad signature")
	}
}

func TestCheckEventAck(t *testing.T) {
	e := &deskv1.SessionEvent{SessionId: "s1", Type: deskv1.SessionEventType_SESSION_EVENT_TYPE_ESTABLISHED}
	ack := &deskv1.SessionEventAck{SessionId: e.SessionId, Type: e.Type}
	if err := checkEventAck(e, ack); err != nil {
		t.Fatal(err)
	}
	for _, reason := range []deskv1.SessionEventRejectReason{deskv1.SessionEventRejectReason_SESSION_EVENT_REJECT_REASON_INVALID_EVENT, 99} {
		ack.RejectReason = reason
		if err := checkEventAck(e, ack); err == nil || !strings.Contains(err.Error(), reason.String()) {
			t.Fatalf("expected rejection %s, got %v", reason, err)
		}
	}
}

func TestNetworkCertificateMatchesServer(t *testing.T) {
	dir := t.TempDir()
	_, cert, err := localClient(dir, "192.0.2.1")
	if err != nil {
		t.Fatal(err)
	}
	pair, err := tls.LoadX509KeyPair(filepath.Join(dir, "cert.pem"), filepath.Join(dir, "key.pem"))
	if err != nil {
		t.Fatal(err)
	}
	if hex.EncodeToString(pair.Certificate[0]) != cert || pair.Leaf.VerifyHostname("192.0.2.1") != nil {
		t.Fatal("peer trust root does not match server")
	}
}
