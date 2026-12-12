package control

import (
	"bytes"
	"crypto/ed25519"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/http/httptest"
	"strings"
	"testing"

	deskv1 "desk/server/internal/pb/desk/v1"
	"gorm.io/gorm"
)

func testDevicePublicKey(t *testing.T) string {
	t.Helper()
	pub, _, err := ed25519.GenerateKey(nil)
	if err != nil {
		t.Fatal(err)
	}
	return hex.EncodeToString(pub)
}

func deviceInput(key, token string) map[string]any {
	body := map[string]any{"hostname": "desk", "os": "macOS", "osVersion": "15", "clientVersion": "1", "publicKey": key}
	if token != "" {
		body["token"] = token
	}
	return body
}

func TestPendingDeviceLifecycle(t *testing.T) {
	s := testServer(t)
	admin := accessFor(t, s, seedUser(t, s, "admin", "admin"))
	body := deviceInput(testDevicePublicKey(t), "")
	bad := deviceInput("00", "")
	request(t, s, "POST", "/api/device/enroll", "", bad, 400)
	d := request(t, s, "POST", "/api/device/enroll", "", body, 200)
	if d["state"] != "pending" || d["keyId"] != s.Signer.KeyID() || d["ticketPublicKey"] != hex.EncodeToString(s.Signer.PublicKey()) {
		t.Fatalf("unexpected enrollment response: %v", d)
	}
	body["publicKey"] = strings.ToUpper(body["publicKey"].(string))
	request(t, s, "POST", "/api/device/enroll", "", body, 409)
	path := "/api/admin/devices/" + d["deviceId"].(string)
	request(t, s, "POST", path+"/enable", admin, nil, 409)
	request(t, s, "POST", path+"/disable", admin, nil, 409)
	request(t, s, "PATCH", path, admin, map[string]string{"name": "new"}, 200)
	request(t, s, "POST", path+"/approve", admin, nil, 200)
	s.Online = func(id string) bool { return id == d["deviceId"] }
	s.AgentStatus = func(id string) *deskv1.AgentStatus {
		return &deskv1.AgentStatus{MacosScreenRecording: deskv1.MacosPermissionStatus_MACOS_PERMISSION_STATUS_GRANTED, MacosAccessibility: deskv1.MacosPermissionStatus_MACOS_PERMISSION_STATUS_DENIED}
	}
	view := request(t, s, "GET", path, admin, nil, 200)
	if view["name"] != "new" || view["state"] != "active" || view["online"] != true || view["macosScreenRecording"] != "granted" || view["macosAccessibility"] != "denied" {
		t.Fatalf("device detail %v", view)
	}
	request(t, s, "POST", path+"/disable", admin, nil, 200)
	request(t, s, "POST", path+"/approve", admin, nil, 409)
	request(t, s, "POST", path+"/enable", admin, nil, 200)
	request(t, s, "DELETE", path, admin, nil, 200)
	request(t, s, "GET", path, admin, nil, 404)
	var logs []AdminAuditLog
	if err := s.DB.Find(&logs).Error; err != nil || len(logs) != 5 {
		t.Fatalf("device audit records: %d %v", len(logs), err)
	}
}

func TestEnrollmentTokenQuotaAndRollback(t *testing.T) {
	s := testServer(t)
	admin := accessFor(t, s, seedUser(t, s, "admin", "admin"))
	group := DeviceGroup{ID: randomID(), Name: "lab"}
	if err := s.DB.Create(&group).Error; err != nil {
		t.Fatal(err)
	}
	const tokens = "/api/admin/enrollment-tokens"
	config := map[string]any{"groupId": group.ID, "maxUses": 1, "expiresAtMs": s.Now().UnixMilli() + 60000}
	out := request(t, s, "POST", tokens, admin, config, 200)
	raw := out["token"].(string)
	const enroll = "/api/device/enroll"
	pendingKey := testDevicePublicKey(t)
	retryKey := testDevicePublicKey(t)
	request(t, s, "POST", enroll, "", deviceInput(pendingKey, ""), 200)
	// 已消耗一次条件更新的尝试在检测到重复公钥后必须回滚。
	request(t, s, "POST", enroll, "", deviceInput(pendingKey, raw), 409)

	// 重判失败时，刚写入的设备、自动入组以及使用次数必须一起回滚。
	recheck := s.Recheck
	s.Recheck = func(tx *gorm.DB, now int64) (func(), error) {
		var members int64
		if err := tx.Model(&DeviceGroupMember{}).Where("group_id = ?", group.ID).Count(&members).Error; err != nil || members != 1 {
			t.Errorf("expected provisional membership, got %d, %v", members, err)
		}
		return nil, errors.New("injected recheck failure")
	}
	request(t, s, "POST", enroll, "", deviceInput(retryKey, raw), 500)
	s.Recheck = recheck
	var n int64
	if err := s.DB.Model(&Device{}).Where("state = ?", "active").Count(&n).Error; err != nil || n != 0 {
		t.Fatalf("rolled-back enrollment left %d active devices: %v", n, err)
	}

	handler := s.Handler()
	start := make(chan struct{})
	results := make(chan int, 2)
	for _, key := range []string{retryKey, testDevicePublicKey(t)} {
		payload, err := json.Marshal(deviceInput(key, raw))
		if err != nil {
			t.Fatal(err)
		}
		go func() {
			r := httptest.NewRequest("POST", enroll, bytes.NewReader(payload))
			r.Header.Set("Content-Type", "application/json")
			w := httptest.NewRecorder()
			<-start
			handler.ServeHTTP(w, r)
			results <- w.Code
		}()
	}
	close(start)
	a, b := <-results, <-results
	if !((a == 200 && b == 403) || (a == 403 && b == 200)) {
		t.Fatalf("concurrent enrollments: %d %d", a, b)
	}
	var token EnrollmentToken
	if err := s.DB.Take(&token, "id = ?", out["id"]).Error; err != nil || token.Uses != 1 || token.TokenHash != digest(raw) {
		t.Fatalf("usage %d: %v", token.Uses, err)
	}
	var members []DeviceGroupMember
	if err := s.DB.Where("group_id = ?", group.ID).Find(&members).Error; err != nil || len(members) != 1 {
		t.Fatalf("group adoption: %v %v", members, err)
	}
	var device Device
	if err := s.DB.Take(&device, "id = ?", members[0].DeviceID).Error; err != nil || device.State != "active" {
		t.Fatalf("wrong enrolled device %v %v", device, err)
	}
	request(t, s, "POST", tokens+"/"+out["id"].(string)+"/revoke", admin, nil, 200)
	listing := request(t, s, "GET", tokens, admin, nil, 200)
	var logs []AdminAuditLog
	if err := s.DB.Find(&logs).Error; err != nil || len(logs) != 2 {
		t.Fatalf("token audit count: %d %v", len(logs), err)
	}
	encoded, err := json.Marshal([]any{listing, logs})
	if err != nil || bytes.Contains(encoded, []byte(raw)) || bytes.Contains(encoded, []byte(token.TokenHash)) {
		t.Fatal("token leak")
	}
}

