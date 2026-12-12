package control

import (
	"encoding/json"
	"fmt"
	"io"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
	"gorm.io/gorm"
)

// 在处理器读完请求体时同步，避免把尚未开始处理的 goroutine 算作并发请求。
type loadRequestEOF func()

func (notify loadRequestEOF) Read([]byte) (int, error) {
	notify()
	return 0, io.EOF
}

func TestSessionRevocationDuringLogins(t *testing.T) {
	s := testServer(t)
	authRequire(t, s, false)
	admin := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	id, key := signalDevice(t, s, "active")
	hash, err := hashPassword(testPassword)
	if err != nil {
		t.Fatal(err)
	}
	users := make([]User, 8)
	for i := range users {
		users[i] = User{ID: randomID(), Username: fmt.Sprintf("worker-%d", i), Role: "user", PasswordHash: hash, Version: 1}
	}
	now := s.Now().UnixMilli()
	row := Session{ID: randomID(), UserID: users[0].ID, DeviceID: id, State: "established",
		Permission: "control", IssuedAtMS: now, ReservedAtMS: now, StartedAtMS: now}
	policy := Policy{ID: randomID(), SubjectType: "user", SubjectID: row.UserID, TargetType: "device", TargetID: id, Permission: row.Permission}
	for _, item := range []any{&users, &policy, &row} {
		if err := s.DB.Create(item).Error; err != nil {
			t.Fatal(err)
		}
	}

	// 首个登录已查到账户且尚未校验口令。等其余登录进入处理器、撤销请求到达后放行。
	ready := make(chan struct{}, len(users)+1)
	release := make(chan struct{})
	resume := sync.OnceFunc(func() { close(release) })
	pauseFirst := sync.OnceFunc(func() {
		ready <- struct{}{}
		<-release
	})
	if err := s.DB.Callback().Query().After("gorm:query").Register("test:login_load", func(tx *gorm.DB) {
		if u, ok := tx.Statement.Dest.(*User); ok && u.Role == "user" {
			pauseFirst()
		}
	}); err != nil {
		t.Fatal(err)
	}
	ws, auth := signalAuth(t, s, id, key)
	if auth.GetAuthOk() == nil {
		t.Fatal("device authentication failed")
	}
	handler := s.Handler()
	var wg sync.WaitGroup
	defer wg.Wait()
	defer resume()
	for _, u := range users {
		body := strings.NewReader(fmt.Sprintf(`{"username":%q,"password":%q,"client":"desktop"}`, u.Username, testPassword))
		r := httptest.NewRequest("POST", authPath+"login", io.MultiReader(body, loadRequestEOF(func() { ready <- struct{}{} })))
		r.Header.Set("Content-Type", "application/json")
		wg.Add(1)
		go func() {
			defer wg.Done()
			w := httptest.NewRecorder()
			handler.ServeHTTP(w, r)
			var result struct{ Data struct{ AccessToken string } }
			if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &result) != nil || result.Data.AccessToken == "" {
				t.Errorf("login for %s failed (HTTP %d)", u.Username, w.Code)
			}
		}()
	}
	timeout := time.After(5 * time.Second)
	for range cap(ready) {
		select {
		case <-ready:
		case <-timeout:
			t.Fatal("concurrent logins did not start")
		}
	}

	r := httptest.NewRequest("POST", "/api/admin/sessions/"+row.ID+"/terminate", loadRequestEOF(resume))
	r.Header.Set("Authorization", "Bearer "+admin)
	wg.Add(1)
	start := time.Now()
	go func() {
		defer wg.Done()
		w := httptest.NewRecorder()
		handler.ServeHTTP(w, r)
		if w.Code != 200 {
			t.Errorf("terminate failed (HTTP %d)", w.Code)
		}
	}()
	revoke := signalRead(t, ws).GetRevoke()
	elapsed := time.Since(start)
	if revoke.GetSessionId() != row.ID || revoke.GetReason() != deskv1.Reason_REASON_REVOKED {
		t.Fatal("unexpected revoke", revoke)
	}
	t.Logf("%d concurrent logins, terminate request to WSS Revoke: %v", len(users), elapsed)
	if elapsed > 5*time.Second {
		t.Fatal("revocation exceeded 5 seconds")
	}
}
