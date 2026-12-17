package control

import (
	"crypto/ed25519"
	"encoding/hex"
	"net/http"
	"strings"

	deskv1 "desk/server/internal/pb/desk/v1"
	"gorm.io/gorm"
)

func (s *Server) deviceRoutes(r *http.ServeMux) {
	const tokens = "/api/admin/enrollment-tokens"
	const devices = "/api/admin/devices"
	s.route(r, "POST /api/device/enroll", "public", enrollDevice)
	s.route(r, "POST /api/client/register-device", "login", registerDesktop)
	s.route(r, "POST "+tokens, "manage", createEnrollmentToken)
	s.route(r, "GET "+tokens, "staff", func(c *Call) (any, error) {
		return list[EnrollmentToken](c, c.DB.Model(&EnrollmentToken{}))
	})
	s.route(r, "POST "+tokens+"/{id}/revoke", "manage", revokeEnrollmentToken)
	s.route(r, "GET "+devices, "staff", func(c *Call) (any, error) {
		start, size, err := paging(c)
		if err != nil {
			return nil, err
		}
		var total int64
		if err := c.DB.Model(&Device{}).Count(&total).Error; err != nil {
			return nil, err
		}
		var devices []Device
		if err := c.DB.Order("id").Offset(start).Limit(size).Find(&devices).Error; err != nil {
			return nil, err
		}
		rows := make([]inventoryDevice, 0, len(devices))
		for _, d := range devices {
			rows = append(rows, s.inventory(d))
		}
		return map[string]any{"items": rows, "total": total}, nil
	})
	s.route(r, "GET "+devices+"/{id}", "staff", withDevice("read"))
	s.route(r, "PATCH "+devices+"/{id}", "manage", withDevice("rename"))
	s.route(r, "DELETE "+devices+"/{id}", "manage", withDevice("delete"))
	s.route(r, "POST "+devices+"/{id}/secure-desktop", "manage", updateSecureDesktop)
	for _, action := range []string{"approve", "disable", "enable"} {
		s.route(r, "POST "+devices+"/{id}/"+action, "manage", withDevice(action))
	}
}

func createEnrollmentToken(c *Call) (any, error) {
	var in struct {
		GroupID     string `json:"groupId"`
		MaxUses     int    `json:"maxUses"`
		ExpiresAtMS int64  `json:"expiresAtMs"`
	}
	if err := decode(c, &in); err != nil {
		return nil, err
	}
	if in.MaxUses < 1 || in.ExpiresAtMS <= c.Now {
		return nil, fail(400, "次数须为正数且过期时间须晚于当前时间")
	}
	if in.GroupID != "" {
		var group DeviceGroup
		if err := c.DB.Take(&group, "id = ?", in.GroupID).Error; err != nil {
			return nil, found(err)
		}
		in.GroupID = group.ID
	}
	raw := randomToken()
	token := EnrollmentToken{ID: randomID(), TokenHash: digest(raw), GroupID: in.GroupID, MaxUses: in.MaxUses, ExpiresAtMS: in.ExpiresAtMS, CreatedBy: c.User.ID}
	if err := c.DB.Create(&token).Error; err != nil {
		return nil, err
	}
	c.Audit("enrollment_token.create", token.ID, nil, in)
	return map[string]string{"id": token.ID, "token": raw}, nil
}

func revokeEnrollmentToken(c *Call) (any, error) {
	var token EnrollmentToken
	if err := c.DB.Take(&token, "id = ?", c.R.PathValue("id")).Error; err != nil {
		return nil, found(err)
	}
	if token.Revoked {
		return nil, fail(409, "令牌已撤销")
	}
	if err := c.DB.Model(&token).Update("revoked", true).Error; err != nil {
		return nil, err
	}
	c.Audit("enrollment_token.revoke", token.ID, map[string]bool{"revoked": false}, map[string]bool{"revoked": true})
	return nil, nil
}

func validDeviceText(value string, maxBytes int) bool {
	return len(value) <= maxBytes && !strings.ContainsRune(value, '\x00')
}

type registration struct {
	PublicKey     string `json:"publicKey"`
	Hostname      string `json:"hostname"`
	OS            string `json:"os"`
	OSVersion     string `json:"osVersion"`
	ClientVersion string `json:"clientVersion"`
}

