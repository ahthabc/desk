package control

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/golang-jwt/jwt/v5"
	"github.com/pquerna/otp/totp"
)

const authPath = "/api/auth/"

func authRequire(t *testing.T, s *Server, on bool) {
	t.Helper()
	value := "false"
	if on {
		value = "true"
	}
	if err := s.DB.Save(&Setting{Key: "require_totp", Value: value}).Error; err != nil {
		t.Fatal(err)
	}
}

func authLogin(t *testing.T, s *Server, u User, client string, want int) map[string]any {
	t.Helper()
	return request(t, s, "POST", authPath+"login", "", map[string]string{"username": u.Username, "password": testPassword, "client": client}, want)
}

func authOTP(t *testing.T, secret string, now time.Time) string {
	t.Helper()
	code, err := totp.GenerateCode(secret, now)
	if err != nil {
		t.Fatal(err)
	}
	return code
}

func TestAuthBinding(t *testing.T) {
	s := testServer(t)
	u := seedUser(t, s, "alice", "user")
	authLogin(t, s, u, "web", 403)
	login := authLogin(t, s, u, "desktop", 200)
	if login["step"] != "setup" || login["accessToken"] != nil {
		t.Fatal("expected binding")
	}
	setupBody := map[string]any{"challengeToken": login["challengeToken"]}
	request(t, s, "POST", authPath+"totp/setup", "", map[string]any{"challengeToken": login["challengeToken"], "code": ""}, 400)
	setup := request(t, s, "POST", authPath+"totp/setup", "", setupBody, 200)
	request(t, s, "POST", authPath+"totp/setup", "", setupBody, 401)
	secret := setup["secret"].(string)
	var challenge Challenge
	if err := s.DB.First(&challenge).Error; err != nil || strings.Contains(challenge.Secret, secret) || challenge.TokenHash != digest(setup["challengeToken"].(string)) {
		t.Fatal("challenge state", err)
	}
	body := map[string]any{"challengeToken": setup["challengeToken"], "code": authOTP(t, secret, s.Now())}
	request(t, s, "POST", authPath+"login/totp", "", body, 401)
	// 密钥错误必须使整个事务回滚，恢复密钥后同一挑战仍可用。
	s.Master[0] ^= 1
	request(t, s, "POST", authPath+"totp/activate", "", body, 500)
	s.Master[0] ^= 1
	data := request(t, s, "POST", authPath+"totp/activate", "", body, 200)
	request(t, s, "POST", authPath+"totp/activate", "", body, 401)
	if err := s.DB.First(&u).Error; err != nil || u.TOTPSecret == "" || u.TOTPSecret == secret || u.LastTOTPStep != s.Now().Unix()/30 {
		t.Fatal("encrypted TOTP", err)
	}
	info := request(t, s, "GET", "/api/user/info", data["accessToken"].(string), nil, 200)
	if info["username"] != "alice" || info["passwordHash"] != nil || info["totpSecret"] != nil {
		t.Fatal("user info")
	}
	authRequire(t, s, false)
	login = authLogin(t, s, u, "desktop", 200)
	if login["step"] != "totp" {
		t.Fatal("bound TOTP bypassed")
	}
	body["challengeToken"] = login["challengeToken"]
	request(t, s, "POST", authPath+"login/totp", "", body, 401)
	// 同一时间步的两个独立挑战最多能成功一次。
	now := s.Now().Add(30 * time.Second)
	s.Now = func() time.Time { return now }
	var payloads [][]byte
	for range 2 {
		challenge := authLogin(t, s, u, "desktop", 200)["challengeToken"]
		b, _ := json.Marshal(map[string]any{"challengeToken": challenge, "code": authOTP(t, secret, now)})
		payloads = append(payloads, b)
	}
	authRace(t, s, "login/totp", payloads)
}

func authRace(t *testing.T, s *Server, path string, bodies [][]byte) {
	t.Helper()
	handler := s.Handler()
	var wg sync.WaitGroup
	status := make(chan int, len(bodies))
	for _, body := range bodies {
		wg.Add(1)
		go func() {
			defer wg.Done()
			w := httptest.NewRecorder()
			r := httptest.NewRequest("POST", authPath+path, bytes.NewReader(body))
			r.Header.Set("Content-Type", "application/json")
			handler.ServeHTTP(w, r)
			status <- w.Code
		}()
	}
	wg.Wait()
	a, b := <-status, <-status
	if !(a == 200 && b == 401 || b == 200 && a == 401) {
		t.Fatalf("%s statuses %d, %d", path, a, b)
	}
}

