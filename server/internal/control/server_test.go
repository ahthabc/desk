package control

import (
	"bytes"
	"desk/server/internal/ticket"
	"encoding/json"
	"errors"
	"gorm.io/gorm"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"
)

const testPassword = "test-password-42"

func testServer(t *testing.T) *Server {
	t.Helper()
	signer, err := ticket.NewSignerFromSeed(bytes.Repeat([]byte{3}, 32))
	if err != nil {
		t.Fatal(err)
	}
	s := NewServer(testDB(t), signer, [32]byte{1}, [32]byte{2}, "https://desk.test")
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
		return m
	}
	return map[string]any{}
}

func TestWriteRollback(t *testing.T) {
	s := testServer(t)
	token := accessFor(t, s, seedUser(t, s, "manager", "admin"))
	const path = "/api/admin/probe"
	for _, mode := range []string{"missing", "recheck", "success"} {
		t.Run(mode, func(t *testing.T) {
			notified := false
			s.Recheck = func(tx *gorm.DB, now int64) (func(), error) {
				if mode == "recheck" {
					return nil, errors.New("recheck failed")
				}
				return func() { notified = true }, nil
			}
			mux := http.NewServeMux()
			s.route(mux, "POST "+path, "manage", func(c *Call) (any, error) {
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
			if s.DB.Find(&logs).Error != nil || s.DB.Find(&groups).Error != nil || len(logs) != want || len(groups) != want || notified != (want == 1) || w.Code != status {
				t.Fatal(w.Code, len(groups), len(logs), notified)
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
