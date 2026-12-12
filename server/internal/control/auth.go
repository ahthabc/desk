package control

import (
	"encoding/json"
	"errors"
	"net/http"
	"time"

	"github.com/golang-jwt/jwt/v5"
	"github.com/pquerna/otp/totp"
	"gorm.io/gorm"
)

const (
	challengeTTL  = 5 * time.Minute
	accessTTL     = 15 * time.Minute
	refreshTTL    = 30 * 24 * time.Hour
	refreshCookie = "desk_refresh"
)

func init() {
	// 令牌时间源使用毫秒。库以浮点秒解析 NumericDate，微秒精度避免再次截断一毫秒。
	jwt.TimePrecision = time.Microsecond
}

func (s *Server) authRoutes(r *http.ServeMux) {
	s.route(r, "POST /api/auth/login", "public", loginWith(localAccount))
	s.route(r, "POST /api/auth/totp/setup", "public", challengeStep("setup"))
	s.route(r, "POST /api/auth/totp/activate", "public", challengeStep("activate"))
	s.route(r, "POST /api/auth/login/totp", "public", challengeStep("totp"))
	s.route(r, "POST /api/auth/refresh", "public", exchange(false))
	s.route(r, "POST /api/auth/logout", "public", exchange(true))
	s.route(r, "GET /api/user/info", "login", func(c *Call) (any, error) { return c.User, nil })
	s.route(r, "GET /api/auth/codes", "login", func(c *Call) (any, error) {
		codes := []string{}
		if permissions("staff", c.User, c.Client) {
			codes = append(codes, "admin:read")
			if permissions("manage", c.User, c.Client) {
				codes = append(codes, "admin:manage")
			}
			if permissions("super", c.User, c.Client) {
				codes = append(codes, "admin:settings", "admin:staff")
			}
		}
		return codes, nil
	})
}

func authDenied() error { return fail(401, "登录凭据无效或已过期") }
func authLookup(err error) error {
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return authDenied()
	}
	return err
}

func checkClient(c *Call, client string) error {
	switch client {
	case "desktop":
		return nil
	case "web":
		origins := c.R.Header.Values("Origin")
		if len(origins) != 1 || c.S.Origin == "" || origins[0] != c.S.Origin {
			return fail(403, "来源不匹配")
		}
		return nil
	default:
		return fail(400, "客户端类型无效")
	}
}

func failedLogin(c *Call, u User) error {
	u.Failures++
	if u.Failures >= 5 {
		u.LockedUntilMS = c.Now + (15 * time.Minute).Milliseconds()
	}
	if err := c.DB.Save(&u).Error; err != nil {
		return err
	}
	return commitError(authDenied())
}

// 账号校验入口。只有完整登录成功才清除失败计数。
type credentialVerifier func(c *Call, username, password string) (User, error)

func localAccount(c *Call, username, password string) (User, error) {
	name, err := normalizeUsername(username)
	if err != nil {
		return User{}, authDenied()
	}
	var u User
	if err = c.DB.First(&u, "username = ?", name).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			derive(password, make([]byte, 16))
		}
		return User{}, authLookup(err)
	}
	if u.Disabled || u.LockedUntilMS > c.Now {
		return User{}, authDenied()
	}
	if u.LockedUntilMS != 0 {
		u.LockedUntilMS, u.Failures = 0, 0
	}
	if !verifyPassword(u.PasswordHash, password) {
		return User{}, failedLogin(c, u)
	}
	return u, nil
}

func loginWith(verify credentialVerifier) func(*Call) (any, error) {
	return func(c *Call) (any, error) {
		var in struct{ Username, Password, Client string }
		if err := decode(c, &in); err != nil {
			return nil, err
		}
		if err := checkClient(c, in.Client); err != nil {
			return nil, err
		}
		u, err := verify(c, in.Username, in.Password)
		if err != nil {
			return nil, err
		}
		if in.Client == "web" && !permissions("staff", u, in.Client) {
			return nil, fail(403, "没有后台访问权限")
		}
		required, err := requireTOTP(c.DB)
		if err != nil {
			return nil, err
		}
		if u.TOTPSecret == "" && !required {
			return loginSuccess(c, u, in.Client)
		}
		if err := c.DB.Where("expires_at_ms <= ?", c.Now).Delete(&Challenge{}).Error; err != nil {
			return nil, err
		}
		token := randomToken()
		ch := Challenge{ID: randomID(), UserID: u.ID, Version: u.Version, TokenHash: digest(token), Client: in.Client, Purpose: "totp", ExpiresAtMS: c.Now + challengeTTL.Milliseconds()}
		if u.TOTPSecret == "" {
			ch.Purpose = "setup"
		}
		if err := c.DB.Create(&ch).Error; err != nil {
			return nil, err
		}
		return map[string]string{"challengeToken": token, "step": ch.Purpose}, nil
	}
}

