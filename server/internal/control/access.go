package control

import (
	"net/http"
	"slices"
	"strings"

	deskv1 "desk/server/internal/pb/desk/v1"
	"gorm.io/gorm"
)

func (s *Server) accessRoutes(r *http.ServeMux) {
	const path = "/api/admin/policies"
	s.route(r, "GET "+path, "staff", func(c *Call) (any, error) {
		return list[Policy](c, c.DB.Model(&Policy{}))
	})
	s.route(r, "GET "+path+"/{id}", "staff", func(c *Call) (any, error) {
		var p Policy
		err := c.DB.Take(&p, "id = ?", c.R.PathValue("id")).Error
		return p, found(err)
	})
	s.route(r, "POST "+path, "manage", writePolicy)
	s.route(r, "PUT "+path+"/{id}", "manage", writePolicy)
	s.route(r, "DELETE "+path+"/{id}", "manage", func(c *Call) (any, error) {
		var p Policy
		if err := c.DB.Take(&p, "id = ?", c.R.PathValue("id")).Error; err != nil {
			return nil, found(err)
		}
		if err := c.DB.Delete(&p).Error; err != nil {
			return nil, err
		}
		c.Audit("policy.delete", p.ID, p, nil)
		c.Changed()
		return nil, nil
	})
	s.route(r, "GET /api/client/devices", "login", func(c *Call) (any, error) {
		rows, err := deviceGrants(c.DB, c.User.ID, "")
		if err != nil {
			return nil, err
		}
		for i := range rows {
			rows[i].Online = s.Connectable(rows[i].ID)
			rows[i].ServiceLog = rows[i].Permission == "control" && s.hub.logReady(rows[i].ID) == nil
			if rows[i].Online && c.Client == "desktop" {
				status := s.AgentStatus(rows[i].ID)
				rows[i].WindowsDesktops = grantChoices(desktopChoices(status), secureEligible(rows[i].device, rows[i].Permission, status))
				if rows[i].OS == "windows" {
					rows[i].WindowsDesktopState = windowsDesktopState(status, rows[i].WindowsDesktops)
					rows[i].WindowsSecureDesktop = secureScope(rows[i].device, rows[i].Permission, status)
					rows[i].WindowsLogonScreen = status.GetWindowsLogonScreen()
					rows[i].DesktopClient = desktopClient(status)
				}
			}
		}
		return paginate(c, rows)
	})
}

func writePolicy(c *Call) (any, error) {
	var in struct {
		Name        string `json:"name"`
		SubjectType string `json:"subjectType"`
		SubjectID   string `json:"subjectId"`
		TargetType  string `json:"targetType"`
		TargetID    string `json:"targetId"`
		Permission  string `json:"permission"`
	}
	if err := decode(c, &in); err != nil {
		return nil, err
	}
	in.Name = strings.TrimSpace(in.Name)
	if in.Name == "" || len(in.Name) > 128 || strings.ContainsRune(in.Name, '\x00') || (in.Permission != "view" && in.Permission != "control") {
		return nil, fail(400, "策略名称或权限无效")
	}
	subject := map[string]any{"user": &User{}, "user_group": &UserGroup{}}[in.SubjectType]
	target := map[string]any{"device": &Device{}, "device_group": &DeviceGroup{}}[in.TargetType]
	if subject == nil || target == nil {
		return nil, fail(400, "主体或目标类型无效")
	}
	for _, ref := range []struct {
		model any
		id    *string
	}{{subject, &in.SubjectID}, {target, &in.TargetID}} {
		var row struct{ ID string }
		if err := c.DB.Model(ref.model).Select("id").Where("id = ?", *ref.id).Take(&row).Error; err != nil {
			return nil, found(err)
		}
		*ref.id = row.ID
	}
	p := Policy{Name: in.Name, SubjectType: in.SubjectType, SubjectID: in.SubjectID, TargetType: in.TargetType, TargetID: in.TargetID, Permission: in.Permission}
	if c.R.Method == "POST" {
		p.ID, p.CreatedBy = randomID(), c.User.ID
		if err := c.DB.Create(&p).Error; err != nil {
			return nil, err
		}
		c.Audit("policy.create", p.ID, nil, p)
	} else {
		var old Policy
		if err := c.DB.Take(&old, "id = ?", c.R.PathValue("id")).Error; err != nil {
			return nil, found(err)
		}
		p.ID, p.CreatedBy = old.ID, old.CreatedBy
		if err := c.DB.Model(&p).Updates(&p).Error; err != nil {
			return nil, err
		}
		c.Audit("policy.update", p.ID, old, p)
	}
	c.Changed()
	return p, nil
}

type desktopChoice struct {
	ID            string `json:"id"`
	SessionNumber uint32 `json:"sessionNumber"`
	Transport     string `json:"transport"`
	Locked        bool   `json:"locked"`
	CanRequestSAS bool   `json:"canRequestSas,omitempty"`
	LogonScreen   bool   `json:"logonScreen,omitempty"`
	// 设备端上报的原始能力，按连接许可在 grantChoices 中决定是否开放。
	sas bool
}