func (in registration) device(now int64, method string) (Device, error) {
	key, err := hex.DecodeString(in.PublicKey)
	if err != nil || len(key) != ed25519.PublicKeySize {
		return Device{}, fail(400, "设备公钥必须是十六进制编码的 32 字节")
	}
	in.Hostname = strings.TrimSpace(in.Hostname)
	in.OS = strings.TrimSpace(in.OS)
	if in.Hostname == "" || !validDeviceText(in.Hostname, 128) ||
		in.OS == "" || !validDeviceText(in.OS, 64) ||
		!validDeviceText(in.OSVersion, 64) || !validDeviceText(in.ClientVersion, 64) {
		return Device{}, fail(400, "设备信息无效")
	}
	return Device{ID: randomID(), Name: in.Hostname, Hostname: in.Hostname, OS: in.OS, OSVersion: in.OSVersion, ClientVersion: in.ClientVersion, PublicKey: hex.EncodeToString(key), State: "pending", Method: method, EnrolledAtMS: now}, nil
}

func registrationReceipt(c *Call, d Device) map[string]string {
	return map[string]string{"deviceId": d.ID, "state": d.State, "keyId": c.S.Signer.KeyID(), "ticketPublicKey": hex.EncodeToString(c.S.Signer.PublicKey())}
}

func registerDesktop(c *Call) (any, error) {
	if c.Client != "desktop" {
		return nil, fail(403, "NOT_AUTHORIZED")
	}
	var in registration
	if err := decode(c, &in); err != nil {
		return nil, err
	}
	d, err := in.device(c.Now, "desktop")
	if err != nil {
		return nil, err
	}
	// 登录只证明用户身份。重试只能读取回执，设备仍须通过信令签名证明持有私钥。
	var existing Device
	result := c.DB.Where("public_key = ?", d.PublicKey).Limit(1).Find(&existing)
	if result.Error != nil {
		return nil, result.Error
	}
	if result.RowsAffected != 0 {
		if existing.Method != "desktop" && existing.Method != "approval" {
			return nil, fail(409, "设备已入网")
		}
		return registrationReceipt(c, existing), nil
	}
	var removed int64
	if err := c.DB.Model(&DeletedDesktopKey{}).Where("key_hash = ?", digest(d.PublicKey)).Count(&removed).Error; err != nil {
		return nil, err
	}
	if removed != 0 {
		return nil, fail(409, "设备已删除，请重新入网")
	}
	if err := c.DB.Create(&d).Error; err != nil {
		return nil, err
	}
	c.Changed()
	return registrationReceipt(c, d), nil
}

func enrollDevice(c *Call) (any, error) {
	var in struct {
		registration
		Token *string `json:"token"`
	}
	if err := decode(c, &in); err != nil {
		return nil, err
	}
	d, err := in.device(c.Now, "approval")
	if err != nil {
		return nil, err
	}
	var token EnrollmentToken
	if in.Token != nil {
		// 令牌检查和扣次合并为条件更新。建机、入组及授权重判失败会一起回滚。
		h := digest(*in.Token)
		res := c.DB.Model(&EnrollmentToken{}).Where("token_hash = ? AND revoked = ? AND expires_at_ms > ? AND uses < max_uses", h, false, c.Now).Update("uses", gorm.Expr("uses + ?", 1))
		if res.Error != nil {
			return nil, res.Error
		}
		if res.RowsAffected != 1 {
			return nil, fail(403, "入网令牌无效")
		}
		if err := c.DB.Take(&token, "token_hash = ?", h).Error; err != nil {
			return nil, err
		}
		d.State, d.Method = "active", "token"
	}
	var existing int64
	if err := c.DB.Model(&Device{}).Where("public_key = ?", d.PublicKey).Count(&existing).Error; err != nil {
		return nil, err
	}
	if existing > 0 {
		return nil, fail(409, "设备已入网")
	}
	if err := c.DB.Create(&d).Error; err != nil {
		return nil, err
	}
	if token.GroupID != "" {
		var group DeviceGroup
		if err := c.DB.Take(&group, "id = ?", token.GroupID).Error; err != nil {
			return nil, found(err)
		}
		if err := c.DB.Create(&DeviceGroupMember{GroupID: group.ID, DeviceID: d.ID}).Error; err != nil {
			return nil, err
		}
	}
	c.Changed()
	return registrationReceipt(c, d), nil
}

