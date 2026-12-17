package control

import (
	"context"
	"crypto/ed25519"
	"encoding/hex"
	"errors"
	"log"
	"sync"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
	"google.golang.org/protobuf/proto"
	"gorm.io/gorm"
)

type deviceHub struct {
	// 换连接和撤销与正在处理的报告互斥。锁顺序为 dispatch、Server.mu、mu。
	// 查询在线状态只需 mu，持锁期间不做网络读写。
	dispatch sync.RWMutex
	mu       sync.RWMutex
	peers    map[string]*devicePeer
	interval time.Duration
}

type devicePeer struct {
	id      string
	ctx     context.Context
	cancel  context.CancelFunc
	out     chan deviceDelivery
	active  bool
	desktop bool
	agent   *deskv1.AgentStatus
	// 仅原始设备连接可答复同一会话的发起者。由 hub.mu 保护。
	controllers map[string]chan *deskv1.ConnectResponse
	// 禁用或删除时仍待补报的撤销会话，待 deviceChanged 复核数据库后才停止业务。
	finalIDs map[string]struct{}
	retiring bool
	// 正在等待设备应答的日志调阅，见 device_log.go。由 hub.mu 保护。
	log *logRead
}

// 一次权限变更对同一设备只占一个队列位置。线上仍按协议逐条发送 Revoke。
type deviceDelivery struct {
	msg     *deskv1.SignalMessage
	revokes []string
}

func newDeviceHub() *deviceHub {
	return &deviceHub{peers: make(map[string]*devicePeer), interval: 20 * time.Second}
}

// 已签名的待审批设备也在后台显示在线，但不向主控开放连接。
func (p *devicePeer) online() bool {
	return p != nil && !p.retiring && p.ctx.Err() == nil
}

func (p *devicePeer) connectable() bool {
	if !p.online() || !p.active {
		return false
	}
	// 自动登记设备每次重连都需明确允许。旧版入网设备没有这个字段。
	if p.agent == nil || p.agent.RemoteControlAllowed == nil {
		return !p.desktop
	}
	return p.agent.GetRemoteControlAllowed()
}

func (h *deviceHub) online(id string) bool {
	h.mu.RLock()
	defer h.mu.RUnlock()
	return h.peers[id].online()
}

func (h *deviceHub) connectable(id string) bool {
	h.mu.RLock()
	defer h.mu.RUnlock()
	return h.peers[id].connectable()
}

func (h *deviceHub) status(id string) *deskv1.AgentStatus {
	h.mu.RLock()
	defer h.mu.RUnlock()
	p := h.peers[id]
	if !p.online() {
		return nil
	}
	return proto.CloneOf(p.agent)
}

// 仅向仍在表中的连接入队，调用时持有 hub.mu。队列已满时断线，设备会重连补报。
func (p *devicePeer) enqueue(item deviceDelivery) {
	select {
	case p.out <- item:
	default:
		p.cancel()
	}
}

// 调用方移交本次撤销的编号切片，入队后不可再修改。
func (h *deviceHub) revokeBatch(deviceID string, sessionIDs []string, retiring bool) {
	// 已完成判定的 SessionVerdict 必须先入队，防止在 Revoke 后发送继续确认。
	h.dispatch.Lock()
	defer h.dispatch.Unlock()
	h.mu.Lock()
	defer h.mu.Unlock()
	if p := h.peers[deviceID]; p != nil && p.active && len(sessionIDs) != 0 {
		for _, id := range sessionIDs {
			if p.controllers[id] != nil {
				p.respond(&deskv1.ConnectResponse{SessionId: id, Reason: deskv1.Reason_REASON_REVOKED})
			}
		}
		if retiring {
			p.awaitFinalEvents(sessionIDs)
		}
		p.enqueue(deviceDelivery{revokes: sessionIDs})
	}
}

func (p *devicePeer) awaitFinalEvents(ids []string) {
	if p.finalIDs == nil {
		p.finalIDs = make(map[string]struct{}, len(ids))
	}
	for _, id := range ids {
		p.finalIDs[id] = struct{}{}
	}
}

