package control

import (
	"strings"

	deskv1 "desk/server/internal/pb/desk/v1"
	"gorm.io/gorm"
)

// Session 保留签发时的身份快照，不依赖账号或设备行的生命周期。
// 只保存签票所需的审计事实，不保存票据或临时密钥。
type Session struct {
	ID           string `gorm:"size:32;primaryKey" json:"id"`
	UserID       string `gorm:"size:32;index" json:"userId"`
	Username     string `gorm:"size:64" json:"username"`
	DeviceID     string `gorm:"size:32;index" json:"deviceId"`
	DeviceName   string `json:"deviceName"`
	Permission   string `gorm:"size:16" json:"permission"`
	ControllerIP string `gorm:"column:controller_ip;size:64" json:"controllerIp"`
	RelayAddr    string `json:"relayAddr"`
	DesktopID    string `gorm:"size:32" json:"desktopId,omitempty"`
	ReconnectOf  string `gorm:"size:32" json:"reconnectOf,omitempty"`
	// 票据签入的安全桌面许可。设备策略关闭时据此撤销。
	SecureDesktop bool   `gorm:"not null;default:false" json:"secureDesktop"`
	State         string `gorm:"size:16;index" json:"state"`
	Path          string `gorm:"size:16" json:"path"`
	Reason        string `gorm:"size:64" json:"reason"`
	IssuedAtMS    int64  `gorm:"column:issued_at_ms;index" json:"issuedAtMs"`
	ReservedAtMS  int64  `gorm:"column:reserved_at_ms" json:"reservedAtMs,omitempty"`
	StartedAtMS   int64  `gorm:"column:started_at_ms" json:"startedAtMs,omitempty"`
	EndedAtMS     int64  `gorm:"column:ended_at_ms" json:"endedAtMs,omitempty"`
	RevokedAtMS   int64  `gorm:"column:revoked_at_ms" json:"revokedAtMs,omitempty"`
	EndEstimated  bool   `json:"endEstimated"`
	SeenEvents    uint32 `json:"-"`
}

func (row *Session) terminal() bool {
	return row.State == "ended" || row.State == "failed"
}

func (row *Session) revoke(now int64) {
	if row.terminal() {
		return
	}
	if row.State == "established" {
		row.State = "ended"
	} else {
		row.State = "failed"
	}
	row.Reason = "REVOKED"
	row.RevokedAtMS = now
}

func reasonCode(reason string) deskv1.Reason {
	return deskv1.Reason(deskv1.Reason_value["REASON_"+strings.ToUpper(reason)])
}

func permissionCode(level string) deskv1.Permission {
	switch level {
	case "control":
		return deskv1.Permission_PERMISSION_CONTROL
	case "view":
		return deskv1.Permission_PERMISSION_VIEW
	default:
		return deskv1.Permission_PERMISSION_UNSPECIFIED
	}
}

func covers(granted deskv1.Permission, level string) bool {
	requested := permissionCode(level)
	return requested != deskv1.Permission_PERMISSION_UNSPECIFIED && (granted == requested || granted == deskv1.Permission_PERMISSION_CONTROL)
}

func sessionAllowed(tx *gorm.DB, row *Session) (bool, error) {
	granted, err := Authorize(tx, row.UserID, row.DeviceID)
	return err == nil && covers(granted, row.Permission), err
}
