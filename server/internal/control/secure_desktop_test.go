package control

import (
	"context"
	"encoding/hex"
	"testing"

	deskv1 "desk/server/internal/pb/desk/v1"
	"desk/server/internal/ticket"
)

// secureFixture 返回一台独立服务入网的 Windows 设备，控制台桌面在线。
func secureFixture(t *testing.T, s *Server, status *deskv1.AgentStatus) (User, Device, Policy, string) {
	t.Helper()
	u, d, p, token := sessionFixture(t, s)
	if err := s.DB.Model(&d).Updates(map[string]any{"os": "windows", "method": "token"}).Error; err != nil {
		t.Fatal(err)
	}
	d.OS, d.Method = "windows", "token"
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)
	s.hub.peers[d.ID] = &devicePeer{id: randomID(), ctx: ctx, cancel: cancel, out: make(chan deviceDelivery, 16), active: true, agent: status}
	s.Connectable = s.hub.connectable
	return u, d, p, token
}

func setSecureDesktop(t *testing.T, s *Server, bearer, id string, enabled bool, want int) map[string]any {
	t.Helper()
	return request(t, s, "POST", "/api/admin/devices/"+id+"/secure-desktop", bearer, map[string]bool{"enabled": enabled}, want)
}

func issueClaims(t *testing.T, s *Server, token string, in map[string]string) *deskv1.SessionTicket {
	t.Helper()
	out := request(t, s, "POST", "/api/client/sessions", token, in, 200)
	pair := out["ticket"].(map[string]any)
	raw, _ := hex.DecodeString(pair["ticket"].(string))
	sig, _ := hex.DecodeString(pair["signature"].(string))
	claims, err := ticket.Verify(s.Signer.PublicKey(), &deskv1.SignedTicket{Ticket: raw, Signature: sig})
	if err != nil {
		t.Fatal(err)
	}
	return claims
}

func TestSecureDesktopToggleIsAdminOnlyAndAudited(t *testing.T) {
	s := testServer(t)
	_, d, _, user := secureFixture(t, s, &deskv1.AgentStatus{})
	admin := accessFor(t, s, seedUser(t, s, "admin", "admin"))
	auditor := accessFor(t, s, seedUser(t, s, "auditor", "auditor"))

	if view := request(t, s, "GET", "/api/admin/devices/"+d.ID, admin, nil, 200); view["secureDesktopAccess"] != false {
		t.Fatal("secure desktop access must default to off", view)
	}
	setSecureDesktop(t, s, auditor, d.ID, true, 403)
	setSecureDesktop(t, s, user, d.ID, true, 403)
	out := setSecureDesktop(t, s, admin, d.ID, true, 200)
	if out["secureDesktopAccess"] != true {
		t.Fatal("toggle response", out)
	}
	var logs []AdminAuditLog
	if err := s.DB.Where("action = ?", "device.secure_desktop").Find(&logs).Error; err != nil || len(logs) != 1 ||
		logs[0].Object != d.ID || logs[0].Before != `{"secureDesktopAccess":false}` || logs[0].After != `{"secureDesktopAccess":true}` {
		t.Fatal("missing or wrong audit", logs, err)
	}
	setSecureDesktop(t, s, admin, d.ID, false, 200)
	setSecureDesktop(t, s, admin, randomID(), true, 404)
}

func TestSecureDesktopOnlyForWindowsServiceAndMacDevices(t *testing.T) {
	s := testServer(t)
	_, d, _, _ := secureFixture(t, s, &deskv1.AgentStatus{})
	admin := accessFor(t, s, seedUser(t, s, "admin", "admin"))
	for _, change := range []map[string]any{{"os": "linux", "method": "token"}, {"os": "windows", "method": "desktop"}} {
		if err := s.DB.Model(&Device{}).Where("id = ?", d.ID).Updates(change).Error; err != nil {
			t.Fatal(err)
		}
		setSecureDesktop(t, s, admin, d.ID, true, 409)
	}
	for _, change := range []map[string]any{{"os": "macos", "method": "token"}, {"os": "darwin", "method": "desktop"}} {
		if err := s.DB.Model(&Device{}).Where("id = ?", d.ID).Updates(change).Error; err != nil {
			t.Fatal(err)
		}
		setSecureDesktop(t, s, admin, d.ID, true, 200)
	}
	if err := s.DB.Model(&Device{}).Where("id = ?", d.ID).Updates(map[string]any{"os": "windows", "method": "approval"}).Error; err != nil {
		t.Fatal(err)
	}
	setSecureDesktop(t, s, admin, d.ID, true, 200)
}

