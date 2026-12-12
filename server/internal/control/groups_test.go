package control

import "testing"

func TestGroupLifecycle(t *testing.T) {
	s := testServer(t)
	manager := seedUser(t, s, "operator", "admin")
	user := seedUser(t, s, "member", "user")
	read := accessFor(t, s, seedUser(t, s, "reader", "auditor"))
	admin := accessFor(t, s, manager)
	d := Device{ID: randomID(), PublicKey: randomID() + randomID(), State: "active"}
	if err := s.DB.Create(&d).Error; err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct{ base, id string }{
		{"/api/admin/user-groups", user.ID},
		{"/api/admin/device-groups", d.ID},
	} {
		body := map[string]string{"name": "Lab"}
		request(t, s, "POST", tc.base, read, body, 403)
		g := request(t, s, "POST", tc.base, admin, body, 200)
		request(t, s, "POST", tc.base, admin, body, 409)
		path := tc.base + "/" + g["id"].(string)
		request(t, s, "PATCH", path, admin, map[string]string{"name": "  "}, 400)
		request(t, s, "PATCH", path, admin, map[string]string{"name": "Office"}, 200)
		if name := request(t, s, "GET", path, read, nil, 200)["name"]; name != "Office" {
			t.Fatal(name)
		}
		if n := request(t, s, "GET", tc.base, read, nil, 200)["total"]; n != float64(1) {
			t.Fatal(n)
		}
		members := path + "/members"
		member := members + "/" + tc.id
		request(t, s, "PUT", members+"/"+randomID(), admin, nil, 404)
		request(t, s, "PUT", member, read, nil, 403)
		request(t, s, "PUT", member, admin, nil, 200)
		request(t, s, "PUT", member, admin, nil, 409)
		if n := request(t, s, "GET", members, read, nil, 200)["total"]; n != float64(1) {
			t.Fatal(n)
		}
		request(t, s, "DELETE", path, admin, nil, 409)
		request(t, s, "DELETE", member, admin, nil, 200)
		request(t, s, "DELETE", member, admin, nil, 404)
		request(t, s, "DELETE", path, admin, nil, 200)
		request(t, s, "GET", path, read, nil, 404)
	}
	var n int64
	if err := s.DB.Model(&AdminAuditLog{}).Count(&n).Error; err != nil || n != 10 {
		t.Fatalf("audit count=%d err=%v", n, err)
	}
}

func TestGroupReferencesAndRoles(t *testing.T) {
	s := testServer(t)
	root := seedUser(t, s, "root", "super_admin")
	super := accessFor(t, s, root)
	admin := accessFor(t, s, seedUser(t, s, "operator", "admin"))
	users := "/api/admin/user-groups/"
	devices := "/api/admin/device-groups/"
	ug := UserGroup{ID: randomID(), Name: "Operators"}
	dg := DeviceGroup{ID: randomID(), Name: "Lab"}
	policy := Policy{ID: randomID(), SubjectType: "user_group", SubjectID: ug.ID, TargetType: "device_group", TargetID: dg.ID, Permission: "view"}
	token := EnrollmentToken{ID: randomID(), GroupID: dg.ID, TokenHash: digest(randomToken()), ExpiresAtMS: s.Now().UnixMilli() + 60000, MaxUses: 1}
	expired := EnrollmentToken{ID: randomID(), GroupID: dg.ID, TokenHash: digest(randomToken()), ExpiresAtMS: s.Now().UnixMilli(), MaxUses: 1}
	exhausted := EnrollmentToken{ID: randomID(), GroupID: dg.ID, TokenHash: digest(randomToken()), ExpiresAtMS: token.ExpiresAtMS, MaxUses: 1, Uses: 1}
	for _, row := range []any{&ug, &dg, &policy, &token, &expired, &exhausted} {
		if err := s.DB.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	member := users + ug.ID + "/members/" + root.ID
	request(t, s, "PUT", member, admin, nil, 403)
	request(t, s, "PUT", member, super, nil, 200)
	request(t, s, "DELETE", member, admin, nil, 403)
	request(t, s, "DELETE", member, super, nil, 200)
	request(t, s, "DELETE", users+ug.ID, super, nil, 409)
	request(t, s, "DELETE", devices+dg.ID, super, nil, 409)
	if err := s.DB.Delete(&policy).Error; err != nil {
		t.Fatal(err)
	}
	request(t, s, "DELETE", users+ug.ID, super, nil, 200)
	request(t, s, "DELETE", devices+dg.ID, super, nil, 409)
	if err := s.DB.Model(&token).Update("revoked", true).Error; err != nil {
		t.Fatal(err)
	}
	request(t, s, "DELETE", devices+dg.ID, super, nil, 200)
	for kind, id := range map[string]string{"revoked": token.ID, "expired": expired.ID, "exhausted": exhausted.ID} {
		var stored EnrollmentToken
		if err := s.DB.First(&stored, "id = ?", id).Error; err != nil || stored.GroupID != "" {
			t.Fatal(kind, "token missing or still references deleted group", err)
		}
	}
}

func TestGroupNameRejectsNUL(t *testing.T) {
	s := testServer(t)
	admin := accessFor(t, s, seedUser(t, s, "operator", "admin"))
	for _, base := range []string{"/api/admin/user-groups", "/api/admin/device-groups"} {
		t.Run(base, func(t *testing.T) {
			invalid := map[string]string{"name": "Lab\x00Office"}
			request(t, s, "POST", base, admin, invalid, 400)
			g := request(t, s, "POST", base, admin, map[string]string{"name": "Lab"}, 200)
			request(t, s, "PATCH", base+"/"+g["id"].(string), admin, invalid, 400)
		})
	}
}
