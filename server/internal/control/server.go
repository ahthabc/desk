package control

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
	"desk/server/internal/ticket"
	"gorm.io/gorm"
)

type Server struct {
	DB             *gorm.DB
	TrustedProxy   string
	Signer         *ticket.Signer
	Master, JWT    [32]byte
	Origin         string
	Now            func() time.Time
	Online         func(string) bool
	Connectable    func(string) bool
	AgentStatus    func(string) *deskv1.AgentStatus
	ActiveSessions func() int
	// 1c 在同一事务中重新判定，返回仅在提交成功后发送通知的回调。
	Recheck        func(*gorm.DB, int64) (func(), error)
	hub            *deviceHub
	mu             sync.Mutex
	adminWrites    sync.Mutex
	passwordLogins sync.Mutex
	startedMS      int64
	lastReports    map[string]int64
	relayAddrs     []string
	relaySecrets   map[string]string
	nextRelay      int
	// 调阅设备日志时等待设备应答的时限。
	LogWait time.Duration
}

func NewServer(db *gorm.DB, signer *ticket.Signer, master, jwt [32]byte, origin string) *Server {
	s := &Server{DB: db, Signer: signer, Master: master, JWT: jwt, Origin: origin, Now: time.Now,
		startedMS: time.Now().UnixMilli(), lastReports: make(map[string]int64), hub: newDeviceHub(), LogWait: 5 * time.Second}
	s.Online = s.hub.online
	s.Connectable = s.hub.connectable
	s.AgentStatus = s.hub.status
	s.Recheck = s.recheckSessions
	return s
}

type Call struct {
	S            *Server
	DB           *gorm.DB
	User         User
	Client       string
	Now          int64
	R            *http.Request
	W            http.ResponseWriter
	after        []func()
	audit        *AdminAuditLog
	auditErr     error
	changed      bool
	advanceRelay bool
}

func (c *Call) After(f func()) {
	if f != nil {
		c.after = append(c.after, f)
	}
}
func (c *Call) Changed() { c.changed = true }
func (c *Call) Audit(action, object string, before, after any) {
	if c.audit != nil || action == "" || object == "" {
		c.auditErr = errors.New("invalid audit record")
		return
	}
	b, err := json.Marshal(before)
	if err != nil {
		c.auditErr = err
		return
	}
	a, err := json.Marshal(after)
	if err != nil {
		c.auditErr = err
		return
	}
	c.audit = &AdminAuditLog{ID: randomID(), ActorID: c.User.ID, IP: c.clientIP(), Action: action, Object: object, Before: string(b), After: string(a), AtMS: c.Now}
}

func (c *Call) clientIP() string {
	host, _, err := net.SplitHostPort(c.R.RemoteAddr)
	if err != nil {
		host = c.R.RemoteAddr
	}
	if c.S.TrustedProxy != "" && net.ParseIP(host).Equal(net.ParseIP(c.S.TrustedProxy)) {
		if ips := c.R.Header.Values("X-Real-IP"); len(ips) == 1 && net.ParseIP(ips[0]) != nil {
			host = net.ParseIP(ips[0]).String()
		}
	}
	return host
}
func randomID() string { var x [16]byte; rand.Read(x[:]); return hex.EncodeToString(x[:]) }
func randomToken() string {
	var x [32]byte
	rand.Read(x[:])
	return base64.RawURLEncoding.EncodeToString(x[:])
}
func digest(token string) string { h := sha256.Sum256([]byte(token)); return hex.EncodeToString(h[:]) }

var usernameRE = regexp.MustCompile("^[a-z0-9_.-]{3,64}$")

func normalizeUsername(raw string) (string, error) {
	name := strings.ToLower(strings.TrimSpace(raw))
	if !usernameRE.MatchString(name) {
		return "", fail(400, "invalid username")
	}
	return name, nil
}

type apiError struct {
	status int
	msg    string
}

func (e *apiError) Error() string       { return e.msg }
func fail(status int, msg string) error { return &apiError{status, msg} }

type recordedFailure struct{ error }