// Desktop names come from a fixed set. Never pass arbitrary account names or
// display strings from a device to other users.
func desktopChoices(status *deskv1.AgentStatus) []desktopChoice {
	desks := status.GetWindowsDesktops()
	if len(desks) > 64 {
		return nil
	}
	var out []desktopChoice
	ids := make(map[string]bool)
	numbers := make(map[uint32]bool)
	for _, d := range desks {
		if d == nil || !lowerHex(d.Id, 16) || ids[d.Id] || d.SessionNumber == 0 || d.SessionNumber == ^uint32(0) || numbers[d.SessionNumber] ||
			(d.Transport != "console" && d.Transport != "rdp" && d.Transport != "ica") || (d.LogonScreen && d.Transport != "console") {
			return nil
		}
		ids[d.Id] = true
		numbers[d.SessionNumber] = true
		out = append(out, desktopChoice{ID: d.Id, SessionNumber: d.SessionNumber, Transport: d.Transport, Locked: d.Locked,
			CanRequestSAS: d.CanRequestSas && !d.Locked && !d.LogonScreen && d.Transport == "console", LogonScreen: d.LogonScreen, sas: d.CanRequestSas})
	}
	return out
}

func matchesDesktop(status *deskv1.AgentStatus, id string) bool {
	if len(status.GetWindowsDesktops()) == 0 {
		return id == ""
	}
	for _, d := range desktopChoices(status) {
		if id == d.ID {
			return true
		}
	}
	return false
}

// A service may have a ready target even when its currently selected worker is locked.
// This hint only informs the picker. Tickets and the agent recheck every selection.
func windowsDesktopState(status *deskv1.AgentStatus, choices []desktopChoice) string {
	if len(choices) != 0 {
		for _, d := range choices {
			if !d.Locked {
				return "selectable"
			}
		}
		return "locked"
	}
	if status.GetDesktopAvailable() {
		return "ready"
	}
	switch status.GetUnavailableReason() {
	case deskv1.Reason_REASON_NO_ACTIVE_SESSION:
		return "inactive"
	case deskv1.Reason_REASON_DESKTOP_UNAVAILABLE:
		if status.GetWindowsSessionLocked() {
			return "locked"
		}
		return "unavailable"
	}
	return ""
}

type deviceGrant struct {
	WindowsDesktopState string          `json:"windowsDesktopState,omitempty"`
	WindowsDesktops     []desktopChoice `json:"windowsDesktops,omitempty"`
	// 安全桌面许可的范围，见 secureScope。仅 Windows 在线设备返回，旧版服务端没有。
	WindowsSecureDesktop string `json:"windowsSecureDesktop,omitempty"`
	// 控制台停在登录界面，没有用户登录。仅用于显示，不授予访问权限。
	WindowsLogonScreen bool `json:"windowsLogonScreen,omitempty"`
	// 在线的是 Desk 客户端的本机设备，不是独立服务：只在有人登录、客户端开着且允许远控时
	// 才有桌面。仅 Windows 在线设备返回，旧版服务端没有。
	DesktopClient bool `json:"desktopClient,omitempty"`
	// 该账号现在可以调阅这台设备的服务日志：完全控制权限，设备在线且版本支持。
	ServiceLog bool   `json:"serviceLog,omitempty"`
	ID         string `json:"id"`
	Name       string `json:"name"`
	OS         string `json:"os"`
	Online     bool   `json:"online"`
	Permission string `json:"permission"`
	device     Device
}

// deviceGrants 供列表和单设备判定共用。一次检查账号，每级权限一次批量查询，
// 按从低到高的次序覆盖。调用方在同一事务内读取账号、组关系和策略。
func deviceGrants(db *gorm.DB, userID, deviceID string) ([]deviceGrant, error) {
	rows := make([]deviceGrant, 0)
	var enabled int64
	if err := db.Model(&User{}).Where("id = ? AND disabled = ?", userID, false).Count(&enabled).Error; err != nil {
		return nil, err
	}
	if enabled == 0 {
		return rows, nil
	}
	userGroups := db.Model(&UserGroupMember{}).Select("group_id").Where("user_id = ?", userID)
	grants := make(map[string]deviceGrant)
	for _, level := range []string{"view", "control"} {
		targets := func(kind string) *gorm.DB {
			return db.Model(&Policy{}).Select("target_id").
				Where("target_type = ? AND permission = ?", kind, level).
				Where("((subject_type = ? AND subject_id = ?) OR (subject_type = ? AND subject_id IN (?)))", "user", userID, "user_group", userGroups)
		}
		groupDevices := db.Model(&DeviceGroupMember{}).Select("device_id").Where("group_id IN (?)", targets("device_group"))
		q := db.Model(&Device{}).Select("id", "name", "os", "method", "secure_desktop_access").Where("state = ?", "active").
			Where("(id IN (?) OR id IN (?))", targets("device"), groupDevices)
		if deviceID != "" {
			q = q.Where("id = ?", deviceID)
		}
		var devices []Device
		if err := q.Find(&devices).Error; err != nil {
			return nil, err
		}
		for _, d := range devices {
			grants[d.ID] = deviceGrant{ID: d.ID, Name: d.Name, OS: d.OS, Permission: level, device: d}
		}
	}
	for _, g := range grants {
		rows = append(rows, g)
	}
	slices.SortFunc(rows, func(a, b deviceGrant) int { return strings.Compare(a.ID, b.ID) })
	return rows, nil
}

// Authorize 返回当前最高权限。未知主体、未知设备及无匹配策略均拒绝。
func Authorize(db *gorm.DB, userID, deviceID string) (deskv1.Permission, error) {
	const deny = deskv1.Permission_PERMISSION_UNSPECIFIED
	if userID == "" || deviceID == "" {
		return deny, nil
	}
	rows, err := deviceGrants(db, userID, deviceID)
	if err != nil || len(rows) != 1 {
		return deny, err
	}
	switch rows[0].Permission {
	case "view":
		return deskv1.Permission_PERMISSION_VIEW, nil
	case "control":
		return deskv1.Permission_PERMISSION_CONTROL, nil
	default:
		return deny, nil
	}
}