type inventoryDevice struct {
	Device
	Online               bool   `json:"online"`
	RemoteControlAllowed *bool  `json:"remoteControlAllowed"`
	MacosScreenRecording string `json:"macosScreenRecording"`
	MacosAccessibility   string `json:"macosAccessibility"`
	// 在线时设备端是否具备安全桌面能力：独立服务的 Windows，且版本能启动安全 worker。
	// 旧版设备视为不具备。离线时不返回。
	SupportsSecureDesktop *bool `json:"supportsSecureDesktop,omitempty"`
	// 在线的是登录客户端的本机设备，不是独立服务；这样的设备没有安全桌面。离线时不返回。
	DesktopClient bool `json:"desktopClient,omitempty"`
	// 在线的被控端能应答日志调阅，见 device_log.go。离线或版本不支持时不返回。
	ServiceLog bool `json:"serviceLog,omitempty"`
}

func (s *Server) inventory(d Device) inventoryDevice {
	status := s.AgentStatus(d.ID)
	label := func(p deskv1.MacosPermissionStatus) string {
		switch p {
		case deskv1.MacosPermissionStatus_MACOS_PERMISSION_STATUS_GRANTED:
			return "granted"
		case deskv1.MacosPermissionStatus_MACOS_PERMISSION_STATUS_DENIED:
			return "denied"
		default:
			return "unknown"
		}
	}
	row := inventoryDevice{
		Device:               d,
		Online:               s.deviceOnline(d),
		MacosScreenRecording: label(status.GetMacosScreenRecording()),
		MacosAccessibility:   label(status.GetMacosAccessibility()),
		ServiceLog:           s.hub.logReady(d.ID) == nil,
	}
	if row.Online && status != nil {
		row.RemoteControlAllowed = status.RemoteControlAllowed
		row.DesktopClient = desktopClient(status)
		if secureCapable(d) && !row.DesktopClient {
			supported := status.GetSupportsSecureDesktop()
			row.SupportsSecureDesktop = &supported
		}
	}
	return row
}

func (s *Server) deviceOnline(d Device) bool {
	return (d.State == "active" || d.State == "pending") && s.Online(d.ID)
}

func withDevice(action string) func(*Call) (any, error) {
	return func(c *Call) (any, error) {
		var d Device
		if err := c.DB.Take(&d, "id = ?", c.R.PathValue("id")).Error; err != nil {
			return nil, found(err)
		}
		summary := func() map[string]string { return map[string]string{"name": d.Name, "state": d.State} }
		before := summary()
		switch action {
		case "read":
			return c.S.inventory(d), nil
		case "rename":
			var in struct {
				Name string `json:"name"`
			}
			if err := decode(c, &in); err != nil {
				return nil, err
			}
			d.Name = strings.TrimSpace(in.Name)
			if d.Name == "" || !validDeviceText(d.Name, 128) {
				return nil, fail(400, "设备名称无效")
			}
		case "delete":
			var references int64
			if err := c.DB.Model(&Policy{}).Where("target_type = ? AND target_id = ?", "device", d.ID).Count(&references).Error; err != nil {
				return nil, err
			}
			if references > 0 {
				return nil, fail(409, "设备仍被策略引用")
			}
			if err := c.DB.Where("device_id = ?", d.ID).Delete(&DeviceGroupMember{}).Error; err != nil {
				return nil, err
			}
			if d.Method == "desktop" {
				if err := c.DB.Create(&DeletedDesktopKey{KeyHash: digest(d.PublicKey)}).Error; err != nil {
					return nil, err
				}
			}
			if err := c.DB.Delete(&d).Error; err != nil {
				return nil, err
			}
			c.Audit("device.delete", d.ID, before, nil)
			c.After(func() { c.S.deviceChanged(d.ID, "deleted") })
			c.Changed()
			return nil, nil
		default:
			switch {
			case action == "approve" && d.State == "pending", action == "enable" && d.State == "disabled":
				d.State = "active"
			case action == "disable" && d.State == "active":
				d.State = "disabled"
			default:
				return nil, fail(409, "设备当前状态不允许此操作")
			}
			c.Changed()
		}
		if err := c.DB.Model(&d).Select("Name", "State").Updates(&d).Error; err != nil {
			return nil, err
		}
		c.Audit("device."+action, d.ID, before, summary())
		if action == "rename" {
			return c.S.inventory(d), nil
		}
		var result inventoryDevice
		c.After(func() {
			c.S.deviceChanged(d.ID, d.State)
			// 设备在线状态只在提交后切换。审批响应应反映刚完成的切换。
			var latest Device
			if err := c.S.DB.Select("last_online_ms").Take(&latest, "id = ?", d.ID).Error; err == nil {
				d.LastOnlineMS = latest.LastOnlineMS
			}
			result = c.S.inventory(d)
		})
		return &result, nil
	}
}
