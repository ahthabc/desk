package control

import (
	"errors"
	"strings"
	"testing"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
	"gorm.io/gorm"
)

const (
	eventReserved    = deskv1.SessionEventType_SESSION_EVENT_TYPE_RESERVED
	eventEstablished = deskv1.SessionEventType_SESSION_EVENT_TYPE_ESTABLISHED
	eventEnded       = deskv1.SessionEventType_SESSION_EVENT_TYPE_ENDED
	eventFailed      = deskv1.SessionEventType_SESSION_EVENT_TYPE_FAILED
	eventEntered     = deskv1.SessionEventType_SESSION_EVENT_TYPE_SECURE_DESKTOP_ENTERED
	eventLeft        = deskv1.SessionEventType_SESSION_EVENT_TYPE_SECURE_DESKTOP_LEFT
	eventLogon       = deskv1.SessionEventType_SESSION_EVENT_TYPE_LOGON
)

func stateFixture(t *testing.T) (*Server, Session) {
	t.Helper()
	s := testServer(t)
	s.startedMS = s.Now().UnixMilli()
	u := User{ID: randomID(), Username: "operator", Role: "user"}
	d := Device{ID: "a" + randomID()[1:], State: "active", PublicKey: randomID() + randomID()}
	p := Policy{ID: randomID(), SubjectType: "user", SubjectID: u.ID, TargetType: "device", TargetID: d.ID, Permission: "view"}
	row := Session{ID: randomID(), DeviceID: d.ID, UserID: u.ID, Permission: "view", State: "issued", IssuedAtMS: s.startedMS}
	for _, item := range []any{&u, &d, &p, &row} {
		if err := s.DB.Create(item).Error; err != nil {
			t.Fatal(err)
		}
	}
	return s, row
}

func eventRow(t *testing.T, s *Server, id string) Session {
	t.Helper()
	var row Session
	if err := s.DB.Take(&row, "id = ?", id).Error; err != nil {
		t.Fatal(err)
	}
	return row
}

func TestSessionEventReplayAndLostContact(t *testing.T) {
	s, row := stateFixture(t)
	start := row.IssuedAtMS
	now := start
	s.Now = func() time.Time { return time.UnixMilli(now) }
	reserve := &deskv1.SessionEvent{SessionId: row.ID, Type: eventReserved, AtMs: start}
	if err := s.recordEvent(row.DeviceID, reserve); err != nil {
		t.Fatal(err)
	}

	// 断线期间已经建立。重连后先报告，随后补报原事件。
	now += 100_000
	if err := s.sweepSessions(); err != nil {
		t.Fatal(err)
	}
	report := &deskv1.SessionReport{Sessions: []*deskv1.ReportedSession{{SessionId: row.ID, State: deskv1.ReportedState_REPORTED_STATE_ESTABLISHED}}}
	v, err := s.sessionReport(row.DeviceID, report)
	if err != nil || len(v.Verdicts) != 1 || !v.Verdicts[0].Proceed || eventRow(t, s, row.ID).State != "reserved" {
		t.Fatalf("verdict=%v err=%v", v, err)
	}
	establish := &deskv1.SessionEvent{SessionId: row.ID, Type: eventEstablished, AtMs: start + 3_000, Path: deskv1.ConnectionPath_CONNECTION_PATH_DIRECT}
	if err := s.recordEvent(row.DeviceID, establish); err != nil {
		t.Fatal(err)
	}
	reserve.AtMs, establish.AtMs, establish.Path = now, now, deskv1.ConnectionPath_CONNECTION_PATH_RELAY
	for _, e := range []*deskv1.SessionEvent{reserve, establish} {
		if err := s.recordEvent(row.DeviceID, e); err != nil {
			t.Fatal(err)
		}
	}
	now += 150_000
	if err := s.sweepSessions(); err != nil {
		t.Fatal(err)
	}
	got := eventRow(t, s, row.ID)
	if got.State != "established" || got.ReservedAtMS != start || got.StartedAtMS != start+3_000 || got.Path != "direct" {
		t.Fatalf("replay changed audit data: %+v", got)
	}
	now++
	if err := s.sweepSessions(); err != nil {
		t.Fatal(err)
	}
	got = eventRow(t, s, row.ID)
	if got.State != "ended" || got.Reason != "LOST_CONTACT" || got.EndedAtMS != start+100_000 || !got.EndEstimated || len(s.lastReports) != 0 {
		t.Fatalf("lost contact: %+v", got)
	}
	end := &deskv1.SessionEvent{SessionId: row.ID, Type: eventEnded, AtMs: start + 220_000, Reason: deskv1.Reason_REASON_AUTH_CONFIRM_TIMEOUT}
	if err := s.recordEvent(row.DeviceID, end); err != nil {
		t.Fatal(err)
	}
	end.AtMs, end.Reason = now, deskv1.Reason_REASON_BYE
	if err := s.recordEvent(row.DeviceID, end); err != nil {
		t.Fatal(err)
	}
	got = eventRow(t, s, row.ID)
	if got.State != "ended" || got.Reason != "AUTH_CONFIRM_TIMEOUT" || got.EndedAtMS != start+220_000 || got.EndEstimated {
		t.Fatalf("end replay: %+v", got)
	}
}