func TestAuthLockAndChallengeExpiry(t *testing.T) {
	s := testServer(t)
	u := seedUser(t, s, "alice", "user")
	now := s.Now()
	s.Now = func() time.Time { return now }
	expiry := authLogin(t, s, u, "desktop", 200)
	now = now.Add(5 * time.Minute)
	request(t, s, "POST", authPath+"totp/setup", "", map[string]any{"challengeToken": expiry["challengeToken"]}, 401)
	for range 4 {
		request(t, s, "POST", authPath+"login", "", map[string]string{"username": "alice", "client": "desktop", "password": "bad"}, 401)
	}
	login := authLogin(t, s, u, "desktop", 200)
	setup := request(t, s, "POST", authPath+"totp/setup", "", map[string]any{"challengeToken": login["challengeToken"]}, 200)
	wrong := map[string]any{"challengeToken": setup["challengeToken"], "code": "bad"}
	request(t, s, "POST", authPath+"totp/activate", "", wrong, 401)
	if err := s.DB.First(&u).Error; err != nil || u.Failures != 5 || u.LockedUntilMS != now.Add(15*time.Minute).UnixMilli() {
		t.Fatal("failure count did not persist", err)
	}
	now = now.Add(15*time.Minute - time.Millisecond)
	authLogin(t, s, u, "desktop", 401)
	now = now.Add(time.Millisecond)
	authLogin(t, s, u, "desktop", 200)
	request(t, s, "POST", authPath+"totp/activate", "", wrong, 401)
}

func TestAuthTokenLifetime(t *testing.T) {
	s := testServer(t)
	u := seedUser(t, s, "alice", "user")
	authRequire(t, s, false)
	now := s.Now()
	s.Now = func() time.Time { return now }
	login := authLogin(t, s, u, "desktop", 200)
	access := login["accessToken"].(string)
	refresh := login["refreshToken"].(string)
	var row RefreshToken
	if err := s.DB.First(&row).Error; err != nil || row.TokenHash != digest(refresh) || row.ExpiresAtMS != now.Add(30*24*time.Hour).UnixMilli() {
		t.Fatal("refresh storage", err)
	}
	request(t, s, "GET", "/api/user/info", access+"x", nil, 401)
	for _, disabled := range []bool{true, false} {
		if err := s.DB.Model(&u).Update("disabled", disabled).Error; err != nil {
			t.Fatal(err)
		}
		if disabled {
			request(t, s, "GET", "/api/user/info", access, nil, 401)
		}
	}
	now = now.Add(15*time.Minute - time.Millisecond)
	request(t, s, "GET", "/api/user/info", access, nil, 200)
	now = now.Add(time.Millisecond)
	request(t, s, "GET", "/api/user/info", access, nil, 401)
	body := map[string]string{"client": "desktop", "refreshToken": refresh}
	authRequire(t, s, true)
	request(t, s, "POST", authPath+"refresh", "", body, 401)
	authRequire(t, s, false)
	now = time.UnixMilli(row.ExpiresAtMS)
	request(t, s, "POST", authPath+"refresh", "", body, 401)
}

func TestAuthIssuedAt(t *testing.T) {
	s := testServer(t)
	u := seedUser(t, s, "alice", "user")
	authRequire(t, s, false)
	authLogin(t, s, u, "desktop", 200)
	var row RefreshToken
	if err := s.DB.First(&row).Error; err != nil {
		t.Fatal(err)
	}
	now := s.Now()
	for _, tc := range []struct {
		name string
		iat  *jwt.NumericDate
		want int
	}{
		{"missing", nil, 401},
		{"future", jwt.NewNumericDate(now.Add(time.Second)), 401},
		{"current", jwt.NewNumericDate(now), 200},
	} {
		t.Run(tc.name, func(t *testing.T) {
			claims := jwt.RegisteredClaims{
				ID: row.ID, Subject: u.ID, Issuer: "desk", Audience: jwt.ClaimStrings{"desk-api"},
				IssuedAt: tc.iat, ExpiresAt: jwt.NewNumericDate(now.Add(accessTTL)),
			}
			access, err := jwt.NewWithClaims(jwt.SigningMethodHS256, claims).SignedString(s.JWT[:])
			if err != nil {
				t.Fatal(err)
			}
			request(t, s, "GET", "/api/user/info", access, nil, tc.want)
		})
	}
}

