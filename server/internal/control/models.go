package control

// 不把口令、密钥、令牌摘要或凭据代次暴露给 JSON 层。
type User struct {
	ID            string `gorm:"size:32;primaryKey" json:"id"`
	Username      string `gorm:"size:64;uniqueIndex;not null" json:"username"`
	Role          string `gorm:"size:16" json:"role"`
	Disabled      bool   `json:"disabled"`
	PasswordHash  string `json:"-"`
	TOTPSecret    string `gorm:"column:totp_secret" json:"-"`
	LastTOTPStep  int64  `gorm:"column:last_totp_step" json:"-"`
	LockedUntilMS int64  `gorm:"column:locked_until_ms" json:"-"`
	Failures      int    `json:"-"`
	Version       int64  `json:"-"`
}
type RefreshToken struct {
	ID          string `gorm:"size:32;primaryKey" json:"-"`
	UserID      string `gorm:"size:32;index" json:"-"`
	TokenHash   string `gorm:"size:64;uniqueIndex" json:"-"`
	Client      string `json:"-"`
	ExpiresAtMS int64  `gorm:"column:expires_at_ms;index" json:"-"`
	Version     int64  `json:"-"`
	Revoked     bool   `json:"-"`
}
type Challenge struct {
	ID          string `gorm:"size:32;primaryKey" json:"-"`
	UserID      string `gorm:"size:32;index" json:"-"`
	TokenHash   string `gorm:"size:64;uniqueIndex" json:"-"`
	Client      string `json:"-"`
	Purpose     string `json:"-"`
	Secret      string `json:"-"`
	ExpiresAtMS int64  `gorm:"column:expires_at_ms;index" json:"-"`
	Version     int64  `json:"-"`
}
type Setting struct {
	Key   string `gorm:"size:64;primaryKey"`
	Value string
}
type UserGroup struct {
	ID   string `gorm:"size:32;primaryKey" json:"id"`
	Name string `gorm:"size:128;uniqueIndex" json:"name"`
}
type DeviceGroup UserGroup
type UserGroupMember struct {
	GroupID string `gorm:"size:32;primaryKey" json:"groupId"`
	UserID  string `gorm:"size:32;primaryKey;index" json:"userId"`
}
type DeviceGroupMember struct {
	GroupID  string `gorm:"size:32;primaryKey" json:"groupId"`
	DeviceID string `gorm:"size:32;primaryKey;index" json:"deviceId"`
}
type Device struct {
	ID            string `gorm:"size:32;primaryKey" json:"id"`
	Name          string `json:"name"`
	Hostname      string `json:"hostname"`
	OS            string `json:"os"`
	OSVersion     string `json:"osVersion"`
	ClientVersion string `json:"clientVersion"`
	PublicKey     string `gorm:"size:64;uniqueIndex" json:"publicKey"`
	State         string `gorm:"size:16;index" json:"state"`
	Method        string `json:"method"`
	EnrolledAtMS  int64  `gorm:"column:enrolled_at_ms" json:"enrolledAtMs"`
	LastOnlineMS  int64  `gorm:"column:last_online_ms" json:"lastOnlineMs"`
	// 后台的安全桌面访问开关，默认关闭，是唯一的钥匙。打开后，拥有完全控制权限的
	// 账号可以远程打开这台设备的登录界面、锁屏和 UAC 提示。
	SecureDesktopAccess bool `gorm:"not null;default:false" json:"secureDesktopAccess"`
}

// 只保留公钥摘要，防止桌面客户端下一次登录时自动恢复管理员删除的设备。
type DeletedDesktopKey struct {
	KeyHash string `gorm:"size:64;primaryKey" json:"-"`
}

type EnrollmentToken struct {
	ID          string `gorm:"size:32;primaryKey" json:"id"`
	TokenHash   string `gorm:"size:64;uniqueIndex" json:"-"`
	GroupID     string `gorm:"size:32;index" json:"groupId"`
	CreatedBy   string `json:"createdBy"`
	MaxUses     int    `json:"maxUses"`
	Uses        int    `json:"uses"`
	ExpiresAtMS int64  `gorm:"column:expires_at_ms" json:"expiresAtMs"`
	Revoked     bool   `json:"revoked"`
}
type Policy struct {
	ID          string `gorm:"size:32;primaryKey" json:"id"`
	Name        string `json:"name"`
	SubjectType string `gorm:"size:16" json:"subjectType"`
	SubjectID   string `gorm:"size:32;index" json:"subjectId"`
	TargetType  string `gorm:"size:16" json:"targetType"`
	TargetID    string `gorm:"size:32;index" json:"targetId"`
	Permission  string `json:"permission"`
	CreatedBy   string `json:"createdBy"`
}
type AdminAuditLog struct {
	ID      string `gorm:"size:32;primaryKey" json:"id"`
	ActorID string `gorm:"size:32;index" json:"actorId"`
	IP      string `json:"ip"`
	Action  string `gorm:"size:80;index" json:"action"`
	Object  string `json:"object"`
	Before  string `gorm:"type:text" json:"before"`
	After   string `gorm:"type:text" json:"after"`
	AtMS    int64  `gorm:"column:at_ms;index" json:"atMs"`
}

// SessionFact 是被控端在远控期间报告的事实：进入或离开安全桌面、控制台上的新登录。
// 每个会话内一个序号只入库一次，补报和重放不重复。detail 是桌面名或 WTS 用户名，不含凭据。
type SessionFact struct {
	SessionID string `gorm:"size:32;primaryKey" json:"-"`
	Seq       uint32 `gorm:"primaryKey" json:"seq"`
	Type      string `gorm:"size:32" json:"type"`
	AtMS      int64  `gorm:"column:at_ms" json:"atMs"`
	Detail    string `gorm:"size:256" json:"detail"`
}