func TestEnrollmentTokenExpirationAndRevocation(t *testing.T) {
	s := testServer(t)
	admin := accessFor(t, s, seedUser(t, s, "admin", "admin"))
	const tokens = "/api/admin/enrollment-tokens"
	expiry := s.Now().UnixMilli() + 1
	config := map[string]any{"maxUses": 2, "expiresAtMs": expiry}
	deviceKey := testDevicePublicKey(t)
	for _, revoke := range []bool{true, false} {
		key := request(t, s, "POST", tokens, admin, config, 200)
		if revoke {
			request(t, s, "POST", tokens+"/"+key["id"].(string)+"/revoke", admin, nil, 200)
		} else {
			if err := s.DB.Model(&EnrollmentToken{}).Where("id = ?", key["id"]).Update("expires_at_ms", s.Now().UnixMilli()).Error; err != nil {
				t.Fatal(err)
			}
		}
		request(t, s, "POST", "/api/device/enroll", "", deviceInput(deviceKey, key["token"].(string)), 403)
	}
	var n int64
	if err := s.DB.Model(&Device{}).Count(&n).Error; err != nil || n != 0 {
		t.Fatalf("invalid tokens created devices: %d %v", n, err)
	}
}

func TestDeviceTextRejectsNUL(t *testing.T) {
	s := testServer(t)
	const enroll = "/api/device/enroll"
	for _, field := range []string{"hostname", "os", "osVersion", "clientVersion"} {
		t.Run(field, func(t *testing.T) {
			input := deviceInput(testDevicePublicKey(t), "")
			input[field] = "before\x00after"
			request(t, s, "POST", enroll, "", input, 400)
		})
	}
	t.Run("name", func(t *testing.T) {
		admin := accessFor(t, s, seedUser(t, s, "admin", "admin"))
		device := request(t, s, "POST", enroll, "", deviceInput(testDevicePublicKey(t), ""), 200)
		path := "/api/admin/devices/" + device["deviceId"].(string)
		request(t, s, "PATCH", path, admin, map[string]string{"name": "before\x00after"}, 400)
		view := request(t, s, "GET", path, admin, nil, 200)
		if view["name"] != "desk" {
			t.Fatalf("device name after rejected update: %v", view["name"])
		}
	})
}

func TestDeviceInventoryReadsOnlyCurrentPage(t *testing.T) {
	s := testServer(t)
	admin := accessFor(t, s, seedUser(t, s, "admin", "admin"))
	devices := []Device{
		{ID: strings.Repeat("3", 32), PublicKey: strings.Repeat("3", 64), State: "active"},
		{ID: strings.Repeat("1", 32), PublicKey: strings.Repeat("1", 64), State: "active"},
		{ID: strings.Repeat("2", 32), PublicKey: strings.Repeat("2", 64), State: "active"},
	}
	if err := s.DB.Create(&devices).Error; err != nil {
		t.Fatal(err)
	}
	var statusIDs []string
	s.AgentStatus = func(id string) *deskv1.AgentStatus {
		statusIDs = append(statusIDs, id)
		return nil
	}
	const path = "/api/admin/devices"
	page := request(t, s, "GET", path+"?page=2&pageSize=1", admin, nil, 200)
	items := page["items"].([]any)
	if page["total"] != float64(3) || len(items) != 1 || items[0].(map[string]any)["id"] != devices[2].ID {
		t.Fatalf("wrong device page: %v", page)
	}
	request(t, s, "GET", path+"?page=0", admin, nil, 400)
	if len(statusIDs) != 1 || statusIDs[0] != devices[2].ID {
		t.Fatalf("inventory checked status for %v, want just %s", statusIDs, devices[2].ID)
	}
}
