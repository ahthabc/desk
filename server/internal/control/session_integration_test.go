package control

import (
	"io"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
)

// 用同一条 WSS 连接完成事件上报与授权查询，验证信令和 HTTP 共用数据库终态。
func TestSessionRevocationOverSignal(t *testing.T) {
	for _, action := range []string{"remove-user", "remove-device", "delete-policy", "disable-offline", "terminate"} {
		t.Run(action, func(t *testing.T) {
			s := testServer(t)
			u := seedUser(t, s, "worker", "user")
			actor := accessFor(t, s, u)
			admin := accessFor(t, s, seedUser(t, s, "ops", "admin"))
			id, key := signalDevice(t, s, "active")
			ug := UserGroup{ID: randomID(), Name: "team"}
			dg := DeviceGroup{ID: randomID(), Name: "workstations"}
			p := Policy{ID: randomID(), Name: "team-control", SubjectType: "user_group", SubjectID: ug.ID, TargetType: "device_group", TargetID: dg.ID, Permission: "control"}
			for _, v := range []any{&ug, &dg, &UserGroupMember{GroupID: ug.ID, UserID: u.ID}, &DeviceGroupMember{GroupID: dg.ID, DeviceID: id}, &p} {
				if err := s.DB.Create(v).Error; err != nil {
					t.Fatal(err)
				}
			}
			ws, auth := signalAuth(t, s, id, key)
			if auth.GetAuthOk() == nil {
				t.Fatal("device authentication failed")
			}
			issued := request(t, s, "POST", "/api/client/sessions", actor, map[string]string{"deviceId": id, "permission": "control", "controllerPubkey": testDevicePublicKey(t)}, 200)
			sid := issued["sessionId"].(string)
			send := func(e *deskv1.SessionEvent) {
				t.Helper()
				signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionEvent{SessionEvent: e}})
				ack := signalRead(t, ws).GetSessionEventAck()
				if ack.GetRejectReason() != 0 || ack.GetSessionId() != sid || ack.GetType() != e.Type {
					t.Fatal("bad event ack", ack)
				}
			}
			now := s.Now().UnixMilli()
			send(&deskv1.SessionEvent{SessionId: sid, Type: eventReserved, AtMs: now})
			send(&deskv1.SessionEvent{SessionId: sid, Type: eventEstablished, AtMs: now, Path: deskv1.ConnectionPath_CONNECTION_PATH_DIRECT})
			overview := func() float64 {
				return request(t, s, "GET", "/api/admin/overview", admin, nil, 200)["activeSessions"].(float64)
			}
			if overview() != 1 {
				t.Fatal("active session not counted")
			}
			if action == "disable-offline" {
				ws.CloseNow()
				waitSignal(t, func() bool { return !s.Online(id) })
			}
			start := time.Now()
			switch action {
			case "remove-user":
				request(t, s, "DELETE", "/api/admin/user-groups/"+ug.ID+"/members/"+u.ID, admin, nil, 200)
			case "remove-device":
				request(t, s, "DELETE", "/api/admin/device-groups/"+dg.ID+"/members/"+id, admin, nil, 200)
			case "delete-policy":
				request(t, s, "DELETE", "/api/admin/policies/"+p.ID, admin, nil, 200)
			case "terminate":
				request(t, s, "POST", "/api/admin/sessions/"+sid+"/terminate", admin, nil, 200)
			case "disable-offline":
				request(t, s, "PATCH", "/api/admin/users/"+u.ID, admin, map[string]bool{"disabled": true}, 200)
			}
			if action == "disable-offline" {
				ws, auth = signalAuth(t, s, id, key)
				if auth.GetAuthOk() == nil {
					t.Fatal("device reauth failed")
				}
				start = time.Now()
			} else {
				revoke := signalRead(t, ws).GetRevoke()
				if revoke.GetSessionId() != sid || revoke.GetReason() != deskv1.Reason_REASON_REVOKED {
					t.Fatal("bad revoke", revoke)
				}
			}
			report := &deskv1.SessionReport{Sessions: []*deskv1.ReportedSession{{SessionId: sid, State: deskv1.ReportedState_REPORTED_STATE_ESTABLISHED}}}
			signalWrite(t, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_SessionReport{SessionReport: report}})
			vs := signalRead(t, ws).GetSessionVerdict().GetVerdicts()
			if len(vs) != 1 || vs[0].SessionId != sid || vs[0].Proceed || vs[0].Reason != deskv1.Reason_REASON_REVOKED {
				t.Fatal("revoked session allowed after report", vs)
			}
			if elapsed := time.Since(start); elapsed > 5*time.Second {
				t.Fatal("revocation exceeded 5 seconds", elapsed)
			}
			if overview() != 0 {
				t.Fatal("revoked session counted as active")
			}
			send(&deskv1.SessionEvent{SessionId: sid, Type: eventEnded, AtMs: now + 500, Reason: deskv1.Reason_REASON_CHANNEL_LOST})
			row := eventRow(t, s, sid)
			if row.State != "ended" || row.Reason != "REVOKED" || row.RevokedAtMS != now || row.EndedAtMS != now+500 || row.EndEstimated {
				t.Fatal("late event changed authorization or audit", row)
			}
		})
	}
}

