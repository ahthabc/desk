package control

import (
	"net/http"
	"strings"
	"unicode/utf8"
)

func (s *Server) groupRoutes(r *http.ServeMux) {
	registerGroup[UserGroup](s, r, "/api/admin/user-groups", "user_group")
	registerGroup[DeviceGroup](s, r, "/api/admin/device-groups", "device_group")
}

// 两类组字段相同，GORM 通过具体模型 T 选择表。
func registerGroup[T UserGroup | DeviceGroup](s *Server, r *http.ServeMux, path, kind string) {
	s.route(r, "GET "+path, "staff", func(c *Call) (any, error) {
		return list[T](c, c.DB.Model(new(T)))
	})
	s.route(r, "POST "+path, "manage", func(c *Call) (any, error) {
		name, err := groupName[T](c, "")
		if err != nil {
			return nil, err
		}
		g := T(UserGroup{ID: randomID(), Name: name})
		if err := c.DB.Create(&g).Error; err != nil {
			return nil, err
		}
		c.Audit(kind+".create", UserGroup(g).ID, nil, g)
		c.Changed()
		return g, nil
	})

	item := path + "/{id}"
	for pattern, op := range map[string]string{
		"GET " + item:                            "detail",
		"PATCH " + item:                          "update",
		"DELETE " + item:                         "delete",
		"GET " + item + "/members":               "members",
		"PUT " + item + "/members/{memberId}":    "add",
		"DELETE " + item + "/members/{memberId}": "remove",
	} {
		scope := "manage"
		if op == "detail" || op == "members" {
			scope = "staff"
		}
		s.route(r, pattern, scope, func(c *Call) (any, error) {
			var g T
			if err := c.DB.First(&g, "id = ?", c.R.PathValue("id")).Error; err != nil {
				return nil, found(err)
			}
			id := UserGroup(g).ID
			switch op {
			case "detail":
				return g, nil
			case "update":
				name, err := groupName[T](c, id)
				if err != nil {
					return nil, err
				}
				before := g
				g = T(UserGroup{ID: id, Name: name})
				if err = c.DB.Save(&g).Error; err != nil {
					return nil, err
				}
				c.Audit(kind+".update", id, before, g)
			case "delete":
				if err := checkGroupUnused(c, kind, id); err != nil {
					return nil, err
				}
				if err := c.DB.Delete(&g).Error; err != nil {
					return nil, err
				}
				c.Audit(kind+".delete", id, g, nil)
				c.Changed()
				return nil, nil
			case "members":
				return listMembers(c, kind, id)
			default:
				return changeMember(c, kind, id, op)
			}
			c.Changed()
			return g, nil
		})
	}
}

func groupName[T UserGroup | DeviceGroup](c *Call, id string) (string, error) {
	var in struct{ Name string }
	if err := decode(c, &in); err != nil {
		return "", err
	}
	name := strings.TrimSpace(in.Name)
	if name == "" || utf8.RuneCountInString(name) > 128 {
		return "", fail(400, "组名需为 1 到 128 个字符")
	}
	if strings.ContainsRune(name, 0) {
		return "", fail(400, "组名不能包含空字符")
	}
	var n int64
	if err := c.DB.Model(new(T)).Where("name = ? AND id <> ?", name, id).Count(&n).Error; err != nil {
		return "", err
	}
	if n != 0 {
		return "", fail(409, "组名已存在")
	}
	return name, nil
}

func checkGroupUnused(c *Call, kind, id string) error {
	var n int64
	var member any = &UserGroupMember{}
	policy := c.DB.Model(&Policy{})
	if kind == "user_group" {
		policy = policy.Where("subject_type = ? AND subject_id = ?", kind, id)
	} else {
		policy = policy.Where("target_type = ? AND target_id = ?", kind, id)
		member = &DeviceGroupMember{}
	}
	if err := policy.Count(&n).Error; err != nil {
		return err
	}
	if n > 0 {
		return fail(409, "请先移除引用该组的授权策略")
	}
	if err := c.DB.Model(member).Where("group_id = ?", id).Count(&n).Error; err != nil {
		return err
	}
	if n > 0 {
		return fail(409, "请先移除组成员")
	}
	if kind == "device_group" {
		if err := c.DB.Model(&EnrollmentToken{}).Where("group_id = ? AND revoked = ? AND expires_at_ms > ? AND uses < max_uses", id, false, c.Now).Count(&n).Error; err != nil {
			return err
		}
		if n > 0 {
			return fail(409, "请先撤销引用该组的有效令牌")
		}
		return c.DB.Model(&EnrollmentToken{}).Where("group_id = ?", id).Update("group_id", "").Error
	}
	return nil
}

func listMembers(c *Call, kind, id string) (any, error) {
	if kind == "user_group" {
		ids := c.DB.Model(&UserGroupMember{}).Select("user_id").Where("group_id = ?", id)
		return list[User](c, c.DB.Model(&User{}).Where("id IN (?)", ids))
	}
	ids := c.DB.Model(&DeviceGroupMember{}).Select("device_id").Where("group_id = ?", id)
	return list[Device](c, c.DB.Model(&Device{}).Where("id IN (?)", ids))
}

func changeMember(c *Call, kind, id, op string) (any, error) {
	var rel any
	key := c.R.PathValue("memberId")
	if kind == "user_group" {
		var u User
		if err := c.DB.First(&u, "id = ?", key).Error; err != nil {
			return nil, found(err)
		}
		if err := allowRole(c.User, u.Role); err != nil {
			return nil, err
		}
		rel = &UserGroupMember{GroupID: id, UserID: u.ID}
	} else {
		var d Device
		if err := c.DB.First(&d, "id = ?", key).Error; err != nil {
			return nil, found(err)
		}
		rel = &DeviceGroupMember{GroupID: id, DeviceID: d.ID}
	}
	if op == "add" {
		var n int64
		if err := c.DB.Model(rel).Where(rel).Count(&n).Error; err != nil {
			return nil, err
		}
		if n != 0 {
			return nil, fail(409, "成员已存在")
		}
		if err := c.DB.Create(rel).Error; err != nil {
			return nil, err
		}
		c.Audit(kind+".add", id, nil, rel)
	} else {
		tx := c.DB.Delete(rel)
		if tx.Error != nil {
			return nil, tx.Error
		}
		if tx.RowsAffected == 0 {
			return nil, fail(404, "成员不存在")
		}
		c.Audit(kind+".remove", id, rel, nil)
	}
	c.Changed()
	return nil, nil
}
