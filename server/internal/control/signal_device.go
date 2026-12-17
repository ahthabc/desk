package control

import (
	"context"
	"crypto/rand"
	"errors"
	"log"
	"net/http"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
	"github.com/coder/websocket"
	"google.golang.org/protobuf/proto"
)

func readSignal(ctx context.Context, ws *websocket.Conn) *deskv1.SignalMessage {
	kind, data, err := ws.Read(ctx)
	if err != nil || kind != websocket.MessageBinary {
		return nil
	}
	var m deskv1.SignalMessage
	if err := (proto.UnmarshalOptions{DiscardUnknown: true}).Unmarshal(data, &m); err != nil {
		return nil
	}
	return &m
}

func writeSignal(ctx context.Context, ws *websocket.Conn, msg *deskv1.SignalMessage) bool {
	raw, err := proto.Marshal(msg)
	if err != nil {
		return false
	}
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	return ws.Write(ctx, websocket.MessageBinary, raw) == nil
}

func (s *Server) deviceSignal(lifetime context.Context, w http.ResponseWriter, r *http.Request) {
	ws, err := websocket.Accept(w, r, nil)
	if err != nil {
		return
	}
	defer ws.CloseNow()
	ws.SetReadLimit(64 << 10)
	ctx, cancel := context.WithCancel(lifetime)
	defer cancel()
	p := &devicePeer{ctx: ctx, cancel: cancel, out: make(chan deviceDelivery, 32)}
	if !s.authenticateDevice(ws, p) {
		return
	}
	defer s.disconnectDevice(p)
	in := make(chan *deskv1.SignalMessage, 16)
	go p.readSignals(ws, in)
	go p.writeSignals(ws)
	go p.heartbeat(ws, s.hub.interval)
	for {
		select {
		case <-ctx.Done():
			return
		case msg := <-in:
			if !s.handleDeviceMessage(p, msg) {
				cancel()
				return
			}
		}
	}
}

func (s *Server) authenticateDevice(ws *websocket.Conn, p *devicePeer) bool {
	ctx, cancel := context.WithTimeout(p.ctx, 10*time.Second)
	defer cancel()
	nonce := make([]byte, 32)
	rand.Read(nonce)
	if !writeSignal(ctx, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_Challenge{
		Challenge: &deskv1.Challenge{Nonce: nonce, ServerTimeMs: s.Now().UnixMilli()},
	}}) {
		return false
	}
	// 每条连接只读一次认证消息。拒绝后必须重新连接，获取新的 nonce。
	auth := readSignal(ctx, ws).GetDeviceAuth()
	if auth == nil {
		return false
	}
	ok, reason := s.registerDevice(ctx, p, auth, nonce)
	if !ok && reason != deskv1.AuthRejectReason_AUTH_REJECT_REASON_UNSPECIFIED {
		writeSignal(ctx, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_AuthRejected{
			AuthRejected: &deskv1.AuthRejected{Reason: reason},
		}})
	}
	return ok
}

// WebSocket 的控制帧由 Read 处理。平时独立于事务接收 pong；集中补报填满队列时
// 暂停读取，让发送端减速。断开连接会唤醒等候中的读取协程。
func (p *devicePeer) readSignals(ws *websocket.Conn, in chan<- *deskv1.SignalMessage) {
	defer p.cancel()
	for {
		msg := readSignal(p.ctx, ws)
		if msg == nil {
			return
		}
		select {
		case in <- msg:
		case <-p.ctx.Done():
			return
		}
	}
}

func (p *devicePeer) heartbeat(ws *websocket.Conn, interval time.Duration) {
	defer p.cancel()
	ticker := time.NewTicker(interval)
	defer ticker.Stop()
	expires := time.Now().Add(3 * interval)
	for {
		select {
		case <-p.ctx.Done():
			return
		case <-ticker.C:
			next := time.Now().Add(interval)
			if expires.Before(next) {
				next = expires
			}
			ctx, cancel := context.WithDeadline(p.ctx, next)
			err := ws.Ping(ctx)
			cancel()
			if err == nil {
				expires = time.Now().Add(3 * interval)
			} else if !errors.Is(err, context.DeadlineExceeded) || !time.Now().Before(expires) {
				return
			}
		}
	}
}