func TestAuthTokenLifetimeAtFractionalSeconds(t *testing.T) {
	s := testServer(t)
	u := seedUser(t, s, "alice", "user")
	authRequire(t, s, false)
	base := s.Now()
	for _, offset := range []time.Duration{time.Millisecond, 123 * time.Millisecond, 999 * time.Millisecond} {
		t.Run(offset.String(), func(t *testing.T) {
			now := base.Add(offset)
			s.Now = func() time.Time { return now }
			access := authLogin(t, s, u, "desktop", 200)["accessToken"].(string)
			request(t, s, "GET", "/api/user/info", access, nil, 200)
			now = now.Add(accessTTL - time.Millisecond)
			request(t, s, "GET", "/api/user/info", access, nil, 200)
			now = now.Add(time.Millisecond)
			request(t, s, "GET", "/api/user/info", access, nil, 401)
		})
	}
}

func TestAuthRefreshAndLogout(t *testing.T) {
	s := testServer(t)
	u := seedUser(t, s, "alice", "user")
	authRequire(t, s, false)
	login := authLogin(t, s, u, "desktop", 200)
	body := map[string]any{"client": "desktop", "refreshToken": login["refreshToken"]}
	next := request(t, s, "POST", authPath+"refresh", "", body, 200)
	request(t, s, "POST", authPath+"refresh", "", body, 401)
	request(t, s, "GET", "/api/user/info", login["accessToken"].(string), nil, 401)
	body["refreshToken"] = next["refreshToken"]
	request(t, s, "POST", authPath+"logout", "", body, 200)
	request(t, s, "POST", authPath+"refresh", "", body, 401)
	request(t, s, "GET", "/api/user/info", next["accessToken"].(string), nil, 401)
	login = authLogin(t, s, u, "desktop", 200)
	body["refreshToken"] = login["refreshToken"]
	b, _ := json.Marshal(body)
	authRace(t, s, "refresh", [][]byte{b, b})
}

func TestAuthWebCookie(t *testing.T) {
	s := testServer(t)
	seedUser(t, s, "alice", "admin")
	authRequire(t, s, false)
	post := func(path, origin string, body any, cookie *http.Cookie, want int) *http.Cookie {
		t.Helper()
		b, _ := json.Marshal(body)
		r := httptest.NewRequest("POST", authPath+path, bytes.NewReader(b))
		r.Header.Set("Origin", origin)
		r.Header.Set("Content-Type", "application/json")
		if cookie != nil {
			r.AddCookie(cookie)
		}
		w := httptest.NewRecorder()
		s.Handler().ServeHTTP(w, r)
		if w.Code != want || strings.Contains(w.Body.String(), "refreshToken") {
			t.Fatalf("%s status or body", path)
		}
		cookies := w.Result().Cookies()
		if want != 200 {
			if len(cookies) > 0 {
				t.Fatal("cookie on failed request")
			}
			return nil
		}
		if len(cookies) != 1 {
			t.Fatal("missing cookie")
		}
		return cookies[0]
	}
	login := map[string]string{"username": "alice", "client": "web", "password": testPassword}
	cookie := post("login", s.Origin, login, nil, 200)
	if !cookie.Secure || !cookie.HttpOnly || cookie.SameSite != http.SameSiteStrictMode || cookie.MaxAge != 30*86400 {
		t.Fatal("cookie attributes")
	}
	web := map[string]string{"client": "web"}
	post("refresh", "https://other.test", web, cookie, 403)
	post("refresh", s.Origin, map[string]any{"client": "web", "refreshToken": ""}, cookie, 401)
	post("refresh", s.Origin, map[string]any{"client": "web", "refreshToken": nil}, cookie, 401)
	post("refresh", s.Origin, map[string]string{"client": "desktop", "refreshToken": cookie.Value}, nil, 401)
	next := post("refresh", s.Origin, web, cookie, 200)
	if next.Value == cookie.Value {
		t.Fatal("rotation")
	}
	if post("logout", s.Origin, web, next, 200).MaxAge >= 0 {
		t.Fatal("cookie retained")
	}
}

func TestAuthCodes(t *testing.T) {
	s := testServer(t)
	for _, tc := range []struct{ role, want string }{
		{"super_admin", "admin:read,admin:manage,admin:settings,admin:staff"},
		{"admin", "admin:read,admin:manage"},
		{"auditor", "admin:read"},
		{"user", ""},
	} {
		u := seedUser(t, s, "role-"+tc.role, tc.role)
		token := accessFor(t, s, u)
		r := httptest.NewRequest("GET", authPath+"codes", nil)
		r.Header.Set("Authorization", "Bearer "+token)
		w := httptest.NewRecorder()
		s.Handler().ServeHTTP(w, r)
		var resp struct{ Data []string }
		if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &resp) != nil || resp.Data == nil || strings.Join(resp.Data, ",") != tc.want {
			t.Fatalf("%s: %s", tc.role, w.Body.String())
		}
	}
}
