package control

import (
	deskv1 "desk/server/internal/pb/desk/v1"
)

// 安全桌面访问只由后台的设备策略决定：管理员在后台为某台设备打开后，拥有完全控制
// 权限的账号即可远程打开它的登录界面、锁屏和 UAC 提示。设备端不再有本机开关
// （2026-12-15 修订，取代原设计的两把钥匙）。设备只需具备能力：独立服务入网的
// Windows，且版本能启动安全 worker（随状态上报）。
// 设计见 docs/superpowers/specs/2026-12-13-windows-secure-desktop-design.md 第 4 节。

// secureCapable 只看设备本身：独立服务入网的 Windows 设备才可能支持。
func secureCapable(d Device) bool {
	return d.OS == "windows" && d.Method != "desktop"
}

// desktopClient：在线的是登录客户端的本机设备，不是独立服务。独立服务从不设置本机
// 开关；经待审批流程登记的旧客户端在设备表里与独立服务无法区分，只有状态能说明。
func desktopClient(status *deskv1.AgentStatus) bool {
	return status != nil && status.RemoteControlAllowed != nil
}

// secureEligible 判定一次连接能否获得安全桌面许可，具体桌面还须是控制台。
func secureEligible(d Device, permission string, status *deskv1.AgentStatus) bool {
	return secureScope(d, permission, status) == "granted"
}

// secureScope 说明这次连接能否带安全桌面许可，不能时卡在哪里。主控端据此区分
// 「需要完全控制权限」「设备不支持」「管理员未开启」。仅查看永不获得；设备不具备
// 能力优先于策略，因为打开了也无用。不支持安全桌面的设备返回空。
func secureScope(d Device, permission string, status *deskv1.AgentStatus) string {
	switch {
	case !secureCapable(d):
		return ""
	case desktopClient(status):
		// 登录客户端的本机设备没有安全桌面，登记方式可能看不出来。
		return ""
	case permission != "control":
		return "view"
	case !status.GetSupportsSecureDesktop():
		return "device"
	case !d.SecureDesktopAccess:
		return "policy"
	}
	return "granted"
}

// grantChoices 按本次连接的许可调整桌面列表：无许可时隐藏登录界面，
// 有许可时锁定的控制台也可以请求 Ctrl+Alt+Delete。
func grantChoices(choices []desktopChoice, secure bool) []desktopChoice {
	out := make([]desktopChoice, 0, len(choices))
	for _, c := range choices {
		if c.LogonScreen && !secure {
			continue
		}
		if secure && c.Transport == "console" {
			c.CanRequestSAS = c.sas
		}
		out = append(out, c)
	}
	return out
}

func updateSecureDesktop(c *Call) (any, error) {
	var in struct {
		Enabled *bool `json:"enabled"`
	}
	if err := decode(c, &in); err != nil {
		return nil, err
	}
	if in.Enabled == nil {
		return nil, fail(400, "缺少 enabled")
	}
	var d Device
	if err := c.DB.Take(&d, "id = ?", c.R.PathValue("id")).Error; err != nil {
		return nil, found(err)
	}
	if !secureCapable(d) {
		return nil, fail(409, "仅独立服务入网的 Windows 设备支持安全桌面访问")
	}
	before := map[string]bool{"secureDesktopAccess": d.SecureDesktopAccess}
	d.SecureDesktopAccess = *in.Enabled
	if err := c.DB.Model(&d).Select("SecureDesktopAccess").Updates(&d).Error; err != nil {
		return nil, err
	}
	c.Audit("device.secure_desktop", d.ID, before, map[string]bool{"secureDesktopAccess": d.SecureDesktopAccess})
	// 关闭时由同一事务里的会话复查撤销带许可的会话。
	c.Changed()
	return c.S.inventory(d), nil
}
