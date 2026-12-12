package control

import (
	"net/http"
	"strconv"
)

func (s *Server) adminRoutes(r *http.ServeMux) {
	const users = "/api/admin/users"
	s.route(r, "GET "+users, "staff", func(c *Call) (any, error) { return list[User](c, c.DB.Model(&User{})) })
	s.route(r, "GET "+users+"/{id}", "staff", func(c *Call) (any, error) {
		var u User
		err := c.DB.First(&u, "id = ?", c.R.PathValue("id")).Error
		return u, found(err)
	})
	s.route(r, "POST "+users, "manage", createUser)
	for pattern, action := range map[string]string{
		"PATCH " + users + "/{id}":               "update",
		"POST " + users + "/{id}/reset-password": "reset_password",
		"POST " + users + "/{id}/reset-totp":     "reset_totp",
		"DELETE " + users + "/{id}":              "delete",
	} {
		s.route(r, pattern, "manage", func(c *Call) (any, error) { return changeUser(c, action) })
	}
	s.route(r, "GET /api/admin/settings", "super", settings)
	s.route(r, "PUT /api/admin/settings", "super", settings)
	s.route(r, "GET /api/admin/audit-logs", "staff", auditLogs)
	s.route(r, "GET /api/admin/overview", "staff", overview)
}

func allowRole(actor User, role string) error {
	switch role {
	case "user":
		return nil
	case "admin", "super_admin", "auditor":
		if actor.Role == "super_admin" {
			return nil
		}
		return fail(403, "仅超级管理员可以管理后台账号")
	default:
		return fail(400, "角色无效")
	}
}

func validateUsername(c *Call, raw, id string) (string, error) {
	name, err := normalizeUsername(raw)
	if err != nil {
		return "", err
	}
	var n int64
	if err = c.DB.Model(&User{}).Where("username = ? AND id <> ?", name, id).Count(&n).Error; err != nil {
		return "", err
	}
	if n != 0 {
		return "", fail(409, "用户名已存在")
	}
	return name, nil
}

func passwordForAdmin(raw string) (string, error) {
	if len(raw) < 12 || len(raw) > 128 {
		return "", fail(400, "密码需为 12 到 128 字节")
	}
	return hashPassword(raw)
}

func userSummary(u User) map[string]any {
	return map[string]any{"username": u.Username, "role": u.Role, "disabled": u.Disabled, "totpBound": u.TOTPSecret != ""}
}

func createUser(c *Call) (any, error) {
	var in struct{ Username, Password, Role string }
	if err := decode(c, &in); err != nil {
		return nil, err
	}
	if err := allowRole(c.User, in.Role); err != nil {
		return nil, err
	}
	name, err := validateUsername(c, in.Username, "")
	if err != nil {
		return nil, err
	}
	hash, err := passwordForAdmin(in.Password)
	if err != nil {
		return nil, err
	}
	u := User{ID: randomID(), Username: name, Role: in.Role, PasswordHash: hash, Version: 1}
	if err = c.DB.Create(&u).Error; err != nil {
		return nil, err
	}
	c.Audit("user.create", u.ID, nil, userSummary(u))
	c.Changed()
	return u, nil
}

func patchUser(c *Call, u *User) error {
	var in struct {
		Username, Role *string
		Disabled       *bool
	}
	if err := decode(c, &in); err != nil {
		return err
	}
	if in.Username == nil && in.Role == nil && in.Disabled == nil {
		return fail(400, "需要修改字段")
	}
	if in.Username != nil {
		name, err := validateUsername(c, *in.Username, u.ID)
		if err != nil {
			return err
		}
		u.Username = name
	}
	if in.Role != nil {
		if err := allowRole(c.User, *in.Role); err != nil {
			return err
		}
		u.Role = *in.Role
	}
	if in.Disabled != nil {
		u.Disabled = *in.Disabled
	}
	return nil
}

