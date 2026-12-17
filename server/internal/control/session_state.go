package control

import (
	"errors"
	"strings"
	"unicode"
	"unicode/utf8"

	deskv1 "desk/server/internal/pb/desk/v1"
	"gorm.io/gorm"
	"gorm.io/gorm/clause"
)

var (
	errSessionEvent   = errors.New("invalid session event")
	errUnknownSession = errors.New("unknown session for device")
)

// 一个会话里桌面的迁移次数远达不到这个序号。
const maxFactSeq = 100_000

func validSessionID(id string) bool {
	return id != "" && len(id) <= 32 && !strings.ContainsRune(id, '\x00')
}

// detail 是安全桌面的名称或登录用户的用户名：至多 64 个字符，不含控制字符。
func validFactDetail(detail string) bool {
	return utf8.ValidString(detail) && utf8.RuneCountInString(detail) <= 64 &&
		!strings.ContainsFunc(detail, unicode.IsControl)
}

// 只在事务提交或确认同类事件已经入库后返回成功，供信令层发送 Ack。
func (s *Server) recordEvent(deviceID string, e *deskv1.SessionEvent) error {
	if deviceID == "" || !validSessionID(e.GetSessionId()) {
		return errSessionEvent
	}
	if e.Type > deskv1.SessionEventType_SESSION_EVENT_TYPE_FAILED {
		// 生命周期之外的事件可重复，按会话内的序号去重。
		return s.recordFact(deviceID, e)
	}
	if e.Type < deskv1.SessionEventType_SESSION_EVENT_TYPE_RESERVED {
		return errSessionEvent
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	var row Session
	err := s.DB.Transaction(func(tx *gorm.DB) error {
		if err := tx.Take(&row, "id = ? AND device_id = ?", e.SessionId, deviceID).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return errUnknownSession
			}
			return err
		}
		// 某些数据库的默认排序规则不区分大小写。
		if row.DeviceID != deviceID || row.ID != e.SessionId {
			return errUnknownSession
		}
		if row.seenEvent(e.Type) {
			return nil
		}
		if err := row.applyEvent(e); err != nil {
			return err
		}
		row.SeenEvents |= 1 << e.Type
		if !row.validEventTimes() {
			return errSessionEvent
		}
		return tx.Save(&row).Error
	})
	if err == nil && row.terminal() {
		delete(s.lastReports, row.ID)
	}
	return err
}

// 远控期间进入或离开安全桌面、控制台上的新登录（安全桌面设计第 7 节）。同一序号
// 只入库一次，重放再次确认。只有票据带安全桌面许可的会话会进入安全桌面，其余会话
// 的这类事件无效。
func (s *Server) recordFact(deviceID string, e *deskv1.SessionEvent) error {
	if e.Seq == 0 || e.Seq > maxFactSeq || e.Type > deskv1.SessionEventType_SESSION_EVENT_TYPE_LOGON ||
		e.Path != deskv1.ConnectionPath_CONNECTION_PATH_UNSPECIFIED ||
		e.Reason != deskv1.Reason_REASON_UNSPECIFIED || !validFactDetail(e.Detail) {
		return errSessionEvent
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	now := s.Now().UnixMilli()
	return s.DB.Transaction(func(tx *gorm.DB) error {
		var row Session
		if err := tx.Take(&row, "id = ? AND device_id = ?", e.SessionId, deviceID).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return errUnknownSession
			}
			return err
		}
		if row.DeviceID != deviceID || row.ID != e.SessionId {
			return errUnknownSession
		}
		// 与生命周期事件相同的票据窗口，外加设备时钟可能偏多远的上界。
		if !row.SecureDesktop || e.AtMs < row.IssuedAtMS-30_000 || e.AtMs > now+60_000 {
			return errSessionEvent
		}
		fact := SessionFact{
			SessionID: row.ID,
			Seq:       e.Seq,
			Type:      strings.TrimPrefix(e.Type.String(), "SESSION_EVENT_TYPE_"),
			AtMS:      e.AtMs,
			Detail:    e.Detail,
		}
		return tx.Clauses(clause.OnConflict{DoNothing: true}).Create(&fact).Error
	})
}

