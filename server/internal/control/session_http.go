package control

import (
	"crypto/ed25519"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"net/http"
	"strconv"
	"strings"

	deskv1 "desk/server/internal/pb/desk/v1"
	"gorm.io/gorm"
)

func (s *Server) sessionRoutes(r *http.ServeMux) {
	s.route(r, "POST /api/client/sessions", "login", issueSession)
	s.route(r, "GET /api/admin/sessions", "staff", listSessions)
	s.route(r, "GET /api/admin/sessions/{id}/events", "staff", listSessionEvents)
	s.route(r, "POST /api/admin/sessions/{id}/terminate", "manage", terminateSession)
}

func lowerHex(value string, n int) bool {
	if len(value) != 2*n || value != strings.ToLower(value) {
		return false
	}
	_, err := hex.DecodeString(value)
	return err == nil
}

func issueSession(c *Call) (any, error) {
	if c.Client != "desktop" {
		return nil, fail(403, "NOT_AUTHORIZED")
	}
	var in struct {
		DeviceID         string `json:"deviceId"`
		Permission       string `json:"permission"`
		ControllerPubkey string `json:"controllerPubkey"`
		DesktopID        string `json:"desktopId"`
		ReconnectOf      string `json:"reconnectOf"`
	}
	if err := decode(c, &in); err != nil {
		return nil, err
	}
	if !lowerHex(in.DeviceID, 16) || !lowerHex(in.ControllerPubkey, ed25519.PublicKeySize) ||
		permissionCode(in.Permission) == deskv1.Permission_PERMISSION_UNSPECIFIED ||
		(in.DesktopID != "" && !lowerHex(in.DesktopID, 16)) ||
		(in.ReconnectOf != "" && !lowerHex(in.ReconnectOf, 16)) {
		return nil, fail(400, "invalid session request")
	}
	row := Session{ID: randomID(), UserID: c.User.ID, Username: c.User.Username, DeviceID: in.DeviceID, Permission: in.Permission,
		ControllerIP: c.clientIP(), IssuedAtMS: c.Now, State: "issued", DesktopID: in.DesktopID, ReconnectOf: in.ReconnectOf}
	if row.ReconnectOf != "" {
		var prev Session
		err := c.DB.Take(&prev, "id = ? AND user_id = ? AND device_id = ?", row.ReconnectOf, row.UserID, row.DeviceID).Error
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return nil, fail(409, "RECONNECT_REFUSED")
		}
		if err != nil {
			return nil, err
		}
		if row.DesktopID == "" {
			row.DesktopID = prev.DesktopID
		}
		if prev.DesktopID != row.DesktopID {
			return nil, fail(409, "RECONNECT_REFUSED")
		}
		if prev.State == "failed" && prev.Reason == "CHANNEL_LOST" {
			return nil, fail(409, "RECONNECT_REFUSED")
		}
		if prev.terminal() && prev.Reason != "CHANNEL_LOST" {
			if reasonCode(prev.Reason) == deskv1.Reason_REASON_UNSPECIFIED {
				return nil, fail(409, "RECONNECT_REFUSED")
			}
			return nil, fail(409, prev.Reason)
		}
	}
	ok, err := sessionAllowed(c.DB, &row)
	if err != nil {
		return nil, err
	}
	if !ok {
		return nil, fail(403, "NOT_AUTHORIZED")
	}
	if !c.S.Connectable(row.DeviceID) {
		return nil, fail(409, "DEVICE_OFFLINE")
	}
	status := c.S.AgentStatus(row.DeviceID)
	var d Device
	if err := c.DB.Take(&d, "id = ? AND state = ?", row.DeviceID, "active").Error; err != nil {
		return nil, err
	}
	eligible := secureEligible(d, row.Permission, status)
	if row.DesktopID == "" && row.ReconnectOf == "" {
		if choices := grantChoices(desktopChoices(status), eligible); len(choices) == 1 {
			row.DesktopID = choices[0].ID
		}
	}
	if !matchesDesktop(status, row.DesktopID) {
		return nil, fail(409, "LOCAL_SESSION_CHANGED")
	}
	for _, choice := range desktopChoices(status) {
		if choice.ID != row.DesktopID {
			continue
		}
		if choice.LogonScreen && !eligible {
			return nil, fail(403, "NOT_AUTHORIZED")
		}
		row.SecureDesktop = eligible && choice.Transport == "console"
	}
	if !lowerHex(d.PublicKey, ed25519.PublicKeySize) {
		return nil, errors.New("invalid stored device key")
	}
	row.DeviceName = d.Name
	if len(c.S.relayAddrs) > 0 {
		row.RelayAddr = c.S.relayAddrs[c.S.nextRelay]
		c.advanceRelay = true
	}
	key, _ := hex.DecodeString(in.ControllerPubkey)
	id := make([]byte, 16)
	rand.Read(id)
	signed, err := c.S.Signer.Sign(&deskv1.SessionTicket{
		TicketId: id, SessionId: row.ID, UserId: row.UserID, Username: row.Username, DeviceId: row.DeviceID,
		ControllerPubkey: key, Permission: permissionCode(row.Permission), IssuedAtMs: c.Now, ExpiresAtMs: c.Now + 60000, ReconnectOf: row.ReconnectOf, DesktopId: row.DesktopID,
		SecureDesktop: row.SecureDesktop,
	})
	if err != nil {
		return nil, err
	}
	if err := c.DB.Create(&row).Error; err != nil {
		return nil, err
	}
	return map[string]any{"sessionId": row.ID, "devicePublicKey": d.PublicKey, "relayAddr": row.RelayAddr,
		"ticket": map[string]string{"ticket": hex.EncodeToString(signed.Ticket), "signature": hex.EncodeToString(signed.Signature)}}, nil
}