func currentUser(db *gorm.DB, id string, version int64, client string) (User, error) {
	var u User
	if err := db.First(&u, "id = ? AND version = ? AND disabled = ?", id, version, false).Error; err != nil {
		return User{}, authLookup(err)
	}
	if client != "desktop" && !permissions("staff", u, client) {
		return User{}, authDenied()
	}
	return u, nil
}

func challengeStep(purpose string) func(*Call) (any, error) {
	return func(c *Call) (any, error) {
		var in struct{ ChallengeToken, Code string }
		if purpose == "setup" {
			var setup struct{ ChallengeToken string }
			if err := decode(c, &setup); err != nil {
				return nil, err
			}
			in.ChallengeToken = setup.ChallengeToken
		} else if err := decode(c, &in); err != nil {
			return nil, err
		}
		var ch Challenge
		if err := c.DB.First(&ch, "token_hash = ? AND purpose = ? AND expires_at_ms > ?", digest(in.ChallengeToken), purpose, c.Now).Error; err != nil {
			return nil, authLookup(err)
		}
		if err := checkClient(c, ch.Client); err != nil {
			return nil, err
		}
		u, err := currentUser(c.DB, ch.UserID, ch.Version, ch.Client)
		if err != nil {
			return nil, err
		}
		if u.LockedUntilMS > c.Now || (purpose == "totp") != (u.TOTPSecret != "") {
			return nil, authDenied()
		}
		if u.LockedUntilMS != 0 {
			u.LockedUntilMS, u.Failures = 0, 0
		}
		if purpose == "setup" {
			key, err := totp.Generate(totp.GenerateOpts{Issuer: "Desk", AccountName: u.Username})
			if err != nil {
				return nil, err
			}
			ch.Secret, err = sealTOTP(c.S.Master, u.ID, key.Secret())
			if err != nil {
				return nil, err
			}
			token := randomToken()
			ch.Purpose, ch.TokenHash = "activate", digest(token)
			if err := c.DB.Save(&ch).Error; err != nil {
				return nil, err
			}
			return map[string]string{"secret": key.Secret(), "uri": key.URL(), "challengeToken": token}, nil
		}
		if err := c.DB.Delete(&ch).Error; err != nil {
			return nil, err
		}
		encrypted := u.TOTPSecret
		if purpose == "activate" {
			encrypted = ch.Secret
		}
		secret, err := openTOTP(c.S.Master, u.ID, encrypted)
		if err != nil {
			return nil, err
		}
		step, ok := totpStep(secret, in.Code, c.Now, u.LastTOTPStep)
		if !ok {
			return nil, failedLogin(c, u)
		}
		if purpose == "activate" {
			u.TOTPSecret = encrypted
			u.Version++ // 让并行绑定挑战、旧密码登录令牌同时失效。
		}
		u.LastTOTPStep = step
		return loginSuccess(c, u, ch.Client)
	}
}

func loginSuccess(c *Call, u User, client string) (any, error) {
	u.Failures, u.LockedUntilMS = 0, 0
	if err := c.DB.Save(&u).Error; err != nil {
		return nil, err
	}
	return issue(c, u, client)
}