func (row *Session) seenEvent(kind deskv1.SessionEventType) bool {
	return row.SeenEvents&(1<<kind) != 0
}

// 合并后统一校验，逆序补报也要满足同一组约束。估计的结束时间和撤销时间
// 都不是设备上报的实际结束时间。零毫秒是有效时间，由事件掩码区分缺失值。
func (row *Session) validEventTimes() bool {
	reserved := row.ReservedAtMS != 0 || row.seenEvent(deskv1.SessionEventType_SESSION_EVENT_TYPE_RESERVED)
	started := row.StartedAtMS != 0 || row.seenEvent(deskv1.SessionEventType_SESSION_EVENT_TYPE_ESTABLISHED)
	if reserved && started {
		elapsed := row.StartedAtMS - row.ReservedAtMS
		if elapsed < 0 || elapsed > 30_000 {
			return false
		}
	}
	ended := (!row.EndEstimated && row.EndedAtMS != 0) ||
		row.seenEvent(deskv1.SessionEventType_SESSION_EVENT_TYPE_ENDED) ||
		row.seenEvent(deskv1.SessionEventType_SESSION_EVENT_TYPE_FAILED)
	return !ended || row.EndedAtMS >= max(row.ReservedAtMS, row.StartedAtMS)
}

func (row *Session) applyEvent(e *deskv1.SessionEvent) error {
	if e.AtMs < 0 || e.Path < 0 || e.Path > deskv1.ConnectionPath_CONNECTION_PATH_RELAY ||
		e.Reason < 0 || e.Reason > deskv1.Reason_REASON_BYE {
		return errSessionEvent
	}
	// 按发生时间校验票据窗口，补报可能来得很晚。最晚接受票据后还有 30 秒握手时间。
	age := e.AtMs - row.IssuedAtMS
	if age < -30_000 {
		return errSessionEvent
	}
	late := row.terminal()
	agentFailed := row.seenEvent(deskv1.SessionEventType_SESSION_EVENT_TYPE_FAILED)
	switch e.Type {
	case deskv1.SessionEventType_SESSION_EVENT_TYPE_RESERVED:
		if age > 90_000 || (!late && row.State != "issued") {
			return errSessionEvent
		}
		if !late {
			row.State = "reserved"
		}
		row.ReservedAtMS = e.AtMs
		return nil
	case deskv1.SessionEventType_SESSION_EVENT_TYPE_ESTABLISHED:
		if age > 120_000 || agentFailed || (!late && row.State != "reserved") {
			return errSessionEvent
		}
		switch e.Path {
		case deskv1.ConnectionPath_CONNECTION_PATH_DIRECT:
			row.Path = "direct"
		case deskv1.ConnectionPath_CONNECTION_PATH_RELAY:
			row.Path = "relay"
		default:
			return errSessionEvent
		}
		row.StartedAtMS = e.AtMs
		row.State = "established"
		if late {
			// 超时或撤销先于建立事件到达，只能更正为另一种终态。
			row.State = "ended"
		}
		return nil
	case deskv1.SessionEventType_SESSION_EVENT_TYPE_ENDED:
		if agentFailed || (!late && row.State != "established") {
			return errSessionEvent
		}
		row.State = "ended"
	case deskv1.SessionEventType_SESSION_EVENT_TYPE_FAILED:
		if e.Reason == deskv1.Reason_REASON_CHANNEL_LOST || (row.State != "issued" && row.State != "reserved" && row.State != "failed") {
			return errSessionEvent
		}
		row.State = "failed"
	default:
		return errSessionEvent
	}
	if e.Reason == deskv1.Reason_REASON_UNSPECIFIED {
		return errSessionEvent
	}
	row.EndedAtMS, row.EndEstimated = e.AtMs, false
	if row.Reason != "REVOKED" {
		row.Reason = strings.TrimPrefix(e.Reason.String(), "REASON_")
	}
	return nil
}