func TestSessionTimeoutBoundariesAndRestart(t *testing.T) {
	s, issued := stateFixture(t)
	start := issued.IssuedAtMS
	reserved, active := issued, issued
	reserved.ID, reserved.State, reserved.ReservedAtMS = randomID(), "reserved", start
	active.ID, active.State, active.StartedAtMS = randomID(), "established", start-1_000_000
	if err := s.DB.Create([]Session{reserved, active}).Error; err != nil {
		t.Fatal(err)
	}
	// 重启只重置已建立会话的收尾计时。
	s = NewServer(s.DB, s.Signer, s.Master, s.JWT, s.Origin)
	s.startedMS = start + 90_000
	check := func(elapsed int64, id, state, reason string) Session {
		t.Helper()
		s.Now = func() time.Time { return time.UnixMilli(start + elapsed) }
		if err := s.sweepSessions(); err != nil {
			t.Fatal(err)
		}
		got := eventRow(t, s, id)
		if got.State != state || got.Reason != reason {
			t.Fatalf("after %dms: %+v", elapsed, got)
		}
		return got
	}
	check(120_000, issued.ID, "issued", "")
	check(120_001, issued.ID, "failed", "NOT_CONNECTED")
	check(180_000, reserved.ID, "reserved", "")
	check(180_001, reserved.ID, "failed", "ESTABLISH_TIMEOUT")
	check(240_000, active.ID, "established", "")
	if got := check(240_001, active.ID, "ended", "LOST_CONTACT"); !got.EndEstimated || got.EndedAtMS != s.startedMS {
		t.Fatalf("restart estimate: %+v", got)
	}
	for _, e := range []*deskv1.SessionEvent{
		{SessionId: issued.ID, Type: eventFailed, AtMs: start + 1000, Reason: deskv1.Reason_REASON_DEVICE_BUSY},
		{SessionId: reserved.ID, Type: eventEstablished, AtMs: start + 2000, Path: deskv1.ConnectionPath_CONNECTION_PATH_RELAY},
		{SessionId: reserved.ID, Type: eventEnded, AtMs: start + 3000, Reason: deskv1.Reason_REASON_CHANNEL_LOST},
	} {
		if err := s.recordEvent(issued.DeviceID, e); err != nil {
			t.Fatal(err)
		}
		if got := eventRow(t, s, e.SessionId); !got.terminal() {
			t.Fatalf("late event reactivated session: %v", e)
		}
	}
	check(240_002, issued.ID, "failed", "DEVICE_BUSY")
	got := check(240_002, reserved.ID, "ended", "CHANNEL_LOST")
	if got.StartedAtMS != start+2000 || got.EndedAtMS != start+3000 || got.EndEstimated || got.Path != "relay" {
		t.Fatalf("incorrect audit correction: %+v", got)
	}
}