func TestSecureDesktopTicketNeedsBothKeysControlAndConsole(t *testing.T) {
	console, rdp := randomID(), randomID()
	cases := []struct {
		name       string
		server     bool
		agent      bool
		permission string
		desktop    string
		want       bool
	}{
		{"both keys, control, console", true, true, "control", console, true},
		{"server key off", false, true, "control", console, false},
		{"agent key off or old agent", true, false, "control", console, false},
		{"view only", true, true, "view", console, false},
		{"rdp desktop", true, true, "control", rdp, false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			s := testServer(t)
			status := &deskv1.AgentStatus{SupportsSecureDesktop: tc.agent, WindowsDesktops: []*deskv1.WindowsDesktop{
				{Id: console, SessionNumber: 1, Transport: "console"},
				{Id: rdp, SessionNumber: 6, Transport: "rdp"},
			}}
			_, d, p, token := secureFixture(t, s, status)
			if err := s.DB.Model(&p).Update("permission", tc.permission).Error; err != nil {
				t.Fatal(err)
			}
			if err := s.DB.Model(&d).Update("secure_desktop_access", tc.server).Error; err != nil {
				t.Fatal(err)
			}
			claims := issueClaims(t, s, token, map[string]string{"deviceId": d.ID, "permission": tc.permission,
				"controllerPubkey": testDevicePublicKey(t), "desktopId": tc.desktop})
			if claims.SecureDesktop != tc.want {
				t.Fatalf("secure_desktop = %v, want %v", claims.SecureDesktop, tc.want)
			}
			var row Session
			if err := s.DB.Take(&row, "id = ?", claims.SessionId).Error; err != nil || row.SecureDesktop != tc.want {
				t.Fatal("session row must record the signed grant", err)
			}
		})
	}
}

// macOS 没有桌面选择，许可不带 desktop_id，同样需要两把钥匙和完全控制。
func TestMacLockScreenTicketNeedsBothKeysAndControl(t *testing.T) {
	cases := []struct {
		name       string
		method     string
		server     bool
		agent      bool
		permission string
		want       bool
	}{
		{"service, both keys, control", "token", true, true, "control", true},
		{"desktop client, both keys, control", "desktop", true, true, "control", true},
		{"server key off", "token", false, true, "control", false},
		{"agent key off or old agent", "desktop", true, false, "control", false},
		{"view only", "token", true, true, "view", false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			s := testServer(t)
			_, d, p, token := secureFixture(t, s, &deskv1.AgentStatus{SupportsSecureDesktop: tc.agent})
			if err := s.DB.Model(&d).Updates(map[string]any{"os": "macos", "method": tc.method, "secure_desktop_access": tc.server}).Error; err != nil {
				t.Fatal(err)
			}
			if err := s.DB.Model(&p).Update("permission", tc.permission).Error; err != nil {
				t.Fatal(err)
			}
			claims := issueClaims(t, s, token, map[string]string{"deviceId": d.ID, "permission": tc.permission,
				"controllerPubkey": testDevicePublicKey(t)})
			if claims.SecureDesktop != tc.want || claims.DesktopId != "" {
				t.Fatalf("secure_desktop = %v desktop = %q, want %v", claims.SecureDesktop, claims.DesktopId, tc.want)
			}
		})
	}
}

func TestLogonScreenDesktopVisibleOnlyWithSecureGrant(t *testing.T) {
	s := testServer(t)
	logon := randomID()
	status := &deskv1.AgentStatus{SupportsSecureDesktop: true, WindowsDesktops: []*deskv1.WindowsDesktop{
		{Id: logon, SessionNumber: 1, Transport: "console", LogonScreen: true, CanRequestSas: true},
	}}
	_, d, _, token := secureFixture(t, s, status)
	choices := func() []any {
		t.Helper()
		row := request(t, s, "GET", "/api/client/devices", token, nil, 200)["items"].([]any)[0].(map[string]any)
		list, _ := row["windowsDesktops"].([]any)
		return list
	}
	in := map[string]string{"deviceId": d.ID, "permission": "control", "controllerPubkey": testDevicePublicKey(t), "desktopId": logon}

	if len(choices()) != 0 {
		t.Fatal("logon screen must be hidden without the server key")
	}
	request(t, s, "POST", "/api/client/sessions", token, in, 403)

	if err := s.DB.Model(&d).Update("secure_desktop_access", true).Error; err != nil {
		t.Fatal(err)
	}
	list := choices()
	if len(list) != 1 {
		t.Fatal("logon screen must be listed with both keys", list)
	}
	choice := list[0].(map[string]any)
	if choice["logonScreen"] != true || choice["canRequestSas"] != true {
		t.Fatal("logon screen choice", choice)
	}
	if claims := issueClaims(t, s, token, in); !claims.SecureDesktop || claims.DesktopId != logon {
		t.Fatal("logon screen ticket must carry the secure grant")
	}
	// 旧版主控省略桌面选择时，唯一的登录界面也只能在许可下自动选中。
	delete(in, "desktopId")
	if claims := issueClaims(t, s, token, in); claims.DesktopId != logon {
		t.Fatal("single logon screen not bound")
	}
}

