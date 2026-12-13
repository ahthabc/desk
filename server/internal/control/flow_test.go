package control

import (
	"crypto/ed25519"
	"encoding/hex"
	"encoding/json"
	"strings"
	"testing"
)

// 除首次创建超级管理员，全部操作走 HTTP 和设备信令，保持默认的 TOTP 要求。
func TestHTTPControlFlow(t *testing.T) {
	s := testServer(t)
	if err := InitAdmin(s.DB, "root", testPassword); err != nil {
		t.Fatal(err)
	}
	private := []string{testPassword, phcPrefix}
	bind := func(name, client string) string {
		t.Helper()
		login := authLogin(t, s, User{Username: name}, client, 200)
		if login["step"] != "setup" || login["accessToken"] != nil {
			t.Fatal("首次登录必须先绑定 TOTP")
		}
		setup := request(t, s, "POST", "/api/auth/totp/setup", "", map[string]any{"challengeToken": login["challengeToken"]}, 200)
		secret := setup["secret"].(string)
		session, response := requestWithRecorder(t, s, "POST", "/api/auth/totp/activate", "", map[string]any{
			"challengeToken": setup["challengeToken"], "code": authOTP(t, secret, s.Now()),
		}, 200)
		access := session["accessToken"].(string)
		private = append(private, secret, access, login["challengeToken"].(string), setup["challengeToken"].(string))
		if client == "desktop" {
			private = append(private, session["refreshToken"].(string))
		} else {
			cookies := response.Result().Cookies()
			if len(cookies) != 1 || cookies[0].Name != refreshCookie || cookies[0].Value == "" {
				t.Fatal("未收到 Web 刷新 Cookie")
			}
			private = append(private, cookies[0].Value)
		}
		return access
	}
	manager := bind("root", "web")
	admin := func(method, path string, body any) map[string]any {
		t.Helper()
		return request(t, s, method, "/api/admin/"+path, manager, body, 200)
	}
	actor := request(t, s, "GET", "/api/user/info", manager, nil, 200)["id"].(string)
	u := admin("POST", "users", map[string]string{"username": "alice", "password": testPassword, "role": "user"})
	ug := admin("POST", "user-groups", map[string]string{"name": "support"})["id"].(string)
	dg := admin("POST", "device-groups", map[string]string{"name": "lab"})["id"].(string)
	member := "user-groups/" + ug + "/members/" + u["id"].(string)
	admin("PUT", member, nil)
	enroll := admin("POST", "enrollment-tokens", map[string]any{
		"groupId": dg, "maxUses": 1, "expiresAtMs": s.Now().UnixMilli() + 60000,
	})["token"].(string)
	private = append(private, enroll)
	pub, key, err := ed25519.GenerateKey(nil)
	if err != nil {
		t.Fatal(err)
	}
	d := request(t, s, "POST", "/api/device/enroll", "", deviceInput(hex.EncodeToString(pub), enroll), 200)
	if d["state"] != "active" {
		t.Fatal("令牌入网应直接启用")
	}
	deviceID := d["deviceId"].(string)
	if _, auth := signalAuth(t, s, deviceID, key); auth.GetAuthOk() == nil {
		t.Fatal("入网设备未通过信令认证")
	}
	// control 唯一来源是设备自动入组。另加一条 view，验证取最高权限并去重。
	for _, grant := range []struct{ kind, id, level string }{
		{"device_group", dg, "control"},
		{"device", deviceID, "view"},
	} {
		admin("POST", "policies", map[string]string{
			"name": "lab-" + grant.level, "subjectType": "user_group", "subjectId": ug,
			"targetType": grant.kind, "targetId": grant.id, "permission": grant.level,
		})
	}
	desktop := bind("alice", "desktop")
	devices := func() map[string]any { return request(t, s, "GET", "/api/client/devices", desktop, nil, 200) }
	page := devices()
	items := page["items"].([]any)
	if page["total"] != float64(1) || len(items) != 1 {
		t.Fatal("设备列表未按授权去重")
	}
	item := items[0].(map[string]any)
	if item["id"] != deviceID || item["permission"] != "control" || item["online"] != true {
		t.Fatal("未匹配设备组的完全控制策略")
	}
	in := map[string]string{"deviceId": deviceID, "permission": "control", "controllerPubkey": testDevicePublicKey(t)}
	request(t, s, "POST", "/api/client/sessions", desktop, in, 200)
	admin("DELETE", member, nil)
	if page = devices(); page["total"] != float64(0) || len(page["items"].([]any)) != 0 {
		t.Fatal("移出组后仍能看到设备")
	}
	if !s.Online(deviceID) {
		t.Fatal("移出用户后设备应仍在线")
	}
	for _, permission := range []string{"view", "control"} {
		in["permission"] = permission
		request(t, s, "POST", "/api/client/sessions", desktop, in, 403)
	}
	if sessions := admin("GET", "sessions?deviceId="+deviceID, nil); sessions["total"] != float64(1) {
		t.Fatal("拒绝签票不应创建会话")
	}

	logs := admin("GET", "audit-logs?actorId="+actor, nil)
	auditItems := logs["items"].([]any)
	if logs["total"] != float64(8) || len(auditItems) != 8 {
		t.Fatal("管理写入缺少审计记录")
	}
	pending := map[string]int{
		"user.create":             1,
		"user_group.create":       1,
		"device_group.create":     1,
		"user_group.add":          1,
		"enrollment_token.create": 1,
		"policy.create":           2,
		"user_group.remove":       1,
	}
	for _, row := range auditItems {
		entry := row.(map[string]any)
		action := entry["action"].(string)
		object, ok := entry["object"].(string)
		if pending[action] == 0 || entry["actorId"] != actor || entry["atMs"] != float64(s.Now().UnixMilli()) ||
			entry["ip"] != "192.0.2.1" || !ok || object == "" {
			t.Fatal("管理写入的审计记录不完整或重复")
		}
		pending[action]--
	}
	removed := admin("GET", "audit-logs?action=user_group.remove", nil)
	if removed["total"] != float64(1) {
		t.Fatal("缺少移出组的记录")
	}
	event := removed["items"].([]any)[0].(map[string]any)
	if event["object"] != ug || event["actorId"] != actor || !strings.Contains(event["before"].(string), u["id"].(string)) {
		t.Fatal("移出组的审计摘要错误")
	}
	raw, err := json.Marshal([]any{u, d, item, logs})
	if err != nil {
		t.Fatal(err)
	}
	for _, secret := range private {
		if strings.Contains(string(raw), secret) {
			t.Fatal("业务响应或审计记录泄露凭据")
		}
	}
}
