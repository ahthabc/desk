package control

import (
	"context"
	"fmt"
	"strings"
	"testing"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
)

// logFixture 让一台设备以给定状态在线。返回的 peer 即测试里的被控端。
func logFixture(t *testing.T, s *Server, status *deskv1.AgentStatus) (User, Device, string, *devicePeer) {
	t.Helper()
	u, d, _, token := sessionFixture(t, s)
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)
	p := &devicePeer{id: d.ID, ctx: ctx, cancel: cancel, out: make(chan deviceDelivery, 16), active: true, agent: status}
	s.hub.peers[d.ID] = p
	s.Connectable = s.hub.connectable
	return u, d, token, p
}

// answerLog 扮演被控端：收到一次调阅请求，按 reply 应答。
func answerLog(t *testing.T, s *Server, p *devicePeer, reply func(id uint64) *deskv1.LogResponse) chan struct{} {
	t.Helper()
	done := make(chan struct{})
	go func() {
		defer close(done)
		select {
		case item := <-p.out:
			req := item.msg.GetLogRequest()
			if req == nil {
				t.Errorf("device received %v, want a log request", item.msg)
				return
			}
			if answer := reply(req.GetRequestId()); answer != nil {
				s.handleDeviceMessage(p, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_LogResponse{LogResponse: answer}})
			}
		case <-time.After(2 * time.Second):
			t.Error("device received no log request")
		}
	}()
	return done
}

func logAudits(t *testing.T, s *Server) []AdminAuditLog {
	t.Helper()
	var rows []AdminAuditLog
	if err := s.DB.Where("action = ?", "device.log.read").Find(&rows).Error; err != nil {
		t.Fatal(err)
	}
	return rows
}

var logCapable = &deskv1.AgentStatus{SupportsServiceLog: true}

func TestControlUserReadsDeviceLog(t *testing.T) {
	s := testServer(t)
	u, d, token, p := logFixture(t, s, logCapable)
	row := request(t, s, "GET", "/api/client/devices", token, nil, 200)["items"].([]any)[0].(map[string]any)
	if row["serviceLog"] != true {
		t.Fatal("a control user is told the log can be read", row)
	}
	done := answerLog(t, s, p, func(id uint64) *deskv1.LogResponse {
		return &deskv1.LogResponse{RequestId: id, Lines: []string{"2026-12-17 02:14:00.000 UTC first", "second"}}
	})
	out := request(t, s, "POST", "/api/client/devices/"+d.ID+"/log", token, map[string]any{}, 200)
	<-done
	lines := out["lines"].([]any)
	if len(lines) != 2 || lines[0] != "2026-12-17 02:14:00.000 UTC first" || lines[1] != "second" {
		t.Fatal("lines", lines)
	}
	// 操作日志只记谁调阅了哪台设备，不记内容。
	audits := logAudits(t, s)
	if len(audits) != 1 || audits[0].ActorID != u.ID || audits[0].Object != d.ID {
		t.Fatal("audit", audits)
	}
	if strings.Contains(audits[0].Before+audits[0].After, "first") {
		t.Fatal("the audit keeps log content", audits[0])
	}
	// 没有内容也是应答。
	done = answerLog(t, s, p, func(id uint64) *deskv1.LogResponse { return &deskv1.LogResponse{RequestId: id} })
	out = request(t, s, "POST", "/api/client/devices/"+d.ID+"/log", token, map[string]any{}, 200)
	<-done
	if lines, ok := out["lines"].([]any); !ok || len(lines) != 0 {
		t.Fatal("an empty log is an empty list", out)
	}
}

func TestDeviceLogNeedsControlPermission(t *testing.T) {
	s := testServer(t)
	_, d, token, p := logFixture(t, s, logCapable)
	if err := s.DB.Model(&Policy{}).Where("target_id = ?", d.ID).Update("permission", "view").Error; err != nil {
		t.Fatal(err)
	}
	row := request(t, s, "GET", "/api/client/devices", token, nil, 200)["items"].([]any)[0].(map[string]any)
	if row["serviceLog"] != nil {
		t.Fatal("a view user is not offered the log", row)
	}
	request(t, s, "POST", "/api/client/devices/"+d.ID+"/log", token, map[string]any{}, 403)
	stranger := accessFor(t, s, seedUser(t, s, "stranger", "user"))
	request(t, s, "POST", "/api/client/devices/"+d.ID+"/log", stranger, map[string]any{}, 403)
	// 后台账号用桌面客户端登录时没有后台权限，也没有设备授权。
	request(t, s, "POST", "/api/admin/devices/"+d.ID+"/log", token, map[string]any{}, 403)
	request(t, s, "POST", "/api/client/devices/"+d.ID+"/log", "", map[string]any{}, 401)
	if len(p.out) != 0 || len(logAudits(t, s)) != 0 {
		t.Fatal("a refused reader reached the device or the audit")
	}
}