func commitError(err error) error { return recordedFailure{err} }
func found(err error) error {
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return fail(404, "not found")
	}
	return err
}
func decode(c *Call, dst any) error {
	d := json.NewDecoder(c.R.Body)
	d.DisallowUnknownFields()
	if d.Decode(dst) != nil || d.Decode(&struct{}{}) != io.EOF {
		return fail(400, "invalid JSON")
	}
	return nil
}
func respond(w http.ResponseWriter, data any, err error) {
	status, code, msg := 200, 0, ""
	if err != nil {
		status, msg, data = 500, "internal error", nil
		var a *apiError
		if errors.As(err, &a) {
			status, msg = a.status, a.msg
		} else if errors.Is(err, gorm.ErrDuplicatedKey) {
			status, msg = 409, "already exists"
		}
		code = status
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]any{"code": code, "data": data, "message": msg})
}
func permissions(scope string, u User, client string) bool {
	if scope == "login" {
		return true
	}
	if client != "web" {
		return false
	}
	switch scope {
	case "staff":
		return u.Role == "super_admin" || u.Role == "admin" || u.Role == "auditor"
	case "manage":
		return u.Role == "super_admin" || u.Role == "admin"
	case "super":
		return u.Role == "super_admin"
	}
	return false
}
func (s *Server) route(m *http.ServeMux, pattern, scope string, handle func(*Call) (any, error)) {
	m.HandleFunc(pattern, func(w http.ResponseWriter, r *http.Request) {
		// 在事务与互斥锁之外读完有上限的请求体。
		raw, err := io.ReadAll(http.MaxBytesReader(w, r.Body, 64<<10))
		if err != nil {
			respond(w, nil, fail(413, "request too large"))
			return
		}
		r.Body = io.NopCloser(strings.NewReader(string(raw)))
		c := &Call{R: r, W: w, S: s}
		data, err := s.dispatch(c, scope, handle)
		respond(w, data, err)
	})
}

func (c *Call) adminWrite() bool {
	return strings.HasPrefix(c.R.URL.Path, "/api/admin/") && c.R.Method != http.MethodGet && c.R.Method != http.MethodHead
}

// 管理事务与提交回调共同排序，先推送上一笔撤销，再处理下一笔设备停用。
// 回调在数据库锁之外运行，所有锁都在写出 HTTP 响应之前释放。
func (s *Server) dispatch(c *Call, scope string, handle func(*Call) (any, error)) (any, error) {
	if c.adminWrite() {
		s.adminWrites.Lock()
		defer s.adminWrites.Unlock()
	} else if c.R.URL.Path == "/api/auth/login" {
		// 让批量登录在事务锁之外排队，避免多次口令哈希排在同一笔撤销之前。
		s.passwordLogins.Lock()
		defer s.passwordLogins.Unlock()
	}
	data, err := s.invoke(c, scope, handle)
	if err == nil {
		for _, f := range c.after {
			f()
		}
	}
	return data, err
}

func (s *Server) invoke(c *Call, scope string, handle func(*Call) (any, error)) (any, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	c.Now = s.Now().UnixMilli()
	var data any
	var rejected error
	err := s.DB.WithContext(c.R.Context()).Transaction(func(tx *gorm.DB) error {
		c.DB = tx
		if scope != "public" {
			bearer, ok := strings.CutPrefix(c.R.Header.Get("Authorization"), "Bearer ")
			if !ok || bearer == "" {
				return fail(401, "missing bearer")
			}
			var err error
			c.User, c.Client, err = s.authenticate(tx, bearer, c.Now)
			if err != nil {
				return err
			}
			if !permissions(scope, c.User, c.Client) {
				return fail(403, "forbidden")
			}
		}
		var err error
		data, err = handle(c)
		if f, ok := err.(recordedFailure); ok && scope == "public" {
			rejected = f.error
			return nil
		}
		if err != nil {
			return err
		}
		if c.adminWrite() {
			if c.auditErr != nil {
				return c.auditErr
			}
			if c.audit == nil {
				return errors.New("missing audit")
			}
			if err := tx.Create(c.audit).Error; err != nil {
				return err
			}
		}
		if c.changed {
			notify, err := s.Recheck(tx, c.Now)
			if err != nil {
				return err
			}
			// 禁用设备时先将撤销排入写队列，再关闭信令连接。
			if notify != nil {
				c.after = append([]func(){notify}, c.after...)
			}
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	if c.advanceRelay {
		s.nextRelay = (s.nextRelay + 1) % len(s.relayAddrs)
	}
	return data, rejected
}
func paging(c *Call) (int, int, error) {
	read := func(key string, fallback int) int {
		if !c.R.URL.Query().Has(key) {
			return fallback
		}
		n, err := strconv.Atoi(c.R.URL.Query().Get(key))
		if err != nil {
			return 0
		}
		return n
	}
	p, n := read("page", 1), read("pageSize", 20)
	if p < 1 || p > 1000000 || n < 1 || n > 100 {
		return 0, 0, fail(400, "invalid page")
	}
	return (p - 1) * n, n, nil
}
func list[T any](c *Call, q *gorm.DB) (any, error) {
	start, n, err := paging(c)
	if err != nil {
		return nil, err
	}
	var total int64
	if err = q.Count(&total).Error; err != nil {
		return nil, err
	}
	rows := []T{}
	if err = q.Order("id").Offset(start).Limit(n).Find(&rows).Error; err != nil {
		return nil, err
	}
	return map[string]any{"items": rows, "total": total}, nil
}
func paginate[T any](c *Call, rows []T) (any, error) {
	start, n, err := paging(c)
	if err != nil {
		return nil, err
	}
	if rows == nil {
		rows = []T{}
	}
	start = min(start, len(rows))
	return map[string]any{"items": rows[start:min(start+n, len(rows))], "total": len(rows)}, nil
}