func (s *Server) registerDevice(ctx context.Context, p *devicePeer, a *deskv1.DeviceAuth, nonce []byte) (bool, deskv1.AuthRejectReason) {
	h := s.hub
	h.dispatch.Lock()
	defer h.dispatch.Unlock()
	s.mu.Lock()
	defer s.mu.Unlock()

	var d Device
	db := s.DB.WithContext(ctx)
	err := db.Take(&d, "id = ?", a.DeviceId).Error
	switch {
	case errors.Is(err, gorm.ErrRecordNotFound), err == nil && d.ID != a.DeviceId:
		return false, deskv1.AuthRejectReason_AUTH_REJECT_REASON_UNKNOWN_DEVICE
	case err != nil:
		// 数据库故障不能误告设备已被删除。
		return false, deskv1.AuthRejectReason_AUTH_REJECT_REASON_UNSPECIFIED
	}
	key, err := hex.DecodeString(d.PublicKey)
	if err != nil || len(key) != ed25519.PublicKeySize || !ed25519.Verify(key, append([]byte("desk-signal-v1"), nonce...), a.Signature) {
		return false, deskv1.AuthRejectReason_AUTH_REJECT_REASON_BAD_SIGNATURE
	}
	if d.State != "active" && d.State != "pending" {
		return false, deskv1.AuthRejectReason_AUTH_REJECT_REASON_DISABLED
	}

	// 在签票共用的锁内先确定启动基准，再发布在线状态。AuthOk 必须排在所有推送之前。
	now := s.Now().UnixMilli()
	state := deskv1.DeviceState_DEVICE_STATE_PENDING
	p.id, p.active, p.desktop = d.ID, d.State == "active", d.Method == "desktop"
	if p.active {
		state = deskv1.DeviceState_DEVICE_STATE_ACTIVE
	}
	if err := db.Model(&d).Update("last_online_ms", now).Error; err != nil {
		return false, deskv1.AuthRejectReason_AUTH_REJECT_REASON_UNSPECIFIED
	}
	ok := &deskv1.SignalMessage{Body: &deskv1.SignalMessage_AuthOk{
		AuthOk: &deskv1.AuthOk{ServerTimeMs: now, DeviceState: state},
	}}
	p.out <- deviceDelivery{msg: ok}
	h.mu.Lock()
	defer h.mu.Unlock()
	if old := h.peers[d.ID]; old != nil {
		old.cancel()
	}
	h.peers[d.ID] = p
	return true, deskv1.AuthRejectReason_AUTH_REJECT_REASON_UNSPECIFIED
}

func (s *Server) disconnectDevice(p *devicePeer) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.removeDevice(p, false)
}

// 调用时持有 Server.mu。旧连接的清理不得清空新连接，也不能改写其上线时间。
func (s *Server) removeDevice(p *devicePeer, allowFinalEvents bool) {
	if allowFinalEvents && p.active {
		// 强断或策略变更后紧接着停用，此前已撤销的会话不会再进入这次重判。
		// 只补入最近五秒仍缺实际结束事件的编号。查询失败时保留本批编号。
		const terminalEvents = 1<<deskv1.SessionEventType_SESSION_EVENT_TYPE_ENDED | 1<<deskv1.SessionEventType_SESSION_EVENT_TYPE_FAILED
		var ids []string
		err := s.DB.Model(&Session{}).
			Where("device_id = ? AND reason = ? AND revoked_at_ms >= ?", p.id, "REVOKED", s.Now().UnixMilli()-5000).
			Where("ended_at_ms = 0 AND (seen_events & ?) = 0", terminalEvents).
			Pluck("id", &ids).Error
		if err != nil {
			log.Printf("查询设备 %s 待补报会话失败: %v", p.id, err)
		} else {
			p.awaitFinalEvents(ids)
		}
	}
	h := s.hub
	h.mu.Lock()
	if h.peers[p.id] != p {
		h.mu.Unlock()
		return
	}
	wasOnline := !p.retiring
	p.active = false
	if allowFinalEvents && len(p.finalIDs) > 0 {
		// 已禁用和已删除的设备不能重新认证，短暂保留原连接以收取实际结束时间。
		p.retiring = true
		time.AfterFunc(2*time.Second, p.cancel)
	} else {
		delete(h.peers, p.id)
		close(p.out) // 写协程先发完已入队的 Revoke 或 Ack，再断开。
	}
	h.mu.Unlock()
	if wasOnline {
		if err := s.DB.Model(&Device{}).Where("id = ?", p.id).Update("last_online_ms", s.Now().UnixMilli()).Error; err != nil {
			log.Printf("更新设备 %s 下线时间失败: %v", p.id, err)
		}
	}
}

// HTTP 事务已提交。回调可能晚于另一次管理员操作，按当前设备记录复核。
func (s *Server) deviceChanged(deviceID, state string) {
	h := s.hub
	h.dispatch.Lock()
	defer h.dispatch.Unlock()
	s.mu.Lock()
	defer s.mu.Unlock()
	h.mu.RLock()
	p := h.peers[deviceID]
	h.mu.RUnlock()
	if p == nil || p.retiring {
		return
	}
	var d Device
	err := s.DB.Take(&d, "id = ?", deviceID).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		if state == "deleted" {
			s.removeDevice(p, true)
		}
		return
	}
	if err != nil {
		p.cancel()
		return
	}
	if d.State != state {
		if d.State == "active" {
			p.finalIDs = nil
		}
		return
	}
	if state == "disabled" {
		s.removeDevice(p, true)
	} else if state == "active" && !p.active {
		h.mu.Lock()
		p.active = true
		approved := &deskv1.SignalMessage{Body: &deskv1.SignalMessage_DeviceApproved{DeviceApproved: &deskv1.DeviceApproved{}}}
		p.enqueue(deviceDelivery{msg: approved})
		h.mu.Unlock()
	}
}
