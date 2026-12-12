package control

import (
	"bytes"
	"crypto/rand"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"desk/server/internal/ticket"
	"gorm.io/gorm"
)

const testPassword = "test-password-42"

func testServer(t *testing.T) *Server {
	t.Helper()
	var seed, masterKey, jwtKey [32]byte
	rand.Read(seed[:])
	rand.Read(masterKey[:])
	rand.Read(jwtKey[:])
	signer, err := ticket.NewSignerFromSeed(seed[:])
	if err != nil {
		t.Fatal(err)
	}
	s := NewServer(testDB(t), signer, masterKey, jwtKey, "https://desk.test")
	s.Now = func() time.Time { return time.Unix(1800000000, 0) }
	return s
}
func seedUser(t *testing.T, s *Server, name, role string) User {
	t.Helper()
	hash, err := hashPassword(testPassword)
	if err != nil {
		t.Fatal(err)
	}
	u := User{ID: randomID(), Username: name, Role: role, PasswordHash: hash, Version: 1}
	if err := s.DB.Create(&u).Error; err != nil {
		t.Fatal(err)
	}
	return u
}
func accessFor(t *testing.T, s *Server, u User) string {
	t.Helper()
	var setting Setting
	if err := s.DB.First(&setting, &Setting{Key: "require_totp"}).Error; err != nil {
		t.Fatal(err)
	}
	orig := setting.Value
	if err := s.DB.Model(&setting).Update("value", "false").Error; err != nil {
		t.Fatal(err)
	}
	client := "web"
	if u.Role == "user" {
		client = "desktop"
	}
	data := request(t, s, "POST", "/api/auth/login", "", map[string]string{"username": u.Username, "password": testPassword, "client": client}, 200)
	if err := s.DB.Model(&setting).Update("value", orig).Error; err != nil {
		t.Fatal(err)
	}
	return data["accessToken"].(string)
}
func request(t *testing.T, s *Server, method, path, bearer string, body any, want int) map[string]any {
	t.Helper()
	data, _ := requestWithRecorder(t, s, method, path, bearer, body, want)
	return data
}

func requestWithRecorder(t *testing.T, s *Server, method, path, bearer string, body any, want int) (map[string]any, *httptest.ResponseRecorder) {
	t.Helper()
	var raw []byte
	if body != nil {
		var err error
		raw, err = json.Marshal(body)
		if err != nil {
			t.Fatal(err)
		}
	}
	req := httptest.NewRequest(method, path, bytes.NewReader(raw))
	req.Header.Set("Origin", s.Origin)
	req.Header.Set("Content-Type", "application/json")
	if bearer != "" {
		req.Header.Set("Authorization", "Bearer "+bearer)
	}
	w := httptest.NewRecorder()
	s.Handler().ServeHTTP(w, req)
	var out struct {
		Code    int
		Data    any
		Message string
	}
	err := json.Unmarshal(w.Body.Bytes(), &out)
	if err != nil || w.Code != want || want == 200 && out.Code != 0 || want != 200 && out.Code != want {
		t.Fatalf("%s %s: got %d/%d %s, want %d: %v", method, path, w.Code, out.Code, out.Message, want, err)
	}
	if m, ok := out.Data.(map[string]any); ok {
		return m, w
	}
	return map[string]any{}, w
}

func TestWriteRollback(t *testing.T) {
	s := testServer(t)
	token := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	const path = "/api/admin/probe"
	for _, mode := range []string{"missing", "recheck", "success"} {
		t.Run(mode, func(t *testing.T) {
			notified, afterCalled := false, false
			s.Recheck = func(tx *gorm.DB, now int64) (func(), error) {
				if mode == "recheck" {
					return nil, errors.New("recheck failed")
				}
				return func() { notified = true }, nil
			}
			mux := http.NewServeMux()
			s.route(mux, "POST "+path, "manage", func(c *Call) (any, error) {
				c.After(func() { afterCalled = true })
				g := UserGroup{ID: randomID(), Name: "probe"}
				if err := c.DB.Create(&g).Error; err != nil {
					return nil, err
				}
				if mode != "missing" {
					c.Audit("probe", g.ID, nil, g)
				}
				c.Changed()
				return g, nil
			})
			r := httptest.NewRequest("POST", path, nil)
			r.Header.Set("Authorization", "Bearer "+token)
			r.Header.Set("X-Forwarded-For", "203.0.113.9")
			w := httptest.NewRecorder()
			mux.ServeHTTP(w, r)
			want, status := 0, 500
			if mode == "success" {
				want, status = 1, 200
			}
			var logs []AdminAuditLog
			var groups []UserGroup
			if s.DB.Find(&logs).Error != nil || s.DB.Find(&groups).Error != nil || len(logs) != want || len(groups) != want || w.Code != status {
				t.Fatalf("status=%d groups=%d logs=%d", w.Code, len(groups), len(logs))
			}
			if notified != (want == 1) || afterCalled != (want == 1) {
				t.Fatalf("recheck notification executed=%v, handler callback executed=%v", notified, afterCalled)
			}
			if want == 1 && logs[0].IP != "192.0.2.1" {
				t.Fatal("trusted a forwarded header")
			}
		})
	}
}

func TestAuditProxy(t *testing.T) {
	r := httptest.NewRequest("POST", "/api/admin/probe", nil)
	r.RemoteAddr = "127.0.0.1:12345"
	r.Header.Set("X-Real-IP", "203.0.113.5")
	for _, tc := range []struct{ trust, want string }{{"", "127.0.0.1"}, {"127.0.0.2", "127.0.0.1"}, {"127.0.0.1", "203.0.113.5"}} {
		c := &Call{S: &Server{TrustedProxy: tc.trust}, R: r}
		c.Audit("probe", "id", nil, nil)
		if c.audit.IP != tc.want {
			t.Fatal(c.audit.IP)
		}
	}
}