func TestSessionReportOwnershipAndRevocation(t *testing.T) {
	s, row := stateFixture(t)
	lost := row
	lost.ID, lost.Permission, lost.State, lost.ReservedAtMS = randomID(), "control", "reserved", row.IssuedAtMS
	if err := s.DB.Create(&lost).Error; err != nil {
		t.Fatal(err)
	}
	reserved := deskv1.ReportedState_REPORTED_STATE_RESERVED
	report := &deskv1.SessionReport{Sessions: []*deskv1.ReportedSession{
		{SessionId: row.ID, State: reserved}, {SessionId: lost.ID, State: reserved}, {SessionId: randomID(), State: reserved},
	}}
	for _, device := range []string{randomID(), strings.ToUpper(row.DeviceID)} {
		v, err := s.sessionReport(device, report)
		if err != nil || len(v.Verdicts) != 3 || len(s.lastReports) != 0 {
			t.Fatalf("other device: %v %v", v, err)
		}
		for _, verdict := range v.Verdicts {
			if verdict.Proceed || verdict.Reason == 0 {
				t.Fatalf("other device: %v", verdict)
			}
		}
		if err := s.recordEvent(device, &deskv1.SessionEvent{SessionId: row.ID, Type: eventReserved, AtMs: row.IssuedAtMS}); err == nil {
			t.Fatal("acknowledged another device's event")
		}
	}
	now := row.IssuedAtMS + 5_000
	s.Now = func() time.Time { return time.UnixMilli(now) }
	v, err := s.sessionReport(row.DeviceID, report)
	if err != nil || len(v.Verdicts) != 3 || !v.Verdicts[0].Proceed || v.Verdicts[1].Proceed ||
		v.Verdicts[1].Reason != deskv1.Reason_REASON_REVOKED || v.Verdicts[2].Proceed || v.Verdicts[2].Reason == 0 {
		t.Fatalf("mixed report: %v %v", v, err)
	}
	if len(s.lastReports) != 1 || s.lastReports[row.ID] != now || eventRow(t, s, row.ID).State != "issued" {
		t.Fatalf("invalid receipt times: %v", s.lastReports)
	}
	got := eventRow(t, s, lost.ID)
	if got.RevokedAtMS != now || got.State != "failed" || got.Reason != "REVOKED" || got.EndedAtMS != 0 {
		t.Fatalf("missing revocation: %+v", got)
	}
	now += 10_000
	for _, e := range []*deskv1.SessionEvent{
		{SessionId: lost.ID, Type: eventEstablished, AtMs: now - 12_000, Path: deskv1.ConnectionPath_CONNECTION_PATH_DIRECT},
		{SessionId: lost.ID, Type: eventEnded, AtMs: now - 500, Reason: deskv1.Reason_REASON_BYE},
	} {
		if err := s.recordEvent(row.DeviceID, e); err != nil {
			t.Fatal(err)
		}
		got = eventRow(t, s, lost.ID)
		if got.State != "ended" || got.RevokedAtMS != now-10_000 || got.Reason != "REVOKED" {
			t.Fatalf("revocation overwritten: %+v", got)
		}
	}
	if got.EndedAtMS != now-500 || got.StartedAtMS != now-12_000 || got.EndEstimated {
		t.Fatalf("incorrect actual times: %+v", got)
	}
	v, err = s.sessionReport(row.DeviceID, report)
	if err != nil || v.Verdicts[1].Proceed || v.Verdicts[1].Reason != deskv1.Reason_REASON_REVOKED || len(s.lastReports) != 1 {
		t.Fatalf("revived terminated session: %v %v", v, err)
	}
}

func TestSessionStateRollback(t *testing.T) {
	s, row := stateFixture(t)
	lost := row
	lost.ID, lost.Permission = randomID(), "control"
	if err := s.DB.Create(&lost).Error; err != nil {
		t.Fatal(err)
	}
	reject := errors.New("session update rejected")
	if err := s.DB.Callback().Update().After("gorm:update").Register("test:reject_session", func(tx *gorm.DB) {
		tx.AddError(reject)
	}); err != nil {
		t.Fatal(err)
	}
	e := &deskv1.SessionEvent{SessionId: row.ID, Type: eventReserved, AtMs: row.IssuedAtMS}
	if err := s.recordEvent(row.DeviceID, e); !errors.Is(err, reject) {
		t.Fatalf("event error: %v", err)
	}
	report := &deskv1.SessionReport{Sessions: []*deskv1.ReportedSession{
		{SessionId: row.ID, State: deskv1.ReportedState_REPORTED_STATE_RESERVED},
		{SessionId: lost.ID, State: deskv1.ReportedState_REPORTED_STATE_RESERVED},
	}}
	if v, err := s.sessionReport(row.DeviceID, report); !errors.Is(err, reject) || v != nil || len(s.lastReports) != 0 {
		t.Fatalf("leaked uncommitted verdict: %v %v %v", v, err, s.lastReports)
	}
	s.Now = func() time.Time { return time.UnixMilli(row.IssuedAtMS + 120_001) }
	s.lastReports[row.ID] = row.IssuedAtMS
	if err := s.sweepSessions(); !errors.Is(err, reject) || s.lastReports[row.ID] != row.IssuedAtMS {
		t.Fatalf("sweep error: %v %v", err, s.lastReports)
	}
	for _, id := range []string{row.ID, lost.ID} {
		if got := eventRow(t, s, id); got.State != "issued" || got.SeenEvents != 0 || got.Reason != "" {
			t.Fatalf("uncommitted changes: %+v", got)
		}
	}
	if err := s.DB.Callback().Update().Remove("test:reject_session"); err != nil {
		t.Fatal(err)
	}
	if err := s.recordEvent(row.DeviceID, e); err != nil || eventRow(t, s, row.ID).State != "reserved" {
		t.Fatalf("event retry failed: %v", err)
	}
}