func TestBatchRevocationPrioritizesEstablished(t *testing.T) {
	s := testServer(t)
	user := seedUser(t, s, "account", "user")
	admin := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	id, key := signalDevice(t, s, "active")
	ws, auth := signalAuth(t, s, id, key)
	if auth.GetAuthOk() == nil {
		t.Fatal("device auth failed")
	}
	p := Policy{ID: randomID(), Name: "test", SubjectType: "user", SubjectID: user.ID, TargetType: "device", TargetID: id, Permission: "control"}
	if err := s.DB.Create(&p).Error; err != nil {
		t.Fatal(err)
	}
	rows := make([]Session, 70)
	for i := range rows {
		rows[i] = Session{ID: randomID(), UserID: user.ID, DeviceID: id, Permission: "control", State: "issued", IssuedAtMS: s.Now().UnixMilli()}
	}
	current := &rows[len(rows)-1]
	current.State = "established"
	current.StartedAtMS = s.Now().UnixMilli()
	if err := s.DB.Create(&rows).Error; err != nil {
		t.Fatal(err)
	}
	request(t, s, "DELETE", "/api/admin/policies/"+p.ID, admin, nil, 200)
	seen := map[string]bool{}
	for i := range rows {
		revoke := signalRead(t, ws).GetRevoke()
		if revoke.GetReason() != deskv1.Reason_REASON_REVOKED || seen[revoke.SessionId] {
			t.Fatal("bad or duplicate revoke", revoke)
		}
		if i == 0 && revoke.SessionId != current.ID {
			t.Fatal("active session waited behind unused tickets")
		}
		seen[revoke.SessionId] = true
	}
	if !s.Online(id) || len(seen) != len(rows) {
		t.Fatal("batch exhausted the connection queue")
	}
}

func TestDeviceApprovalReturnsLiveStatus(t *testing.T) {
	s := testServer(t)
	admin := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	id, key := signalDevice(t, s, "pending")
	ws, auth := signalAuth(t, s, id, key)
	if auth.GetAuthOk() == nil {
		t.Fatal("device auth failed")
	}
	path := "/api/admin/devices/" + id
	result := request(t, s, "POST", path+"/approve", admin, nil, 200)
	if signalRead(t, ws).GetDeviceApproved() == nil {
		t.Fatal("no approval message")
	}
	current := request(t, s, "GET", path, admin, nil, 200)
	if result["online"] != true || current["lastOnlineMs"] != result["lastOnlineMs"] {
		t.Fatal("approval returned stale online status")
	}
}

// 前一笔授权变更已提交，撤销通知尚未入队。下一笔管理操作不能抢先关闭设备。
func TestAdminChangesPublishInCommitOrder(t *testing.T) {
	s := testServer(t)
	admin := accessFor(t, s, seedUser(t, s, "ops", "admin"))
	mux := http.NewServeMux()
	waiting, release := make(chan struct{}), make(chan struct{})
	entered := make(chan struct{}, 1)
	s.route(mux, "POST /api/admin/barrier/{op}", "manage", func(c *Call) (any, error) {
		op := c.R.PathValue("op")
		c.Audit("test", op, nil, nil)
		if op == "revoke" {
			c.After(func() { close(waiting); <-release })
		} else {
			entered <- struct{}{}
		}
		return nil, nil
	})
	invoke := func(op string, body io.Reader) <-chan int {
		done := make(chan int, 1)
		r := httptest.NewRequest("POST", "/api/admin/barrier/"+op, body)
		r.Header.Set("Authorization", "Bearer "+admin)
		go func() { w := httptest.NewRecorder(); mux.ServeHTTP(w, r); done <- w.Code }()
		return done
	}
	first := invoke("revoke", nil)
	select {
	case <-waiting:
	case <-time.After(3 * time.Second):
		close(release)
		t.Fatal("post-commit callback was not reached")
	}
	started := make(chan struct{})
	second := invoke("disable", loadRequestEOF(func() { close(started) }))
	<-started
	select {
	case <-entered:
		t.Error("second admin write overtook the previous post-commit callback")
	case <-time.After(150 * time.Millisecond):
	}
	close(release)
	if <-first != 200 || <-second != 200 {
		t.Fatal("admin request failed")
	}
}
