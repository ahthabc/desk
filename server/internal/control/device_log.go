package control

import (
	"context"
	"io"
	"math/rand/v2"
	"net/http"
	"strings"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
)

// 调阅被控端系统服务的日志，即被控机上 `desk-agent log` 读的那一份。
// 有人调阅时才向在线设备要最近的日志行，直接转给请求者：服务端不保存内容，
// 也不写进自身日志，只在操作日志里记下谁调阅了哪台设备。

// 被控端最多发这么多行，服务端只留最后这些。
const logLines = 200

// logRead 是一次等待设备应答的调阅。同一设备同时只有一次，由 hub.mu 保护。
type logRead struct {
	id uint64
	ch chan []string
}

func (s *Server) logRoutes(r *http.ServeMux) {
	// 后台：管理员、超级管理员和审计员可调阅任意设备。
	s.logRoute(r, "POST /api/admin/devices/{id}/log", "staff")
	// 主控：仅对该设备有完全控制权限的账号。
	s.logRoute(r, "POST /api/client/devices/{id}/log", "login")
}

// 鉴权和操作日志在事务里完成，等待设备应答在事务和所有服务端锁之外。
func (s *Server) logRoute(m *http.ServeMux, pattern, scope string) {
	m.HandleFunc(pattern, func(w http.ResponseWriter, r *http.Request) {
		if _, err := io.Copy(io.Discard, http.MaxBytesReader(w, r.Body, 64<<10)); err != nil {
			respond(w, nil, fail(413, "request too large"))
			return
		}
		c := &Call{R: r, W: w, S: s}
		if _, err := s.dispatch(c, scope, admitLogRead); err != nil {
			respond(w, nil, err)
			return
		}
		lines, err := s.hub.readLog(r.Context(), r.PathValue("id"), s.LogWait)
		if err != nil {
			respond(w, nil, err)
			return
		}
		respond(w, map[string]any{"lines": lines}, nil)
	})
}

func admitLogRead(c *Call) (any, error) {
	id := c.R.PathValue("id")
	if strings.HasPrefix(c.R.URL.Path, "/api/admin/") {
		var d Device
		if err := c.DB.Take(&d, "id = ?", id).Error; err != nil {
			return nil, found(err)
		}
	} else {
		level, err := Authorize(c.DB, c.User.ID, id)
		if err != nil {
			return nil, err
		}
		if level != deskv1.Permission_PERMISSION_CONTROL {
			return nil, fail(403, "需要该设备的完全控制权限")
		}
	}
	// 调不到的请求不进操作日志。之后设备才离线的，由 readLog 回答。
	if err := c.S.hub.logReady(id); err != nil {
		return nil, err
	}
	c.Audit("device.log.read", id, nil, nil)
	if c.adminWrite() {
		return nil, nil // 后台写入由 invoke 统一落操作日志。
	}
	if c.auditErr != nil {
		return nil, c.auditErr
	}
	return nil, c.DB.Create(c.audit).Error
}

// 调用时持有 hub.mu。待审批的设备尚未获准提供任何服务。
func (p *devicePeer) logReady() error {
	if !p.online() || !p.active {
		return fail(409, "设备不在线")
	}
	// 旧版被控端收到不认识的消息会断开信令，绝不向它发送。
	if !p.agent.GetSupportsServiceLog() {
		return fail(409, "被控端版本不支持调阅日志")
	}
	return nil
}

func (h *deviceHub) logReady(id string) error {
	h.mu.RLock()
	defer h.mu.RUnlock()
	return h.peers[id].logReady()
}

func (h *deviceHub) readLog(ctx context.Context, id string, wait time.Duration) ([]string, error) {
	h.mu.Lock()
	p := h.peers[id]
	if err := p.logReady(); err != nil {
		h.mu.Unlock()
		return nil, err
	}
	if p.log != nil {
		h.mu.Unlock()
		return nil, fail(429, "该设备正在调阅日志，请稍后再试")
	}
	read := &logRead{id: rand.Uint64(), ch: make(chan []string, 1)}
	p.log = read
	p.enqueue(deviceDelivery{msg: &deskv1.SignalMessage{Body: &deskv1.SignalMessage_LogRequest{
		LogRequest: &deskv1.LogRequest{RequestId: read.id},
	}}})
	h.mu.Unlock()
	defer func() {
		h.mu.Lock()
		if p.log == read {
			p.log = nil
		}
		h.mu.Unlock()
	}()
	timer := time.NewTimer(wait)
	defer timer.Stop()
	select {
	case lines := <-read.ch:
		return lines, nil
	case <-timer.C:
		return nil, fail(504, "设备未在限定时间内应答")
	case <-p.ctx.Done():
		return nil, fail(409, "设备不在线")
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

// 调用时持有 hub.mu。只有正在等待的那一次调阅收得到应答，迟到的和没人要的都丢弃。
func (p *devicePeer) logAnswered(answer *deskv1.LogResponse) {
	if p.log == nil || p.log.id != answer.GetRequestId() {
		return
	}
	lines := answer.GetLines()
	if len(lines) > logLines {
		lines = lines[len(lines)-logLines:]
	}
	if lines == nil {
		lines = []string{}
	}
	select {
	case p.log.ch <- lines:
	default:
	}
}