func TestSessionInvalidEventAndReport(t *testing.T) {
	s, row := stateFixture(t)
	now := row.IssuedAtMS
	for _, e := range []*deskv1.SessionEvent{
		nil,
		{SessionId: row.ID, AtMs: now},
		{SessionId: row.ID, Type: 999, AtMs: now},
		{SessionId: row.ID, Type: eventReserved, AtMs: -1},
		{SessionId: row.ID, Type: eventReserved, AtMs: now + 90_001},
		{SessionId: randomID(), Type: eventReserved, AtMs: now},
		{SessionId: row.ID, Type: eventFailed, AtMs: now},
		{SessionId: row.ID, Type: eventFailed, AtMs: now, Reason: deskv1.Reason_REASON_CHANNEL_LOST},
		{SessionId: row.ID, Type: eventFailed, AtMs: now, Reason: deskv1.Reason_REASON_LOST_CONTACT},
		{SessionId: row.ID, Type: eventEstablished, AtMs: now, Path: deskv1.ConnectionPath_CONNECTION_PATH_DIRECT},
		{SessionId: row.ID, Type: eventEnded, AtMs: now, Reason: deskv1.Reason_REASON_BYE},
	} {
		if err := s.recordEvent(row.DeviceID, e); err == nil {
			t.Fatalf("invalid event acknowledged: %v", e)
		}
	}
	if got := eventRow(t, s, row.ID); got != row {
		t.Fatalf("invalid event altered session: %+v", got)
	}
	r := &deskv1.SessionReport{Sessions: []*deskv1.ReportedSession{
		{SessionId: row.ID},
		{SessionId: row.ID, State: deskv1.ReportedState_REPORTED_STATE_RESERVED},
		{SessionId: row.ID, State: deskv1.ReportedState_REPORTED_STATE_RESERVED},
		nil,
	}}
	v, err := s.sessionReport(row.DeviceID, r)
	if err != nil || len(v.Verdicts) != 4 || v.Verdicts[0].Proceed || !v.Verdicts[1].Proceed || !v.Verdicts[2].Proceed || v.Verdicts[3].Proceed {
		t.Fatalf("duplicate or invalid report: %v %v", v, err)
	}
}