func listSessions(c *Call) (any, error) {
	q := c.DB.Model(&Session{})
	p := c.R.URL.Query()
	for key, column := range map[string]string{"userId": "user_id", "deviceId": "device_id"} {
		if p.Has(key) {
			id := p.Get(key)
			if !lowerHex(id, 16) {
				return nil, fail(400, "invalid session filter")
			}
			q = q.Where(column+" = ?", id)
		}
	}
	var from int64
	for _, key := range []string{"fromMs", "toMs"} {
		if !p.Has(key) {
			continue
		}
		ms, err := strconv.ParseInt(p.Get(key), 10, 64)
		if err != nil || ms < from {
			return nil, fail(400, "invalid time range")
		}
		if key == "fromMs" {
			from = ms
			q = q.Where("issued_at_ms >= ?", ms)
		} else {
			q = q.Where("issued_at_ms <= ?", ms)
		}
	}
	return list[Session](c, q.Order("issued_at_ms DESC"))
}

// 远控期间进入和离开安全桌面、控制台上的新登录，按被控端给出的次序。
func listSessionEvents(c *Call) (any, error) {
	id := c.R.PathValue("id")
	if !lowerHex(id, 16) {
		return nil, fail(400, "invalid session id")
	}
	var rows []SessionFact
	if err := c.DB.Where("session_id = ?", id).Order("seq").Find(&rows).Error; err != nil {
		return nil, err
	}
	return rows, nil
}

func terminateSession(c *Call) (any, error) {
	id := c.R.PathValue("id")
	if !lowerHex(id, 16) {
		return nil, fail(400, "invalid session id")
	}
	var row Session
	if err := c.DB.Take(&row, "id = ?", id).Error; err != nil {
		return nil, found(err)
	}
	if row.terminal() {
		return nil, fail(409, "session already closed")
	}
	before := row.State
	row.revoke(c.Now)
	if err := c.DB.Save(&row).Error; err != nil {
		return nil, err
	}
	c.Audit("session.terminate", row.ID, map[string]string{"state": before}, map[string]any{"state": row.State, "reason": row.Reason, "revokedAtMs": c.Now})
	c.After(func() { c.S.notifyRevoked([]Session{row}, nil) })
	return nil, nil
}

// 与管理写入和审计使用同一事务。回调只在数据库提交后执行。
func (s *Server) recheckSessions(tx *gorm.DB, now int64) (func(), error) {
	var rows []Session
	if err := tx.Where("state IN ?", []string{"issued", "reserved", "established"}).Find(&rows).Error; err != nil {
		return nil, err
	}
	// 在一次授权快照中，同一账号和设备组合只查一次。
	type pair struct{ user, device string }
	grants := make(map[pair]deskv1.Permission)
	// 带安全桌面许可的会话还要求设备策略仍然开启。
	secure := make(map[string]bool)
	revoked := rows[:0]
	retiring := make(map[string]bool)
	for i := range rows {
		row := &rows[i]
		key := pair{row.UserID, row.DeviceID}
		level, known := grants[key]
		if !known {
			var err error
			level, err = Authorize(tx, row.UserID, row.DeviceID)
			if err != nil {
				return nil, err
			}
			grants[key] = level
		}
		if row.SecureDesktop {
			if _, known := secure[row.DeviceID]; !known {
				var count int64
				if err := tx.Model(&Device{}).Where("id = ? AND secure_desktop_access = ?", row.DeviceID, true).Count(&count).Error; err != nil {
					return nil, err
				}
				secure[row.DeviceID] = count > 0
			}
		}
		if covers(level, row.Permission) && (!row.SecureDesktop || secure[row.DeviceID]) {
			continue
		}
		row.revoke(now)
		if err := tx.Save(row).Error; err != nil {
			return nil, err
		}
		revoked = append(revoked, *row)
		if _, checked := retiring[row.DeviceID]; !checked {
			var count int64
			if err := tx.Model(&Device{}).Where("id = ? AND state = ?", row.DeviceID, "active").Count(&count).Error; err != nil {
				return nil, err
			}
			retiring[row.DeviceID] = count == 0
		}
	}
	if len(revoked) == 0 {
		return nil, nil
	}
	return func() { s.notifyRevoked(revoked, retiring) }, nil
}

func (s *Server) notifyRevoked(rows []Session, retiring map[string]bool) {
	// 同一设备的大批未用票据只占一个队列位置。优先通知已建立或已预留的会话。
	byDevice := make(map[string][]string)
	for _, active := range []bool{true, false} {
		for _, row := range rows {
			if (row.State == "ended" || row.ReservedAtMS != 0) == active {
				byDevice[row.DeviceID] = append(byDevice[row.DeviceID], row.ID)
			}
		}
	}
	for id, ids := range byDevice {
		s.hub.revokeBatch(id, ids, retiring[id])
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, row := range rows {
		delete(s.lastReports, row.ID)
	}
}
