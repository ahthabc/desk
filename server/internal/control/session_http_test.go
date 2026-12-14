package control

import (
	"context"
	"crypto/ed25519"
	"encoding/hex"
	"errors"
	"fmt"
	"strings"
	"testing"

	deskv1 "desk/server/internal/pb/desk/v1"
	"desk/server/internal/ticket"
	"gorm.io/gorm"
)

func sessionFixture(t *testing.T, s *Server) (User, Device, Policy, string) {
	t.Helper()
	u := seedUser(t, s, "remote-user", "user")
	d := Device{ID: randomID(), Name: "desk-1", State: "active", PublicKey: testDevicePublicKey(t)}
	p := Policy{ID: randomID(), Name: "allow desktop", SubjectType: "user", SubjectID: u.ID, TargetType: "device", TargetID: d.ID, Permission: "control"}
	for _, v := range []any{&d, &p} {
		if err := s.DB.Create(v).Error; err != nil {
			t.Fatal(err)
		}
	}
	return u, d, p, accessFor(t, s, u)
}

func TestSessionIssue(t *testing.T) {
	s := testServer(t)
	u, d, _, token := sessionFixture(t, s)
	const path = "/api/client/sessions"
	in := map[string]string{"deviceId": d.ID, "permission": "control", "controllerPubkey": testDevicePublicKey(t)}
	request(t, s, "POST", path, token, in, 409)
	s.Connectable = func(id string) bool { return id == d.ID }
	out := request(t, s, "POST", path, token, in, 200)
	signed := out["ticket"].(map[string]any)
	raw, err := hex.DecodeString(signed["ticket"].(string))
	if err != nil {
		t.Fatal(err)
	}
	sig, err := hex.DecodeString(signed["signature"].(string))
	if err != nil {
		t.Fatal(err)
	}
	claims, err := ticket.Verify(s.Signer.PublicKey(), &deskv1.SignedTicket{Ticket: raw, Signature: sig})
	if err != nil || claims.SessionId != out["sessionId"] || claims.DeviceId != d.ID || claims.UserId != u.ID || claims.Username != u.Username ||
		claims.Permission != deskv1.Permission_PERMISSION_CONTROL || claims.IssuedAtMs != s.Now().UnixMilli() || claims.ExpiresAtMs != claims.IssuedAtMs+60000 ||
		len(claims.TicketId) != 16 || len(claims.ControllerPubkey) != ed25519.PublicKeySize || hex.EncodeToString(claims.ControllerPubkey) != in["controllerPubkey"] ||
		out["devicePublicKey"] != d.PublicKey || out["relayAddr"] != "" {
		t.Fatal("signed claims or response metadata mismatch", err)
	}
	admin := accessFor(t, s, seedUser(t, s, "audit", "auditor"))
	page := request(t, s, "GET", "/api/admin/sessions?deviceId="+d.ID, admin, nil, 200)
	if page["total"] != float64(1) {
		t.Fatal("missing session audit")
	}
	row := page["items"].([]any)[0].(map[string]any)
	if row["id"] != claims.SessionId || row["username"] != u.Username || row["deviceName"] != d.Name || row["state"] != "issued" || row["controllerIp"] != "192.0.2.1" || row["permission"] != "control" {
		t.Fatal("bad issue snapshot", row)
	}
}

