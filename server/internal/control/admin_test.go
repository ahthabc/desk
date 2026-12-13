package control

import (
	"encoding/json"
	"net/http/httptest"
	"net/url"
	"strconv"
	"strings"
	"testing"
)

const usersPath = "/api/admin/users"

func TestAdminUserLifecycle(t *testing.T) {
	s := testServer(t)
	admin := seedUser(t, s, "operator", "admin")
	token := accessFor(t, s, admin)
	create := map[string]any{"username": "  Alice  ", "password": testPassword, "role": "user"}
	u := request(t, s, "POST", usersPath, token, create, 200)
	if u["username"] != "alice" || u["role"] != "user" || u["disabled"] != false {
		t.Fatal(u)
	}
	request(t, s, "POST", usersPath, token, create, 409)
	path := usersPath + "/" + u["id"].(string)
	var stored User
	if err := s.DB.First(&stored, "id = ?", u["id"]).Error; err != nil {
		t.Fatal(err)
	}
	if stored.Version != 1 || stored.PasswordHash == "" || stored.PasswordHash == testPassword {
		t.Fatal("password storage or credential generation")
	}
	old := accessFor(t, s, stored)
	request(t, s, "PATCH", path, token, map[string]any{"disabled": true}, 200)
	request(t, s, "GET", "/api/user/info", old, nil, 401)
	request(t, s, "PATCH", path, token, map[string]any{"username": "alice2", "disabled": false}, 200)
	request(t, s, "GET", "/api/user/info", old, nil, 401)
	live := accessFor(t, s, storedByID(t, s, stored.ID))
	request(t, s, "POST", path+"/reset-password", token, map[string]any{"password": "short"}, 400)
	request(t, s, "POST", path+"/reset-password", token, map[string]any{"password": "new-" + testPassword}, 200)
	request(t, s, "GET", "/api/user/info", live, nil, 401)
	if err := s.DB.Model(&stored).Updates(map[string]any{"totp_secret": "encrypted-example", "last_totp_step": 7}).Error; err != nil {
		t.Fatal(err)
	}
	request(t, s, "POST", path+"/reset-totp", token, nil, 200)
	current := storedByID(t, s, stored.ID)
	if current.TOTPSecret != "" || current.LastTOTPStep != 0 || current.Version != 5 || current.PasswordHash == stored.PasswordHash {
		t.Fatal("resets did not invalidate credentials")
	}
	detail := request(t, s, "GET", path, token, nil, 200)
	if detail["username"] != "alice2" {
		t.Fatal(detail)
	}
	all := request(t, s, "GET", usersPath+"?page=1&pageSize=1", token, nil, 200)
	if all["total"] != float64(2) || len(all["items"].([]any)) != 1 {
		t.Fatal(all)
	}
	group := UserGroup{ID: randomID(), Name: "team"}
	rel := UserGroupMember{GroupID: group.ID, UserID: current.ID}
	policy := Policy{ID: randomID(), SubjectType: "user", SubjectID: current.ID, TargetType: "device", TargetID: randomID(), Permission: "view"}
	for _, row := range []any{&group, &rel, &policy} {
		if err := s.DB.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	request(t, s, "DELETE", path, token, nil, 409)
	if err := s.DB.Delete(&policy).Error; err != nil {
		t.Fatal(err)
	}
	request(t, s, "DELETE", path, token, nil, 200)
	var count int64
	if err := s.DB.Model(&UserGroupMember{}).Where("user_id = ?", current.ID).Count(&count).Error; err != nil || count != 0 {
		t.Fatal("orphaned membership", err)
	}
	request(t, s, "GET", path, token, nil, 404)
	logs := request(t, s, "GET", "/api/admin/audit-logs", token, nil, 200)
	if logs["total"] != float64(6) {
		t.Fatal(logs)
	}
	reset := request(t, s, "GET", "/api/admin/audit-logs?action=user.reset_password", token, nil, 200)
	if reset["total"] != float64(1) {
		t.Fatal("missing password reset audit")
	}
	event := reset["items"].([]any)[0].(map[string]any)
	if event["before"] == event["after"] {
		t.Fatal("password reset audit summaries are identical")
	}
	raw, err := json.Marshal([]any{u, detail, all, logs})
	if err != nil {
		t.Fatal(err)
	}
	for _, secret := range []string{stored.PasswordHash, current.PasswordHash, testPassword, "encrypted-example", "passwordHash", "totpSecret"} {
		if strings.Contains(string(raw), secret) {
			t.Fatal("returned credentials in a response or audit log")
		}
	}
}

func storedByID(t *testing.T, s *Server, id string) User {
	t.Helper()
	var u User
	if err := s.DB.First(&u, "id = ?", id).Error; err != nil {
		t.Fatal(err)
	}
	return u
}

func TestAdminRoleBoundaries(t *testing.T) {
	s := testServer(t)
	root := seedUser(t, s, "root", "super_admin")
	admin := seedUser(t, s, "operator", "admin")
	auditor := seedUser(t, s, "reader", "auditor")
	user := seedUser(t, s, "normal", "user")
	super, manage, read := accessFor(t, s, root), accessFor(t, s, admin), accessFor(t, s, auditor)
	request(t, s, "GET", usersPath, accessFor(t, s, user), nil, 403)
	request(t, s, "GET", usersPath, read, nil, 200)
	request(t, s, "POST", usersPath, read, nil, 403)
	request(t, s, "POST", usersPath, manage, map[string]any{"username": "admin2", "password": testPassword, "role": "admin"}, 403)
	request(t, s, "PATCH", usersPath+"/"+user.ID, manage, map[string]any{"role": "super_admin"}, 403)
	for _, id := range []string{root.ID, admin.ID, auditor.ID} {
		p := usersPath + "/" + id
		request(t, s, "PATCH", p, manage, map[string]any{"role": "user"}, 403)
		request(t, s, "POST", p+"/reset-password", manage, map[string]any{"password": "new-" + testPassword}, 403)
		request(t, s, "POST", p+"/reset-totp", manage, nil, 403)
		request(t, s, "DELETE", p, manage, nil, 403)
	}
	for _, v := range []map[string]any{{"role": "user"}, {"disabled": true}} {
		request(t, s, "PATCH", usersPath+"/"+root.ID, super, v, 409)
	}
	request(t, s, "DELETE", usersPath+"/"+root.ID, super, nil, 409)
	request(t, s, "PATCH", usersPath+"/"+admin.ID, super, map[string]any{"role": "super_admin"}, 200)
	request(t, s, "GET", usersPath, manage, nil, 401)
	request(t, s, "PATCH", usersPath+"/"+root.ID, super, map[string]any{"disabled": true}, 200)
}

func TestAuditLogsNewestFirstAcrossPages(t *testing.T) {
	s := testServer(t)
	read := accessFor(t, s, seedUser(t, s, "reader", "auditor"))
	// 同一毫秒的两条记录分在两页，仍应按 ID 升序排列。
	logs := []AdminAuditLog{{ID: "a", AtMS: 10}, {ID: "d", AtMS: 30}, {ID: "c", AtMS: 20}, {ID: "b", AtMS: 20}}
	if err := s.DB.Create(&logs).Error; err != nil {
		t.Fatal(err)
	}
	for page, want := range [][]string{{"d", "b"}, {"c", "a"}} {
		path := "/api/admin/audit-logs?pageSize=2&page=" + strconv.Itoa(page+1)
		res := request(t, s, "GET", path, read, nil, 200)
		rows := res["items"].([]any)
		if res["total"] != float64(len(logs)) || len(rows) != len(want) {
			t.Fatal(res)
		}
		for i, id := range want {
			if got := rows[i].(map[string]any)["id"]; got != id {
				t.Fatalf("page %d row %d: got %v, want %s", page+1, i, got, id)
			}
		}
	}
}

func TestAdminSettingsAuditOverview(t *testing.T) {
	s := testServer(t)
	root := seedUser(t, s, "root", "super_admin")
	super := accessFor(t, s, root)
	read := accessFor(t, s, seedUser(t, s, "reader", "auditor"))
	settings := "/api/admin/settings"
	request(t, s, "GET", settings, read, nil, 403)
	request(t, s, "PUT", settings, read, map[string]any{"requireTotp": false}, 403)
	if request(t, s, "GET", settings, super, nil, 200)["requireTotp"] != true {
		t.Fatal("TOTP must default to required")
	}
	// ServeMux 会把 HEAD 交给 GET 处理，带请求体也不能触发写入。
	head := httptest.NewRequest("HEAD", settings, strings.NewReader(`{"requireTotp":false}`))
	head.Header.Set("Authorization", "Bearer "+super)
	w := httptest.NewRecorder()
	s.Handler().ServeHTTP(w, head)
	if w.Code != 200 || request(t, s, "GET", settings, super, nil, 200)["requireTotp"] != true {
		t.Fatal("HEAD changed settings")
	}
	request(t, s, "PUT", settings, super, map[string]any{}, 400)
	request(t, s, "PUT", settings, super, map[string]any{"requireTotp": false}, 200)
	if request(t, s, "GET", settings, super, nil, 200)["requireTotp"] != false {
		t.Fatal("setting not persisted")
	}
	ms := strconv.FormatInt(s.Now().UnixMilli(), 10)
	logs := "/api/admin/audit-logs?actorId=" + url.QueryEscape(root.ID) + "&action=settings.update&fromMs=" + ms + "&toMs=" + ms
	res := request(t, s, "GET", logs, read, nil, 200)
	if res["total"] != float64(1) {
		t.Fatal(res)
	}
	request(t, s, "GET", "/api/admin/audit-logs?toMs=bad", read, nil, 400)
	if n := request(t, s, "GET", "/api/admin/audit-logs?toMs=1", read, nil, 200)["total"]; n != float64(0) {
		t.Fatal("time filter", n)
	}
	request(t, s, "GET", "/api/admin/audit-logs?fromMs=2&toMs=1", read, nil, 400)
	devices := []Device{{ID: randomID(), PublicKey: randomID() + randomID(), State: "active"}, {ID: randomID(), PublicKey: randomID() + randomID(), State: "pending"}, {ID: randomID(), PublicKey: randomID() + randomID(), State: "disabled"}}
	if err := s.DB.Create(&devices).Error; err != nil {
		t.Fatal(err)
	}
	s.Online = func(id string) bool { return true }
	s.ActiveSessions = func() int { return 2 }
	counts := request(t, s, "GET", "/api/admin/overview", read, nil, 200)
	if counts["onlineDevices"] != float64(2) || counts["activeSessions"] != float64(2) || counts["pendingDevices"] != float64(1) {
		t.Fatal(counts)
	}
}