// JWT 的 jti 指向同一登录产生的刷新记录。轮换、退出后旧访问令牌也随之失效。
func issue(c *Call, u User, client string) (any, error) {
	token := randomToken()
	row := RefreshToken{ID: randomID(), UserID: u.ID, TokenHash: digest(token), Version: u.Version, Client: client, ExpiresAtMS: c.Now + refreshTTL.Milliseconds()}
	if err := c.DB.Where("expires_at_ms <= ?", c.Now).Delete(&RefreshToken{}).Error; err != nil {
		return nil, err
	}
	if err := c.DB.Create(&row).Error; err != nil {
		return nil, err
	}
	now := time.UnixMilli(c.Now)
	claims := jwt.RegisteredClaims{ID: row.ID, Subject: u.ID, Issuer: "desk", Audience: jwt.ClaimStrings{"desk-api"}, IssuedAt: jwt.NewNumericDate(now), ExpiresAt: jwt.NewNumericDate(now.Add(accessTTL))}
	access, err := jwt.NewWithClaims(jwt.SigningMethodHS256, claims).SignedString(c.S.JWT[:])
	if err != nil {
		return nil, err
	}
	result := map[string]string{"accessToken": access}
	if client == "web" {
		writeRefresh(c, token)
	} else {
		result["refreshToken"] = token
	}
	return result, nil
}

func writeRefresh(c *Call, token string) {
	age := int(refreshTTL / time.Second)
	if token == "" {
		age = -1
	}
	c.After(func() {
		http.SetCookie(c.W, &http.Cookie{Name: refreshCookie, Path: "/api/auth", MaxAge: age, Value: token, HttpOnly: true, Secure: true, SameSite: http.SameSiteStrictMode})
	})
}

func exchange(logout bool) func(*Call) (any, error) {
	return func(c *Call) (any, error) {
		var in struct {
			Client       string
			RefreshToken json.RawMessage
		}
		if err := decode(c, &in); err != nil {
			return nil, err
		}
		if err := checkClient(c, in.Client); err != nil {
			return nil, err
		}
		cookies := c.R.CookiesNamed(refreshCookie)
		var token string
		if in.Client == "web" {
			if in.RefreshToken != nil || len(cookies) != 1 {
				return nil, authDenied()
			}
			token = cookies[0].Value
		} else {
			if in.RefreshToken != nil && json.Unmarshal(in.RefreshToken, &token) != nil {
				return nil, fail(400, "invalid JSON")
			}
			if token == "" || len(cookies) != 0 {
				return nil, authDenied()
			}
		}
		var row RefreshToken
		if err := c.DB.First(&row, "token_hash = ? AND client = ? AND revoked = ? AND expires_at_ms > ?", digest(token), in.Client, false, c.Now).Error; err != nil {
			return nil, authLookup(err)
		}
		u, err := currentUser(c.DB, row.UserID, row.Version, in.Client)
		if err != nil {
			return nil, err
		}
		changed := c.DB.Model(&row).Where("revoked = ?", false).Update("revoked", true)
		if changed.Error != nil {
			return nil, changed.Error
		}
		if changed.RowsAffected != 1 {
			return nil, authDenied()
		}
		if logout {
			if row.Client == "web" {
				writeRefresh(c, "")
			}
			return nil, nil
		}
		required, err := requireTOTP(c.DB)
		if err != nil {
			return nil, err
		}
		if required && u.TOTPSecret == "" {
			return nil, authDenied()
		}
		return issue(c, u, row.Client)
	}
}

func (s *Server) authenticate(db *gorm.DB, bearer string, now int64) (User, string, error) {
	var claims jwt.RegisteredClaims
	token, err := jwt.ParseWithClaims(bearer, &claims, func(*jwt.Token) (any, error) { return s.JWT[:], nil },
		jwt.WithValidMethods([]string{"HS256"}), jwt.WithExpirationRequired(), jwt.WithIssuer("desk"), jwt.WithAudience("desk-api"),
		jwt.WithIssuedAt(), jwt.WithTimeFunc(func() time.Time { return time.UnixMilli(now) }))
	if err != nil || !token.Valid || claims.IssuedAt == nil || claims.ID == "" || claims.Subject == "" {
		return User{}, "", authDenied()
	}
	var row RefreshToken
	if err := db.First(&row, "id = ? AND user_id = ? AND revoked = ? AND expires_at_ms > ?", claims.ID, claims.Subject, false, now).Error; err != nil {
		return User{}, "", authLookup(err)
	}
	u, err := currentUser(db, row.UserID, row.Version, row.Client)
	return u, row.Client, err
}