func TestSessionRevocationAndPermissions(t *testing.T) {
	s := testServer(t)
	_, d, p, token := sessionFixture(t, s)
	s.Connectable = func(id string) bool { return id == d.ID }
	s.relayAddrs = []string{"one:443", "two:443"}
	admin := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	audit := accessFor(t, s, seedUser(t, s, "read-only", "auditor"))
	in := map[string]string{"deviceId": d.ID, "controllerPubkey": testDevicePublicKey(t), "permission": "control"}
	issue := func(bearer string, want int) map[string]any {
		return request(t, s, "POST", "/api/client/sessions", bearer, in, want)
	}
	issue(admin, 403)
	issue(accessFor(t, s, seedUser(t, s, "other", "user")), 403)
	in["permission"] = "admin"
	issue(token, 400)
	in["permission"] = "control"
	first := issue(token, 200)
	id := first["sessionId"].(string)
	terminate := "/api/admin/sessions/" + id + "/terminate"
	request(t, s, "POST", terminate, audit, nil, 403)
	request(t, s, "POST", terminate, admin, nil, 200)
	request(t, s, "POST", terminate, admin, nil, 409)
	row := func(id string) Session {
		t.Helper()
		var x Session
		if err := s.DB.Take(&x, "id = ?", id).Error; err != nil {
			t.Fatal(err)
		}
		return x
	}
	if x := row(id); x.State != "failed" || x.Reason != "REVOKED" || x.RevokedAtMS != s.Now().UnixMilli() || x.EndedAtMS != 0 {
		t.Fatal("force termination must close only authorization", x)
	}
	in["reconnectOf"] = id
	issue(token, 409)
	delete(in, "reconnectOf")
	second := issue(token, 200)
	in["permission"] = "view"
	third := issue(token, 200)
	if first["relayAddr"] != "one:443" || second["relayAddr"] != "two:443" || third["relayAddr"] != "one:443" {
		t.Fatal("relay rotation")
	}
	p.Permission = "view"
	request(t, s, "PUT", "/api/admin/policies/"+p.ID, admin, map[string]any{"name": p.Name, "permission": p.Permission, "subjectId": p.SubjectID, "subjectType": p.SubjectType, "targetId": p.TargetID, "targetType": p.TargetType}, 200)
	if x := row(second["sessionId"].(string)); x.Reason != "REVOKED" {
		t.Fatal("downgraded control session not revoked")
	}
	if x := row(third["sessionId"].(string)); x.State != "issued" {
		t.Fatal("view session unnecessarily revoked")
	}
	in["permission"] = "control"
	in["reconnectOf"] = second["sessionId"].(string)
	_, response := requestWithRecorder(t, s, "POST", "/api/client/sessions", token, in, 409)
	if !strings.Contains(response.Body.String(), `"message":"REVOKED"`) {
		t.Fatal("must return the original terminal reason")
	}
	delete(in, "reconnectOf")
	issue(token, 403)
	request(t, s, "DELETE", "/api/admin/policies/"+p.ID, admin, nil, 200)
	if x := row(third["sessionId"].(string)); x.Reason != "REVOKED" {
		t.Fatal("view session not revoked")
	}
	request(t, s, "GET", "/api/admin/sessions", token, nil, 403)
	request(t, s, "GET", "/api/admin/sessions?fromMs=2&toMs=1", audit, nil, 400)
	logs := request(t, s, "GET", "/api/admin/audit-logs?action=session.terminate", audit, nil, 200)
	if logs["total"] != float64(1) {
		t.Fatal("force disconnect must be audited once")
	}
}

