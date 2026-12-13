package control

import (
	"crypto/ed25519"
	"encoding/hex"
	"strings"
	"testing"

	deskv1 "desk/server/internal/pb/desk/v1"
	"google.golang.org/protobuf/proto"
)

const desktopRegistration = "/api/client/register-device"

func TestDesktopRegistration(t *testing.T) {
	s := testServer(t)
	admin := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	client := accessFor(t, s, seedUser(t, s, "desktop", "user"))
	body := deviceInput(testDevicePublicKey(t), "")
	request(t, s, "POST", desktopRegistration, "", body, 401)
	request(t, s, "POST", desktopRegistration, admin, body, 403)
	request(t, s, "POST", desktopRegistration, client, deviceInput("00", ""), 400)
	request(t, s, "POST", desktopRegistration, client, deviceInput(testDevicePublicKey(t), "token"), 400)
	register := func(want int) map[string]any {
		t.Helper()
		return request(t, s, "POST", desktopRegistration, client, body, want)
	}
	d := register(200)
	id := d["deviceId"].(string)
	if len(d) != 4 || d["state"] != "pending" || d["keyId"] != s.Signer.KeyID() || d["ticketPublicKey"] != hex.EncodeToString(s.Signer.PublicKey()) {
		t.Fatalf("registration receipt: %v", d)
	}
	path := "/api/admin/devices/" + id
	request(t, s, "PATCH", path, admin, map[string]string{"name": "lab"}, 200)
	body["publicKey"] = strings.ToUpper(body["publicKey"].(string))
	body["hostname"], body["os"], body["clientVersion"] = "another", "fake", "new"
	for _, step := range []struct{ action, state string }{{"", "pending"}, {"approve", "active"}, {"disable", "disabled"}} {
		if step.action != "" {
			request(t, s, "POST", path+"/"+step.action, admin, nil, 200)
		}
		if retry := register(200); retry["deviceId"] != id || retry["state"] != step.state {
			t.Fatalf("retry changed registration: %v", retry)
		}
		view := request(t, s, "GET", path, admin, nil, 200)
		if view["method"] != "desktop" || view["name"] != "lab" || view["hostname"] != "desk" || view["os"] != "macOS" || view["clientVersion"] != "1" || view["online"] != false || view["state"] != step.state {
			t.Fatalf("retry overwrote device: %v", view)
		}
		if grants := request(t, s, "GET", "/api/client/devices", client, nil, 200); grants["total"] != float64(0) {
			t.Fatalf("registration granted permissions: %v", grants)
		}
	}
	request(t, s, "DELETE", path, admin, nil, 200)
	register(409)
	if devices := request(t, s, "GET", "/api/admin/devices", admin, nil, 200); devices["total"] != float64(0) {
		t.Fatalf("deleted device automatically recreated: %v", devices)
	}
	legacy := deviceInput(testDevicePublicKey(t), "")
	old := request(t, s, "POST", "/api/device/enroll", "", legacy, 200)
	if retry := request(t, s, "POST", desktopRegistration, client, legacy, 200); retry["deviceId"] != old["deviceId"] {
		t.Fatalf("duplicate manual enrollment: %v", retry)
	}
	if view := request(t, s, "GET", "/api/admin/devices/"+old["deviceId"].(string), admin, nil, 200); view["method"] != "approval" {
		t.Fatal("manual enrollment was converted to desktop")
	}
}

func TestDesktopPresenceAndControl(t *testing.T) {
	s := testServer(t)
	admin := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	user := seedUser(t, s, "desktop", "user")
	client := accessFor(t, s, user)
	pub, key, err := ed25519.GenerateKey(nil)
	if err != nil {
		t.Fatal(err)
	}
	d := request(t, s, "POST", desktopRegistration, client, deviceInput(hex.EncodeToString(pub), ""), 200)
	id := d["deviceId"].(string)
	path := "/api/admin/devices/" + id
	check := func(online bool, allowed any) {
		t.Helper()
		view := request(t, s, "GET", path, admin, nil, 200)
		list := request(t, s, "GET", "/api/admin/devices", admin, nil, 200)
		for _, row := range []map[string]any{view, list["items"].([]any)[0].(map[string]any)} {
			if row["online"] != online || row["remoteControlAllowed"] != allowed {
				t.Fatalf("expected online=%v remoteControlAllowed=%v: %v", online, allowed, row)
			}
		}
		stats := request(t, s, "GET", "/api/admin/overview", admin, nil, 200)
		if (stats["onlineDevices"] == float64(1)) != online {
			t.Fatalf("overview mismatch: %v", stats)
		}
	}
	check(false, nil)
	ws, auth := signalAuth(t, s, id, key)
	if auth.GetAuthOk().GetDeviceState() != deskv1.DeviceState_DEVICE_STATE_PENDING {
		t.Fatalf("unexpected WSS state: %v", auth)
	}
	check(true, nil)
	report := func(allowed bool) {
		t.Helper()
		status := &deskv1.AgentStatus{RemoteControlAllowed: proto.Bool(allowed)}
		signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_AgentStatus{AgentStatus: status}})
		waitSignal(t, func() bool { return proto.Equal(s.AgentStatus(id), status) })
		check(true, allowed)
	}
	policy := Policy{ID: randomID(), Name: "grant", SubjectType: "user", SubjectID: user.ID, TargetType: "device", TargetID: id, Permission: "control"}
	if err := s.DB.Create(&policy).Error; err != nil {
		t.Fatal(err)
	}
	issue := func(want int) {
		t.Helper()
		request(t, s, "POST", "/api/client/sessions", client, map[string]string{
			"deviceId": id, "permission": "control", "controllerPubkey": testDevicePublicKey(t),
		}, want)
	}
	report(true)
	issue(403)
	report(false)
	request(t, s, "POST", path+"/approve", admin, nil, 200)
	if signalRead(t, ws).GetDeviceApproved() == nil {
		t.Fatal("missing approval notification")
	}
	check(true, false)
	issue(409)
	report(true)
	issue(200)
	report(false)
	issue(409)
	ws.CloseNow()
	waitSignal(t, func() bool { return s.AgentStatus(id) == nil })
	check(false, nil)
	ws, _ = signalAuth(t, s, id, key)
	check(true, nil)
	issue(409)
	report(true)
	issue(200)
	request(t, s, "POST", path+"/disable", admin, nil, 200)
	check(false, nil)
}

func TestRemoteOffBlocksPreviouslyIssuedTicket(t *testing.T) {
	f := newControllerFixture(t, testServer(t))
	status := &deskv1.AgentStatus{RemoteControlAllowed: proto.Bool(false)}
	signalWrite(t, f.agent, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_AgentStatus{AgentStatus: status}})
	waitSignal(t, func() bool { return proto.Equal(f.s.AgentStatus(f.deviceID), status) })
	ws := controllerDial(t, f.s, f.token)
	signalWrite(t, ws, f.req)
	if got := signalRead(t, ws).GetConnectResponse(); got.GetAccepted() || got.GetReason() != deskv1.Reason_REASON_DEVICE_OFFLINE {
		t.Fatalf("ticket not rejected after device switched off: %v", got)
	}
}