func TestSessionFactsStoredOnceAndOnlyForSecureSessions(t *testing.T) {
	s, row := stateFixture(t)
	now := row.IssuedAtMS
	s.Now = func() time.Time { return time.UnixMilli(now) }
	entered := &deskv1.SessionEvent{SessionId: row.ID, Type: eventEntered, AtMs: now + 5_000, Seq: 1, Detail: "Winlogon"}
	// 票据不带安全桌面许可的会话不会进入安全桌面。
	if err := s.recordEvent(row.DeviceID, entered); err != errSessionEvent {
		t.Fatal("a session without the grant filed a fact", err)
	}
	if err := s.DB.Model(&Session{}).Where("id = ?", row.ID).Update("secure_desktop", true).Error; err != nil {
		t.Fatal(err)
	}
	for range 2 { // 断线重连后的重放
		if err := s.recordEvent(row.DeviceID, entered); err != nil {
			t.Fatal(err)
		}
	}
	logon := &deskv1.SessionEvent{SessionId: row.ID, Type: eventLogon, AtMs: now + 8_000, Seq: 2, Detail: "alice"}
	left := &deskv1.SessionEvent{SessionId: row.ID, Type: eventLeft, AtMs: now + 9_000, Seq: 3, Detail: "Winlogon"}
	for _, e := range []*deskv1.SessionEvent{logon, left} {
		if err := s.recordEvent(row.DeviceID, e); err != nil {
			t.Fatal(err)
		}
	}
	var facts []SessionFact
	if err := s.DB.Where("session_id = ?", row.ID).Order("seq").Find(&facts).Error; err != nil || len(facts) != 3 {
		t.Fatal("facts", facts, err)
	}
	if facts[0].Type != "SECURE_DESKTOP_ENTERED" || facts[0].AtMS != now+5_000 || facts[0].Detail != "Winlogon" ||
		facts[1].Type != "LOGON" || facts[1].Detail != "alice" || facts[2].Seq != 3 || facts[2].Type != "SECURE_DESKTOP_LEFT" {
		t.Fatalf("stored facts %+v", facts)
	}
	if got := eventRow(t, s, row.ID); got.State != "issued" || got.SeenEvents != 0 {
		t.Fatalf("a fact changed the session's lifecycle: %+v", got)
	}

	long := strings.Repeat("长", 65)
	invalid := []*deskv1.SessionEvent{
		{SessionId: row.ID, Type: eventEntered, AtMs: now, Detail: "Winlogon"},                                           // no seq
		{SessionId: row.ID, Type: eventEntered, AtMs: now, Seq: maxFactSeq + 1, Detail: "Winlogon"},                      // seq out of range
		{SessionId: row.ID, Type: deskv1.SessionEventType(99), AtMs: now, Seq: 4, Detail: "Winlogon"},                    // unknown type
		{SessionId: row.ID, Type: eventEntered, AtMs: now, Seq: 4, Path: deskv1.ConnectionPath_CONNECTION_PATH_DIRECT},   // a path
		{SessionId: row.ID, Type: eventEntered, AtMs: now, Seq: 4, Reason: deskv1.Reason_REASON_BYE, Detail: "Winlogon"}, // a reason
		{SessionId: row.ID, Type: eventLogon, AtMs: now, Seq: 4, Detail: "alice\x00"},                                    // control character
		{SessionId: row.ID, Type: eventLogon, AtMs: now, Seq: 4, Detail: long},                                           // too long
		{SessionId: row.ID, Type: eventEntered, AtMs: row.IssuedAtMS - 30_001, Seq: 4, Detail: "Winlogon"},               // before the ticket window
		{SessionId: row.ID, Type: eventEntered, AtMs: now + 60_001, Seq: 4, Detail: "Winlogon"},                          // from the future
	}
	for i, e := range invalid {
		if err := s.recordEvent(row.DeviceID, e); err != errSessionEvent {
			t.Fatalf("case %d acknowledged: %v", i, err)
		}
	}
	unknown := &deskv1.SessionEvent{SessionId: row.ID, Type: eventEntered, AtMs: now, Seq: 4, Detail: "Winlogon"}
	if err := s.recordEvent(randomID(), unknown); err != errUnknownSession {
		t.Fatal("another device filed a fact", err)
	}
	// 时钟的上界和票据窗口的下界本身都接受。
	for _, e := range []*deskv1.SessionEvent{
		{SessionId: row.ID, Type: eventEntered, AtMs: now + 60_000, Seq: 4, Detail: "Screen-saver"},
		{SessionId: row.ID, Type: eventLeft, AtMs: row.IssuedAtMS - 30_000, Seq: 5, Detail: ""},
	} {
		if err := s.recordEvent(row.DeviceID, e); err != nil {
			t.Fatal("valid fact rejected", err)
		}
	}
	var count int64
	if err := s.DB.Model(&SessionFact{}).Where("session_id = ?", row.ID).Count(&count).Error; err != nil || count != 5 {
		t.Fatal("invalid facts were stored", count, err)
	}
}