func TestSessionReconnectAndRollback(t *testing.T) {
	s := testServer(t)
	u, d, _, token := sessionFixture(t, s)
	s.Connectable = func(id string) bool { return id == d.ID }
	s.relayAddrs = []string{"a:443", "b:443"}
	in := map[string]string{"deviceId": d.ID, "controllerPubkey": testDevicePublicKey(t), "permission": "view"}
	issue := func(want int) map[string]any { return request(t, s, "POST", "/api/client/sessions", token, in, want) }
	old := Session{ID: randomID(), UserID: u.ID, DeviceID: d.ID, State: "ended", Reason: "CHANNEL_LOST", IssuedAtMS: s.Now().UnixMilli() - 10000}
	if err := s.DB.Create(&old).Error; err != nil {
		t.Fatal(err)
	}
	in["reconnectOf"] = randomID()
	issue(409)
	for _, field := range []string{"user_id", "device_id"} {
		if err := s.DB.Model(&old).Update(field, randomID()).Error; err != nil {
			t.Fatal(err)
		}
		in["reconnectOf"] = old.ID
		issue(409)
		if err := s.DB.Model(&old).Updates(map[string]any{"user_id": u.ID, "device_id": d.ID}).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := s.DB.Model(&old).Update("state", "failed").Error; err != nil {
		t.Fatal(err)
	}
	issue(409)
	if err := s.DB.Model(&old).Update("state", "ended").Error; err != nil {
		t.Fatal(err)
	}
	key := in["controllerPubkey"]
	for _, bad := range []string{"", "zz", key[:62], strings.Repeat("GG", 32)} {
		in["controllerPubkey"] = bad
		issue(400)
	}
	in["controllerPubkey"] = key
	if err := s.DB.Callback().Create().Before("gorm:create").Register("test:session_insert", func(tx *gorm.DB) {
		if _, ok := tx.Statement.Dest.(*Session); ok {
			tx.AddError(errors.New("session insert failed"))
		}
	}); err != nil {
		t.Fatal(err)
	}
	if data, w := requestWithRecorder(t, s, "POST", "/api/client/sessions", token, in, 500); len(data) > 0 || strings.Contains(w.Body.String(), "signature") {
		t.Fatal("ticket returned despite failed insert")
	}
	if err := s.DB.Callback().Create().Remove("test:session_insert"); err != nil {
		t.Fatal(err)
	}
	out := issue(200)
	signed := out["ticket"].(map[string]any)
	raw, _ := hex.DecodeString(signed["ticket"].(string))
	sig, _ := hex.DecodeString(signed["signature"].(string))
	claims, err := ticket.Verify(s.Signer.PublicKey(), &deskv1.SignedTicket{Ticket: raw, Signature: sig})
	if err != nil || claims.ReconnectOf != old.ID || out["relayAddr"] != "a:443" {
		t.Fatal("reconnect or rotation", err)
	}
	admin := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	filter := fmt.Sprintf("/api/admin/sessions?userId=%s&deviceId=%s&fromMs=%d&toMs=%d", u.ID, d.ID, s.Now().UnixMilli(), s.Now().UnixMilli())
	list := request(t, s, "GET", filter, admin, nil, 200)
	if list["total"] != float64(1) || list["items"].([]any)[0].(map[string]any)["id"] != claims.SessionId {
		t.Fatal("session time range or failed-issue rollback")
	}
}

func TestSessionAuditSurvivesDeletes(t *testing.T) {
	s := testServer(t)
	u, d, p, token := sessionFixture(t, s)
	s.Connectable = func(id string) bool { return true }
	admin := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	out := request(t, s, "POST", "/api/client/sessions", token, map[string]string{"deviceId": d.ID, "controllerPubkey": testDevicePublicKey(t), "permission": "control"}, 200)
	id := out["sessionId"].(string)
	if err := s.DB.Callback().Update().Before("gorm:update").Register("test:revoke", func(tx *gorm.DB) {
		if _, ok := tx.Statement.Dest.(*Session); ok {
			tx.AddError(errors.New("session revoke failed"))
		}
	}); err != nil {
		t.Fatal(err)
	}
	path := "/api/admin/policies/" + p.ID
	request(t, s, "DELETE", path, admin, nil, 500)
	if err := s.DB.Callback().Update().Remove("test:revoke"); err != nil {
		t.Fatal(err)
	}
	var n int64
	if err := s.DB.Model(&AdminAuditLog{}).Count(&n).Error; err != nil || n != 0 {
		t.Fatal("failed revoke left audit", err)
	}
	if err := s.DB.Model(&Session{}).Where("state = ?", "issued").Count(&n).Error; err != nil || n != 1 {
		t.Fatal("failed revoke changed state", err)
	}
	request(t, s, "DELETE", path, admin, nil, 200)
	request(t, s, "DELETE", "/api/admin/users/"+u.ID, admin, nil, 200)
	request(t, s, "DELETE", "/api/admin/devices/"+d.ID, admin, nil, 200)
	var row Session
	if err := s.DB.Take(&row, "id = ?", id).Error; err != nil || row.Username != u.Username || row.DeviceName != d.Name || row.Reason != "REVOKED" || row.UserID != u.ID || row.DeviceID != d.ID {
		t.Fatal("identity snapshot lost", err)
	}
}

func TestWindowsDesktopSelection(t *testing.T) {
	s := testServer(t)
	_, d, _, token := sessionFixture(t, s)
	a, b := randomID(), randomID()
	s.hub.peers[d.ID] = &devicePeer{ctx: context.Background(), active: true, agent: &deskv1.AgentStatus{
		WindowsDesktops: []*deskv1.WindowsDesktop{
			{Id: a, SessionNumber: 1, Transport: "console"},
			{Id: b, SessionNumber: 6, Transport: "rdp"},
		},
	}}
	s.Connectable = s.hub.connectable
	list := request(t, s, "GET", "/api/client/devices", token, nil, 200)["items"].([]any)
	if len(list[0].(map[string]any)["windowsDesktops"].([]any)) != 2 {
		t.Fatal("missing sessions")
	}
	const path = "/api/client/sessions"
	in := map[string]string{"deviceId": d.ID, "permission": "control", "controllerPubkey": testDevicePublicKey(t)}
	request(t, s, "POST", path, token, in, 409)
	in["desktopId"] = randomID()
	request(t, s, "POST", path, token, in, 409)
	in["desktopId"] = b
	out := request(t, s, "POST", path, token, in, 200)
	pair := out["ticket"].(map[string]any)
	raw, _ := hex.DecodeString(pair["ticket"].(string))
	sig, _ := hex.DecodeString(pair["signature"].(string))
	claims, err := ticket.Verify(s.Signer.PublicKey(), &deskv1.SignedTicket{Ticket: raw, Signature: sig})
	if err != nil || claims.DesktopId != b {
		t.Fatal("ticket not bound to selected desktop", err)
	}
	in["reconnectOf"] = claims.SessionId
	in["desktopId"] = a
	request(t, s, "POST", path, token, in, 409)
	delete(in, "reconnectOf")
	s.hub.peers[d.ID].agent.WindowsDesktops = nil
	request(t, s, "POST", path, token, in, 409)
	// An older controller can omit the choice only if it is unambiguous.
	delete(in, "desktopId")
	s.hub.peers[d.ID].agent.WindowsDesktops = []*deskv1.WindowsDesktop{{Id: b, SessionNumber: 6, Transport: "rdp"}}
	legacy := request(t, s, "POST", path, token, in, 200)
	var issued Session
	if err := s.DB.Take(&issued, "id = ?", legacy["sessionId"]).Error; err != nil || issued.DesktopID != b {
		t.Fatal("unbound single desktop", err)
	}
	in["reconnectOf"] = issued.ID
	s.hub.peers[d.ID].agent.WindowsDesktops[0].Id = a
	request(t, s, "POST", path, token, in, 409)
}

func TestWindowsDesktopRecoveryStatus(t *testing.T) {
	s := testServer(t)
	_, d, _, token := sessionFixture(t, s)
	if err := s.DB.Model(&d).Update("os", "windows").Error; err != nil {
		t.Fatal(err)
	}
	status := &deskv1.AgentStatus{UnavailableReason: deskv1.Reason_REASON_NO_ACTIVE_SESSION}
	s.hub.peers[d.ID] = &devicePeer{ctx: context.Background(), active: true, agent: status}
	s.Connectable = s.hub.connectable
	check := func(want string) {
		t.Helper()
		rows := request(t, s, "GET", "/api/client/devices", token, nil, 200)["items"].([]any)
		row := rows[0].(map[string]any)
		if row["online"] != true || row["windowsDesktopState"] != want {
			t.Fatal(row, want)
		}
	}
	check("inactive")
	status.UnavailableReason = deskv1.Reason_REASON_DESKTOP_UNAVAILABLE
	check("unavailable")
	status.WindowsSessionLocked = true
	check("locked")
	status.UnavailableReason = deskv1.Reason_REASON_NO_ACTIVE_SESSION
	check("inactive")
	status.UnavailableReason = deskv1.Reason_REASON_DESKTOP_UNAVAILABLE
	status.DesktopAvailable = true
	check("ready")
	status.DesktopAvailable = false
	status.WindowsSessionLocked = false
	check("unavailable")
	status.WindowsDesktops = []*deskv1.WindowsDesktop{{Id: randomID(), SessionNumber: 1, Transport: "console", Locked: true}}
	check("locked")
	status.WindowsDesktops = append(status.WindowsDesktops, &deskv1.WindowsDesktop{Id: randomID(), SessionNumber: 4, Transport: "rdp"})
	check("selectable")
}

func TestSecurityScreenOnlyForAvailableConsole(t *testing.T) {
	for _, d := range []*deskv1.WindowsDesktop{
		{Id: randomID(), SessionNumber: 1, Transport: "console", CanRequestSas: true},
		{Id: randomID(), SessionNumber: 1, Transport: "console", CanRequestSas: true, Locked: true},
		{Id: randomID(), SessionNumber: 1, Transport: "rdp", CanRequestSas: true},
		{Id: randomID(), SessionNumber: 1, Transport: "ica", CanRequestSas: true},
	} {
		choices := desktopChoices(&deskv1.AgentStatus{WindowsDesktops: []*deskv1.WindowsDesktop{d}})
		if len(choices) != 1 || choices[0].CanRequestSAS != (d.Transport == "console" && !d.Locked) {
			t.Fatalf("unexpected capability: %+v", choices)
		}
	}
}