func changeUser(c *Call, action string) (any, error) {
	var u User
	if err := c.DB.First(&u, "id = ?", c.R.PathValue("id")).Error; err != nil {
		return nil, found(err)
	}
	if err := allowRole(c.User, u.Role); err != nil {
		return nil, err
	}
	before := u
	switch action {
	case "update":
		if err := patchUser(c, &u); err != nil {
			return nil, err
		}
	case "reset_password":
		var in struct{ Password string }
		if err := decode(c, &in); err != nil {
			return nil, err
		}
		hash, err := passwordForAdmin(in.Password)
		if err != nil {
			return nil, err
		}
		u.PasswordHash, u.Failures, u.LockedUntilMS = hash, 0, 0
	case "reset_totp":
		u.TOTPSecret, u.LastTOTPStep = "", 0
	case "delete":
		var n int64
		if err := c.DB.Model(&Policy{}).Where("subject_type = ? AND subject_id = ?", "user", u.ID).Count(&n).Error; err != nil {
			return nil, err
		}
		if n != 0 {
			return nil, fail(409, "请先移除该用户的直接授权策略")
		}
	}
	if before.Role == "super_admin" && !before.Disabled && (action == "delete" || u.Disabled || u.Role != "super_admin") {
		var others int64
		if err := c.DB.Model(&User{}).Where("id <> ? AND role = ? AND disabled = ?", u.ID, "super_admin", false).Count(&others).Error; err != nil {
			return nil, err
		}
		if others == 0 {
			return nil, fail(409, "至少保留一个启用的超级管理员")
		}
	}

	// 作废旧凭据，防止停用再启用后恢复原登录。
	for _, m := range []any{&RefreshToken{}, &Challenge{}} {
		if err := c.DB.Where("user_id = ?", u.ID).Delete(m).Error; err != nil {
			return nil, err
		}
	}
	if action == "delete" {
		if err := c.DB.Where("user_id = ?", u.ID).Delete(&UserGroupMember{}).Error; err != nil {
			return nil, err
		}
		if err := c.DB.Delete(&u).Error; err != nil {
			return nil, err
		}
		c.Audit("user.delete", u.ID, userSummary(before), nil)
		c.Changed()
		return nil, nil
	}
	u.Version++
	if err := c.DB.Save(&u).Error; err != nil {
		return nil, err
	}
	after := userSummary(u)
	if action == "reset_password" {
		after["passwordReset"] = true
	}
	c.Audit("user."+action, u.ID, userSummary(before), after)
	c.Changed()
	return u, nil
}

func settings(c *Call) (any, error) {
	before, err := requireTOTP(c.DB)
	if err != nil {
		return nil, err
	}
	result := map[string]bool{"requireTotp": before}
	if c.R.Method != http.MethodPut {
		return result, nil
	}
	var in struct {
		RequireTOTP *bool `json:"requireTotp"`
	}
	if err = decode(c, &in); err != nil {
		return nil, err
	}
	if in.RequireTOTP == nil {
		return nil, fail(400, "需要 requireTotp")
	}
	after := *in.RequireTOTP
	if err = setRequireTOTP(c.DB, after); err != nil {
		return nil, err
	}
	updated := map[string]bool{"requireTotp": after}
	c.Audit("settings.update", "require_totp", result, updated)
	return updated, nil
}

func auditLogs(c *Call) (any, error) {
	q := c.DB.Model(&AdminAuditLog{})
	p := c.R.URL.Query()
	if id := p.Get("actorId"); id != "" {
		q = q.Where("actor_id = ?", id)
	}
	if action := p.Get("action"); action != "" {
		q = q.Where("action = ?", action)
	}
	var from int64
	for _, key := range []string{"fromMs", "toMs"} {
		if !p.Has(key) {
			continue
		}
		ms, err := strconv.ParseInt(p.Get(key), 10, 64)
		if err != nil || ms < from {
			return nil, fail(400, "时间范围无效")
		}
		if key == "fromMs" {
			from = ms
			q = q.Where("at_ms >= ?", ms)
		} else {
			q = q.Where("at_ms <= ?", ms)
		}
	}
	return list[AdminAuditLog](c, q.Order("at_ms DESC"))
}

func overview(c *Call) (any, error) {
	var devices []Device
	if err := c.DB.Select("id", "state").Find(&devices).Error; err != nil {
		return nil, err
	}
	online, pending := 0, 0
	for _, d := range devices {
		if d.State == "active" && c.S.Online(d.ID) {
			online++
		}
		if d.State == "pending" {
			pending++
		}
	}
	var active int64
	if c.S.ActiveSessions != nil {
		active = int64(c.S.ActiveSessions())
	} else if err := c.DB.Model(&Session{}).Where("state = ?", "established").Count(&active).Error; err != nil {
		return nil, err
	}
	return map[string]int64{"onlineDevices": int64(online), "activeSessions": active, "pendingDevices": int64(pending)}, nil
}