func TestStaffReadDeviceLogInTheConsole(t *testing.T) {
	s := testServer(t)
	_, d, _, p := logFixture(t, s, logCapable)
	for _, role := range []string{"super_admin", "admin", "auditor"} {
		actor := seedUser(t, s, "staff-"+role, role)
		token := accessFor(t, s, actor)
		row := request(t, s, "GET", "/api/admin/devices/"+d.ID, token, nil, 200)
		if row["serviceLog"] != true {
			t.Fatal("the console is told the log can be read", row)
		}
		done := answerLog(t, s, p, func(id uint64) *deskv1.LogResponse {
			return &deskv1.LogResponse{RequestId: id, Lines: []string{role}}
		})
		out := request(t, s, "POST", "/api/admin/devices/"+d.ID+"/log", token, map[string]any{}, 200)
		<-done
		if lines := out["lines"].([]any); len(lines) != 1 || lines[0] != role {
			t.Fatal(role, lines)
		}
		var audit AdminAuditLog
		if err := s.DB.Take(&audit, "action = ? AND actor_id = ?", "device.log.read", actor.ID).Error; err != nil || audit.Object != d.ID {
			t.Fatal(role, audit, err)
		}
	}
	admin := accessFor(t, s, seedUser(t, s, "another-admin", "admin"))
	request(t, s, "POST", "/api/admin/devices/"+randomID()+"/log", admin, map[string]any{}, 404)
}

func TestDeviceLogNeedsACapableOnlineDevice(t *testing.T) {
	s := testServer(t)
	_, d, token, p := logFixture(t, s, &deskv1.AgentStatus{})
	admin := accessFor(t, s, seedUser(t, s, "admin", "admin"))
	paths := map[string]string{"/api/client/devices/" + d.ID + "/log": token, "/api/admin/devices/" + d.ID + "/log": admin}
	refused := func(why string) {
		t.Helper()
		for path, bearer := range paths {
			request(t, s, "POST", path, bearer, map[string]any{}, 409)
		}
		if len(p.out) != 0 || len(logAudits(t, s)) != 0 {
			t.Fatal(why, "reached the device or the audit")
		}
	}
	// 旧版被控端收到不认识的消息会断开信令，绝不向它发送。
	refused("an old agent")
	if row := request(t, s, "GET", "/api/client/devices", token, nil, 200)["items"].([]any)[0].(map[string]any); row["serviceLog"] != nil {
		t.Fatal("an old agent offers no log", row)
	}
	p.agent = logCapable
	p.active = false
	refused("a device awaiting approval")
	p.active = true
	p.cancel()
	refused("a device that went offline")
	delete(s.hub.peers, d.ID)
	refused("a device that never connected")
}

func TestDeviceLogWaitsOnlyBriefly(t *testing.T) {
	s := testServer(t)
	s.LogWait = 30 * time.Millisecond
	_, d, token, p := logFixture(t, s, logCapable)
	path := "/api/client/devices/" + d.ID + "/log"
	// 没有应答：限时结束，之后迟到的应答不会落到下一次调阅上。
	var stale uint64
	done := answerLog(t, s, p, func(id uint64) *deskv1.LogResponse { stale = id; return nil })
	request(t, s, "POST", path, token, map[string]any{}, 504)
	<-done
	done = answerLog(t, s, p, func(id uint64) *deskv1.LogResponse {
		if id == stale {
			t.Error("request numbers repeat")
		}
		s.handleDeviceMessage(p, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_LogResponse{
			LogResponse: &deskv1.LogResponse{RequestId: stale, Lines: []string{"late"}}}})
		return &deskv1.LogResponse{RequestId: id, Lines: []string{"current"}}
	})
	out := request(t, s, "POST", path, token, map[string]any{}, 200)
	<-done
	if lines := out["lines"].([]any); len(lines) != 1 || lines[0] != "current" {
		t.Fatal("a late answer was delivered", lines)
	}
	// 没人调阅时到达的应答直接丢弃，连接不受影响。
	if !s.handleDeviceMessage(p, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_LogResponse{
		LogResponse: &deskv1.LogResponse{RequestId: 7, Lines: []string{"unasked"}}}}) {
		t.Fatal("an unasked answer must not disconnect the device")
	}
}

func TestOneDeviceLogReadAtATime(t *testing.T) {
	s := testServer(t)
	s.LogWait = 2 * time.Second
	_, d, token, p := logFixture(t, s, logCapable)
	path := "/api/client/devices/" + d.ID + "/log"
	release := make(chan struct{})
	done := answerLog(t, s, p, func(id uint64) *deskv1.LogResponse {
		<-release
		return &deskv1.LogResponse{RequestId: id, Lines: []string{"only"}}
	})
	first := make(chan map[string]any)
	go func() { first <- request(t, s, "POST", path, token, map[string]any{}, 200) }()
	waitSignal(t, func() bool {
		s.hub.mu.RLock()
		defer s.hub.mu.RUnlock()
		return p.log != nil
	})
	request(t, s, "POST", path, token, map[string]any{}, 429)
	close(release)
	if lines := (<-first)["lines"].([]any); len(lines) != 1 || lines[0] != "only" {
		t.Fatal(lines)
	}
	<-done
}

func TestDeviceLogIsBounded(t *testing.T) {
	s := testServer(t)
	_, d, token, p := logFixture(t, s, logCapable)
	lines := make([]string, 0, 260)
	for i := range 260 {
		lines = append(lines, fmt.Sprintf("line %03d", i))
	}
	done := answerLog(t, s, p, func(id uint64) *deskv1.LogResponse { return &deskv1.LogResponse{RequestId: id, Lines: lines} })
	out := request(t, s, "POST", "/api/client/devices/"+d.ID+"/log", token, map[string]any{}, 200)
	<-done
	got := out["lines"].([]any)
	if len(got) != 200 || got[0] != "line 060" || got[199] != "line 259" {
		t.Fatal("the latest 200 lines", len(got), got[0])
	}
}