func TestSessionEventTimeOrder(t *testing.T) {
	s, row := stateFixture(t)
	now := row.IssuedAtMS + 100_000
	s.Now = func() time.Time { return time.UnixMilli(now) }
	check := func(e *deskv1.SessionEvent, valid bool) {
		t.Helper()
		before := eventRow(t, s, row.ID)
		e.SessionId = row.ID
		e.AtMs += row.IssuedAtMS
		err := s.recordEvent(row.DeviceID, e)
		if (err == nil) != valid {
			t.Fatalf("event %v valid=%t err=%v", e, valid, err)
		}
		if !valid && eventRow(t, s, row.ID) != before {
			t.Fatalf("invalid event changed session: %v", e)
		}
	}
	const direct = deskv1.ConnectionPath_CONNECTION_PATH_DIRECT
	const bye = deskv1.Reason_REASON_BYE
	check(&deskv1.SessionEvent{Type: eventReserved, AtMs: 5_000}, true)
	for _, ms := range []int64{65_000, 35_001, 4_999} {
		check(&deskv1.SessionEvent{Type: eventEstablished, AtMs: ms, Path: direct}, false)
	}
	check(&deskv1.SessionEvent{Type: eventFailed, AtMs: 4_999, Reason: deskv1.Reason_REASON_CONNECT_FAILED}, false)
	check(&deskv1.SessionEvent{Type: eventEstablished, AtMs: 35_000, Path: direct}, true)
	check(&deskv1.SessionEvent{Type: eventEnded, AtMs: 34_999, Reason: bye}, false)
	check(&deskv1.SessionEvent{Type: eventEnded, AtMs: 35_000, Reason: bye}, true)

	// 超时后逆序补报。只用设备报告的实际时间校验，不能把收尾时刻当作结束时间。
	row.ID = randomID()
	if err := s.DB.Create(&row).Error; err != nil {
		t.Fatal(err)
	}
	now += 200_000
	if err := s.sweepSessions(); err != nil {
		t.Fatal(err)
	}
	check(&deskv1.SessionEvent{Type: eventEnded, AtMs: 65_000, Reason: bye}, true)
	check(&deskv1.SessionEvent{Type: eventEstablished, AtMs: 65_001, Path: direct}, false)
	check(&deskv1.SessionEvent{Type: eventEstablished, AtMs: 65_000, Path: direct}, true)
	for _, ms := range []int64{65_001, 34_999} {
		check(&deskv1.SessionEvent{Type: eventReserved, AtMs: ms}, false)
	}
	check(&deskv1.SessionEvent{Type: eventReserved, AtMs: 35_000}, true)
	got := eventRow(t, s, row.ID)
	if got.State != "ended" || got.Reason != "BYE" || got.ReservedAtMS != row.IssuedAtMS+35_000 ||
		got.StartedAtMS != row.IssuedAtMS+65_000 || got.EndedAtMS != got.StartedAtMS {
		t.Fatalf("reverse replay: %+v", got)
	}
}

func TestSessionConcurrentReplayAndNormalEnd(t *testing.T) {
	s, row := stateFixture(t)
	now := row.IssuedAtMS + 30_000
	s.Now = func() time.Time { return time.UnixMilli(now) }
	if err := s.recordEvent(row.DeviceID, &deskv1.SessionEvent{SessionId: row.ID, Type: eventReserved, AtMs: row.IssuedAtMS}); err != nil {
		t.Fatal(err)
	}

	// 两次不同的建立上报并发到达，最终只能保留其中一次的完整审计事实。
	first := &deskv1.SessionEvent{SessionId: row.ID, Type: eventEstablished, AtMs: now - 2000, Path: deskv1.ConnectionPath_CONNECTION_PATH_DIRECT}
	second := &deskv1.SessionEvent{SessionId: row.ID, Type: eventEstablished, AtMs: now - 1000, Path: deskv1.ConnectionPath_CONNECTION_PATH_RELAY}
	results := make(chan error, 2)
	for _, e := range []*deskv1.SessionEvent{first, second} {
		go func() { results <- s.recordEvent(row.DeviceID, e) }()
	}
	for range 2 {
		if err := <-results; err != nil {
			t.Fatal(err)
		}
	}
	got := eventRow(t, s, row.ID)
	if got.State != "established" || !(got.Path == "direct" && got.StartedAtMS == first.AtMs || got.Path == "relay" && got.StartedAtMS == second.AtMs) {
		t.Fatalf("inconsistent establishment: %+v", got)
	}
	if err := s.recordEvent(row.DeviceID, &deskv1.SessionEvent{SessionId: row.ID, Type: eventFailed, AtMs: now, Reason: deskv1.Reason_REASON_CONNECT_FAILED}); err == nil {
		t.Fatal("established session changed to failed")
	}
	if err := s.recordEvent(row.DeviceID, &deskv1.SessionEvent{SessionId: row.ID, Type: eventEnded, AtMs: now, Reason: deskv1.Reason_REASON_BYE}); err != nil {
		t.Fatal(err)
	}
	// 重启后重发先前已确认的事件也不能修改终态。
	s = NewServer(s.DB, s.Signer, s.Master, s.JWT, s.Origin)
	if err := s.recordEvent(row.DeviceID, second); err != nil {
		t.Fatal(err)
	}
	final := eventRow(t, s, row.ID)
	if final.State != "ended" || final.Reason != "BYE" || final.EndedAtMS != now || final.Path != got.Path || final.StartedAtMS != got.StartedAtMS {
		t.Fatalf("changed after restart: %+v", final)
	}
}