func (p *devicePeer) writeSignals(ws *websocket.Conn) {
	defer p.cancel()
	for {
		select {
		case <-p.ctx.Done():
			return
		case item, ok := <-p.out:
			if !ok || item.msg != nil && !writeSignal(p.ctx, ws, item.msg) {
				return
			}
			for _, id := range item.revokes {
				msg := &deskv1.SignalMessage{Body: &deskv1.SignalMessage_Revoke{
					Revoke: &deskv1.Revoke{SessionId: id, Reason: deskv1.Reason_REASON_REVOKED},
				}}
				if !writeSignal(p.ctx, ws, msg) {
					return
				}
			}
		}
	}
}

func (s *Server) handleDeviceMessage(p *devicePeer, msg *deskv1.SignalMessage) bool {
	h := s.hub
	h.dispatch.RLock()
	defer h.dispatch.RUnlock()
	h.mu.Lock()
	if h.peers[p.id] != p || p.ctx.Err() != nil {
		h.mu.Unlock()
		return true // 已移除的连接仅等待写协程发完队列。
	}
	if status := msg.GetAgentStatus(); status != nil && !p.retiring {
		p.agent = status
		h.mu.Unlock()
		return true
	}
	if answer := msg.GetLogResponse(); answer != nil {
		p.logAnswered(answer)
		h.mu.Unlock()
		return true
	}
	if response := msg.GetConnectResponse(); response != nil && p.active {
		p.respond(response)
		h.mu.Unlock()
		return true
	}
	h.mu.Unlock()

	if p.retiring {
		// 授权已终止，仅允许补齐已撤销会话的审计事实，包括迟到的预留和建立事件。
		if _, ok := p.finalIDs[msg.GetSessionEvent().GetSessionId()]; !ok {
			return true
		}
	}
	var reply deskv1.SignalMessage
	switch body := msg.Body.(type) {
	case *deskv1.SignalMessage_SessionEvent:
		if !p.active && !p.retiring {
			return false
		}
		e := body.SessionEvent
		ack := &deskv1.SessionEventAck{SessionId: e.GetSessionId(), Type: e.GetType()}
		switch err := s.recordEvent(p.id, e); {
		case errors.Is(err, errSessionEvent):
			ack.RejectReason = deskv1.SessionEventRejectReason_SESSION_EVENT_REJECT_REASON_INVALID_EVENT
		case errors.Is(err, errUnknownSession):
			ack.RejectReason = deskv1.SessionEventRejectReason_SESSION_EVENT_REJECT_REASON_UNKNOWN_SESSION
		case err != nil:
			return false // 数据库故障不确认，设备重连后补报。
		}
		if ack.RejectReason != 0 {
			log.Printf("拒绝会话事件 device=%s session=%.32q type=%d reason=%s", p.id, ack.SessionId, ack.Type, ack.RejectReason)
		}
		reply.Body = &deskv1.SignalMessage_SessionEventAck{SessionEventAck: ack}
	case *deskv1.SignalMessage_SessionReport:
		if !p.active && len(body.SessionReport.Sessions) > 0 {
			return false
		}
		verdict, err := s.sessionReport(p.id, body.SessionReport)
		if err != nil {
			return false
		}
		reply.Body = &deskv1.SignalMessage_SessionVerdict{SessionVerdict: verdict}
	default:
		return false
	}
	h.mu.RLock()
	p.enqueue(deviceDelivery{msg: &reply})
	h.mu.RUnlock()
	if ack := reply.GetSessionEventAck(); ack != nil && ack.RejectReason == 0 &&
		(ack.Type == deskv1.SessionEventType_SESSION_EVENT_TYPE_ENDED || ack.Type == deskv1.SessionEventType_SESSION_EVENT_TYPE_FAILED) {
		delete(p.finalIDs, ack.SessionId)
		if p.retiring && len(p.finalIDs) == 0 {
			s.disconnectDevice(p)
		}
	}
	return true
}
