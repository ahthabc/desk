package control

import (
	"strings"

	deskv1 "desk/server/internal/pb/desk/v1"
)

// 安全桌面访问需要两把钥匙：后台设备策略和设备端本机钥匙（随状态上报）。
// 设计见 docs/superpowers/specs/2026-12-13-windows-secure-desktop-design.md 第 4 节，
// macOS 锁屏见 2026-12-14-macos-lock-screen-design.md。

func isMacOS(os string) bool {
	return strings.EqualFold(os, "macos") || strings.EqualFold(os, "darwin")
}

// secureCapable 只看设备本身：独立服务入网的 Windows 设备，或任意方式入网的 macOS 设备。
// macOS 桌面客户端以本机开启的无人值守作为设备端钥匙。
func secureCapable(d Device) bool {
	return d.OS == "windows" && d.Method != "desktop" || isMacOS(d.OS)
}

// secureEligible 判定一次连接能否获得安全桌面许可，具体桌面还须是控制台。
func secureEligible(d Device, permission string, status *deskv1.AgentStatus) bool {
	return secureCapable(d) && d.SecureDesktopAccess && status.GetSupportsSecureDesktop() && permission == "control"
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
		return nil, fail(409, "仅独立服务入网的 Windows 设备和 macOS 设备支持安全桌面访问")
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