func (s *Server) sessionReport(deviceID string, r *deskv1.SessionReport) (*deskv1.SessionVerdict, error) {
	// 保持报告顺序，每个有效编号只查一次。无效、未知和其他设备的会话均默认拒绝。
	out := &deskv1.SessionVerdict{}
	var ids []string
	pending := make(map[string]*deskv1.Verdict)
	for _, item := range r.GetSessions() {
		id := item.GetSessionId()
		v := &deskv1.Verdict{SessionId: id, Reason: deskv1.Reason_REASON_NOT_AUTHORIZED}
		state := item.GetState()
		if (state == deskv1.ReportedState_REPORTED_STATE_RESERVED || state == deskv1.ReportedState_REPORTED_STATE_ESTABLISHED) &&
			validSessionID(id) {
			if pending[id] == nil {
				ids = append(ids, id)
				pending[id] = v
			}
			v = pending[id]
		}
		out.Verdicts = append(out.Verdicts, v)
	}
	if len(ids) == 0 || deviceID == "" {
		return out, nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	now := s.Now().UnixMilli()
	// 重连后的报告可先于补报事件到达。报告仅用于确认授权，不推断审计状态。
	checked := make([]*deskv1.Verdict, 0, len(ids))
	err := s.DB.Transaction(func(tx *gorm.DB) error {
		var rows []Session
		if err := tx.Where("device_id = ? AND id IN ?", deviceID, ids).Find(&rows).Error; err != nil {
			return err
		}
		for i := range rows {
			row := &rows[i]
			v := pending[row.ID]
			if row.DeviceID != deviceID || v == nil {
				continue
			}
			if !row.terminal() {
				ok, err := sessionAllowed(tx, row)
				if err != nil {
					return err
				}
				if !ok {
					row.revoke(now)
					if err := tx.Save(row).Error; err != nil {
						return err
					}
				}
			}
			if !row.terminal() {
				v.Proceed, v.Reason = true, deskv1.Reason_REASON_UNSPECIFIED
			} else if why := reasonCode(row.Reason); why != deskv1.Reason_REASON_UNSPECIFIED {
				v.Reason = why
			}
			checked = append(checked, v)
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	for _, v := range checked {
		if v.Proceed {
			s.lastReports[v.SessionId] = now
		} else {
			delete(s.lastReports, v.SessionId)
		}
	}
	return out, nil
}

func (s *Server) sweepSessions() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	now := s.Now().UnixMilli()
	var expired []string
	err := s.DB.Transaction(func(tx *gorm.DB) error {
		var rows []Session
		if err := tx.Where("state IN ?", []string{"issued", "reserved", "established"}).Find(&rows).Error; err != nil {
			return err
		}
		for i := range rows {
			row := &rows[i]
			switch row.State {
			case "issued":
				if now-row.IssuedAtMS <= 120_000 {
					continue
				}
				row.State, row.Reason = "failed", "NOT_CONNECTED"
			case "reserved":
				if now-row.ReservedAtMS <= 180_000 {
					continue
				}
				row.State, row.Reason = "failed", "ESTABLISH_TIMEOUT"
			case "established":
				// 第一次报告前从建立时计时，重启时只给已建立会话新的上报窗口。
				last := max(s.startedMS, row.StartedAtMS, s.lastReports[row.ID])
				if now-last <= 150_000 {
					continue
				}
				row.State, row.Reason = "ended", "LOST_CONTACT"
				row.EndedAtMS, row.EndEstimated = last, true
			}
			if err := tx.Save(row).Error; err != nil {
				return err
			}
			expired = append(expired, row.ID)
		}
		return nil
	})
	if err == nil {
		for _, id := range expired {
			delete(s.lastReports, id)
		}
	}
	return err
}