func TestLockedConsoleSASNeedsSecureGrant(t *testing.T) {
	s := testServer(t)
	locked := randomID()
	status := &deskv1.AgentStatus{SupportsSecureDesktop: true, WindowsDesktops: []*deskv1.WindowsDesktop{
		{Id: locked, SessionNumber: 1, Transport: "console", Locked: true, CanRequestSas: true},
	}}
	_, d, _, token := secureFixture(t, s, status)
	sas := func() any {
		t.Helper()
		row := request(t, s, "GET", "/api/client/devices", token, nil, 200)["items"].([]any)[0].(map[string]any)
		return row["windowsDesktops"].([]any)[0].(map[string]any)["canRequestSas"]
	}
	if sas() != nil {
		t.Fatal("locked console without grant must not offer SAS")
	}
	if err := s.DB.Model(&d).Update("secure_desktop_access", true).Error; err != nil {
		t.Fatal(err)
	}
	if sas() != true {
		t.Fatal("locked console with grant must offer SAS")
	}
}

func TestDisablingSecureDesktopRevokesOnlySecureSessions(t *testing.T) {
	s := testServer(t)
	console := randomID()
	status := &deskv1.AgentStatus{SupportsSecureDesktop: true, WindowsDesktops: []*deskv1.WindowsDesktop{
		{Id: console, SessionNumber: 1, Transport: "console"},
	}}
	_, d, _, token := secureFixture(t, s, status)
	admin := accessFor(t, s, seedUser(t, s, "admin", "admin"))
	setSecureDesktop(t, s, admin, d.ID, true, 200)
	in := map[string]string{"deviceId": d.ID, "permission": "control", "controllerPubkey": testDevicePublicKey(t), "desktopId": console}
	secure := issueClaims(t, s, token, in)
	in["permission"] = "view"
	plain := issueClaims(t, s, token, in)
	if !secure.SecureDesktop || plain.SecureDesktop {
		t.Fatal("fixture grants")
	}

	setSecureDesktop(t, s, admin, d.ID, false, 200)
	state := func(id string) Session {
		var row Session
		if err := s.DB.Take(&row, "id = ?", id).Error; err != nil {
			t.Fatal(err)
		}
		return row
	}
	if row := state(secure.SessionId); !row.terminal() || row.RevokedAtMS == 0 {
		t.Fatal("secure session must be revoked", row)
	}
	if row := state(plain.SessionId); row.terminal() {
		t.Fatal("session without secure grant must survive", row)
	}
	if len(s.hub.peers[d.ID].out) == 0 {
		t.Fatal("device must be told about the revocation")
	}
	// 重新开启不会恢复已撤销的会话，换票时按当时策略重新判定。
	setSecureDesktop(t, s, admin, d.ID, true, 200)
	if row := state(secure.SessionId); !row.terminal() {
		t.Fatal("revocation must be final")
	}
}

func TestAdminInventoryReportsAgentSupportOnlyWhenOnline(t *testing.T) {
	s := testServer(t)
	status := &deskv1.AgentStatus{SupportsSecureDesktop: true}
	_, d, _, _ := secureFixture(t, s, status)
	admin := accessFor(t, s, seedUser(t, s, "admin", "admin"))
	s.Online = func(id string) bool { return id == d.ID }
	s.AgentStatus = func(string) *deskv1.AgentStatus { return status }
	if view := request(t, s, "GET", "/api/admin/devices/"+d.ID, admin, nil, 200); view["supportsSecureDesktop"] != true {
		t.Fatal("online agent support", view)
	}
	s.Online = func(string) bool { return false }
	if view := request(t, s, "GET", "/api/admin/devices/"+d.ID, admin, nil, 200); view["supportsSecureDesktop"] != nil {
		t.Fatal("offline device must not report support", view)
	}
}
