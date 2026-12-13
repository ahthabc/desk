package control

import (
	"testing"

	deskv1 "desk/server/internal/pb/desk/v1"
)

func TestAuthorizeCombinations(t *testing.T) {
	s := testServer(t)
	u := seedUser(t, s, "operator", "user")
	d := Device{ID: randomID(), Name: "desk", PublicKey: randomID() + randomID(), State: "active"}
	ug, dg := UserGroup{ID: randomID(), Name: "users"}, DeviceGroup{ID: randomID(), Name: "devices"}
	um, dm := UserGroupMember{GroupID: ug.ID, UserID: u.ID}, DeviceGroupMember{GroupID: dg.ID, DeviceID: d.ID}
	for _, record := range []any{&d, &ug, &dg, &um, &dm} {
		if err := s.DB.Create(record).Error; err != nil {
			t.Fatal(err)
		}
	}
	check := func(want deskv1.Permission) {
		t.Helper()
		got, err := Authorize(s.DB, u.ID, d.ID)
		if err != nil || got != want {
			t.Fatalf("authorization got %v err=%v want=%v", got, err, want)
		}
	}
	const deny = deskv1.Permission_PERMISSION_UNSPECIFIED
	const view = deskv1.Permission_PERMISSION_VIEW
	const control = deskv1.Permission_PERMISSION_CONTROL
	check(deny)
	for _, subject := range []struct{ kind, id string }{{"user", u.ID}, {"user_group", ug.ID}} {
		for _, target := range []struct{ kind, id string }{{"device", d.ID}, {"device_group", dg.ID}} {
			p := Policy{ID: randomID(), SubjectType: subject.kind, SubjectID: subject.id, TargetType: target.kind, TargetID: target.id, Permission: "view"}
			if err := s.DB.Create(&p).Error; err != nil {
				t.Fatal(err)
			}
			check(view)
			if err := s.DB.Delete(&p).Error; err != nil {
				t.Fatal(err)
			}
			check(deny)
		}
	}
	direct := Policy{ID: randomID(), SubjectType: "user", SubjectID: u.ID, TargetType: "device", TargetID: d.ID, Permission: "view"}
	group := Policy{ID: randomID(), SubjectType: "user_group", SubjectID: ug.ID, TargetType: "device_group", TargetID: dg.ID, Permission: "control"}
	if err := s.DB.Create([]Policy{direct, group}).Error; err != nil {
		t.Fatal(err)
	}
	check(control)
	for _, member := range []any{&um, &dm} {
		if err := s.DB.Delete(member).Error; err != nil {
			t.Fatal(err)
		}
		check(view)
		if err := s.DB.Create(member).Error; err != nil {
			t.Fatal(err)
		}
		check(control)
	}
	for _, state := range []string{"pending", "disabled"} {
		if err := s.DB.Model(&d).Update("state", state).Error; err != nil {
			t.Fatal(err)
		}
		check(deny)
	}
	if err := s.DB.Model(&d).Update("state", "active").Error; err != nil {
		t.Fatal(err)
	}
	if err := s.DB.Model(&u).Update("disabled", true).Error; err != nil {
		t.Fatal(err)
	}
	check(deny)
}

func TestPolicyLifecycleAndVisibility(t *testing.T) {
	s := testServer(t)
	admin := seedUser(t, s, "admin", "admin")
	user := seedUser(t, s, "operator", "user")
	adminToken, userToken := accessFor(t, s, admin), accessFor(t, s, user)
	all := []Device{
		{ID: randomID(), Name: "visible", OS: "linux", PublicKey: randomID() + randomID(), State: "active"},
		{ID: randomID(), Name: "other", PublicKey: randomID() + randomID(), State: "active"},
	}
	if err := s.DB.Create(&all).Error; err != nil {
		t.Fatal(err)
	}
	group := UserGroup{ID: randomID(), Name: "operators"}
	member := UserGroupMember{GroupID: group.ID, UserID: user.ID}
	for _, record := range []any{&group, &member} {
		if err := s.DB.Create(record).Error; err != nil {
			t.Fatal(err)
		}
	}
	s.Connectable = func(id string) bool { return id == all[0].ID }
	const path = "/api/admin/policies"
	const devices = "/api/client/devices?page=1&pageSize=1"
	in := map[string]string{"name": "demo", "subjectType": "user", "subjectId": user.ID, "targetType": "device", "targetId": all[0].ID, "permission": "deny"}
	request(t, s, "POST", path, adminToken, in, 400)
	in["permission"] = "view"
	request(t, s, "POST", path, userToken, in, 403)
	in["name"] = "demo\x00hidden"
	request(t, s, "POST", path, adminToken, in, 400)
	in["name"] = "direct"
	direct := request(t, s, "POST", path, adminToken, in, 200)
	in["name"] = "group"
	in["subjectType"], in["subjectId"] = "user_group", group.ID
	p := request(t, s, "POST", path, adminToken, in, 200)
	resource := path + "/" + p["id"].(string)
	if got := request(t, s, "GET", resource, adminToken, nil, 200); got["createdBy"] != admin.ID {
		t.Fatalf("creator %v", got)
	}
	// 管理角色本身不赋予远控权限。
	if p, err := Authorize(s.DB, admin.ID, all[0].ID); err != nil || p != deskv1.Permission_PERMISSION_UNSPECIFIED {
		t.Fatalf("admin permission %v %v", p, err)
	}
	if page := request(t, s, "GET", devices, adminToken, nil, 200); page["total"] != float64(0) {
		t.Fatalf("unexpected administrator device list %v", page)
	}
	in["permission"] = "control"
	in["name"] = "group\x00hidden"
	request(t, s, "PUT", resource, adminToken, in, 400)
	in["name"] = "group"
	request(t, s, "PUT", resource, adminToken, in, 200)
	page := request(t, s, "GET", devices, userToken, nil, 200)
	items := page["items"].([]any)
	if len(items) != 1 || page["total"] != float64(1) {
		t.Fatalf("visible page %v", page)
	}
	item := items[0].(map[string]any)
	if item["id"] != all[0].ID || item["os"] != "linux" || item["permission"] != "control" || item["online"] != true {
		t.Fatalf("device %v", item)
	}
	if err := s.DB.Delete(&member).Error; err != nil {
		t.Fatal(err)
	}
	page = request(t, s, "GET", devices, userToken, nil, 200)
	items = page["items"].([]any)
	if len(items) != 1 || page["total"] != float64(1) || items[0].(map[string]any)["permission"] != "view" {
		t.Fatalf("device list after removing group membership %v", page)
	}
	request(t, s, "DELETE", resource, adminToken, nil, 200)
	request(t, s, "DELETE", path+"/"+direct["id"].(string), adminToken, nil, 200)
	if page := request(t, s, "GET", devices, userToken, nil, 200); page["total"] != float64(0) {
		t.Fatalf("stale grant %v", page)
	}
	var logs []AdminAuditLog
	if err := s.DB.Find(&logs).Error; err != nil || len(logs) != 5 {
		t.Fatalf("policy audit count: %d %v", len(logs), err)
	}
}
