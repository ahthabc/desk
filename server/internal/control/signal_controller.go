package control

import (
	"context"
	"crypto/rand"
	"encoding/binary"
	"log"
	"net/http"
	"net/netip"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
	"desk/server/internal/relay"
	"desk/server/internal/ticket"
	"github.com/coder/websocket"
)

func validCandidates(addrs []string) bool {
	if len(addrs) > 32 {
		return false
	}
	for _, raw := range addrs {
		ap, err := netip.ParseAddrPort(raw)
		ip := ap.Addr().Unmap()
		if err != nil || ap.Port() == 0 || ap.Addr().Zone() != "" ||
			!(ip.IsGlobalUnicast() || ip.IsLoopback() || ip.IsLinkLocalUnicast()) {
			return false
		}
	}
	return true
}

// 只在持有 hub.mu 时调用。未知、重复或迟到的应答不能阻塞设备的事件与撤销。
func (p *devicePeer) respond(response *deskv1.ConnectResponse) {
	select {
	case p.controllers[response.SessionId] <- response:
	default:
	}
}

func rejection(id string, reason deskv1.Reason) *deskv1.SignalMessage {
	return &deskv1.SignalMessage{Body: &deskv1.SignalMessage_ConnectResponse{
		ConnectResponse: &deskv1.ConnectResponse{SessionId: id, Reason: reason},
	}}
}

func (s *Server) controllerSignal(lifetime context.Context, w http.ResponseWriter, r *http.Request) {
	ws, err := websocket.Accept(w, r, nil)
	if err != nil {
		return
	}
	defer ws.CloseNow()
	ws.SetReadLimit(64 << 10)
	authCtx, stop := context.WithTimeout(lifetime, 10*time.Second)
	defer stop()
	token := readSignal(authCtx, ws).GetControllerAuth().GetAccessToken()
	if token == "" {
		return
	}
	s.mu.Lock()
	user, client, err := s.authenticate(s.DB.WithContext(authCtx), token, s.Now().UnixMilli())
	s.mu.Unlock()
	if err != nil || client != "desktop" {
		return
	}

	msg := readSignal(authCtx, ws)
	stop()
	ctx, cancel := context.WithTimeout(lifetime, 30*time.Second)
	defer cancel()
	req := msg.GetConnectRequest()
	if req == nil {
		if relayReq := msg.GetRelayRequest(); relayReq != nil {
			writeSignal(ctx, ws, rejection(relayReq.SessionId, deskv1.Reason_REASON_NOT_AUTHORIZED))
		}
		return
	}
	claims, err := ticket.Verify(s.Signer.PublicKey(), req.Ticket)
	if err != nil || claims.KeyId != s.Signer.KeyID() || !lowerHex(claims.SessionId, 16) {
		writeSignal(ctx, ws, rejection("", deskv1.Reason_REASON_TICKET_INVALID))
		return
	}
	id := claims.SessionId
	if claims.UserId != user.ID {
		writeSignal(ctx, ws, rejection(id, deskv1.Reason_REASON_NOT_AUTHORIZED))
		return
	}
	if !validCandidates(req.Candidates) {
		writeSignal(ctx, ws, rejection(id, deskv1.Reason_REASON_CONNECT_FAILED))
		return
	}
	a := &controllerAttempt{token: token, ticket: claims, reply: make(chan *deskv1.ConnectResponse, 1)}
	if reason := s.forwardConnect(ctx, a, msg); reason != 0 {
		writeSignal(ctx, ws, rejection(id, reason))
		return
	}
	defer func() {
		s.hub.mu.Lock()
		delete(a.peer.controllers, id)
		s.hub.mu.Unlock()
	}()

	// 等待设备时也要及时发现主控断线。一个主控连接只发起一次连接，至多申请一次中继。
	in := make(chan *deskv1.SignalMessage, 1)
	go func() { in <- readSignal(ctx, ws) }()
	select {
	case <-ctx.Done():
		return
	case <-a.peer.ctx.Done():
		writeSignal(ctx, ws, rejection(id, deskv1.Reason_REASON_DEVICE_OFFLINE))
		return
	case early := <-in:
		if early != nil {
			writeSignal(ctx, ws, rejection(id, deskv1.Reason_REASON_NOT_AUTHORIZED))
		}
		return
	case response := <-a.reply:
		if !validCandidates(response.Candidates) || response.Accepted != (response.Reason == 0) {
			writeSignal(ctx, ws, rejection(id, deskv1.Reason_REASON_CONNECT_FAILED))
			return
		}
		if !writeSignal(ctx, ws, &deskv1.SignalMessage{Body: &deskv1.SignalMessage_ConnectResponse{ConnectResponse: response}}) || !response.Accepted {
			return
		}
	}
	request := <-in
	if request == nil {
		return
	}
	if request.GetRelayRequest().GetSessionId() != id {
		writeSignal(ctx, ws, rejection(id, deskv1.Reason_REASON_NOT_AUTHORIZED))
		return
	}
	result := s.forwardRelay(ctx, a)
	if writeSignal(ctx, ws, result) && result.GetRelayInfo() != nil {
		// 建连后由主控主动断开；额外帧或握手超时也结束协调。
		readSignal(ctx, ws)
	}
}

type controllerAttempt struct {
	token  string
	ticket *deskv1.SessionTicket
	peer   *devicePeer
	reply  chan *deskv1.ConnectResponse
}

// 调用方持有 Server.mu，整个复核到入队之间不会穿插管理写入或设备换线。
func (s *Server) controllerSession(ctx context.Context, a *controllerAttempt, now int64) (*Session, deskv1.Reason) {
	db := s.DB.WithContext(ctx)
	t := a.ticket
	u, client, err := s.authenticate(db, a.token, now)
	if err != nil || client != "desktop" || u.ID != t.UserId {
		return nil, deskv1.Reason_REASON_NOT_AUTHORIZED
	}
	var row Session
	if err := db.Take(&row, "id = ? AND user_id = ?", t.SessionId, u.ID).Error; err != nil ||
		row.ID != t.SessionId || row.UserID != t.UserId || row.Username != t.Username ||
		row.DeviceID != t.DeviceId || permissionCode(row.Permission) != t.Permission ||
		row.IssuedAtMS != t.IssuedAtMs || row.ReconnectOf != t.ReconnectOf || row.DesktopID != t.DesktopId ||
		row.SecureDesktop != t.SecureDesktop {
		return nil, deskv1.Reason_REASON_TICKET_INVALID
	}
	if row.Reason == "REVOKED" {
		return nil, deskv1.Reason_REASON_REVOKED
	}
	if a.peer == nil {
		if row.State != "issued" || now < t.IssuedAtMs-30000 || now > t.ExpiresAtMs+30000 {
			return nil, deskv1.Reason_REASON_TICKET_INVALID
		}
	} else if row.State == "reserved" {
		// 设备的失败事件可能迟到，不能等审计超时才拒绝中继。
		if now-row.ReservedAtMS > 30_000 {
			return nil, deskv1.Reason_REASON_TICKET_INVALID
		}
	} else if row.State != "issued" || now-t.IssuedAtMs > 120_000 {
		return nil, deskv1.Reason_REASON_TICKET_INVALID
	}
	if ok, err := sessionAllowed(db, &row); err != nil || !ok {
		return nil, deskv1.Reason_REASON_NOT_AUTHORIZED
	}
	return &row, 0
}

func (s *Server) forwardConnect(ctx context.Context, a *controllerAttempt, msg *deskv1.SignalMessage) deskv1.Reason {
	s.mu.Lock()
	defer s.mu.Unlock()
	row, reason := s.controllerSession(ctx, a, s.Now().UnixMilli())
	if reason != 0 {
		return reason
	}
	h := s.hub
	h.mu.Lock()
	defer h.mu.Unlock()
	p := h.peers[row.DeviceID]
	if !p.connectable() {
		return deskv1.Reason_REASON_DEVICE_OFFLINE
	}
	if !matchesDesktop(p.agent, row.DesktopID) {
		return deskv1.Reason_REASON_LOCAL_SESSION_CHANGED
	}
	if p.controllers[row.ID] != nil {
		return deskv1.Reason_REASON_TICKET_INVALID
	}
	msg.GetConnectRequest().RelayAddr = row.RelayAddr
	// 新连接排队失败时拒绝本次请求，避免将设备的已有会话挤下线。
	select {
	case p.out <- deviceDelivery{msg: msg}:
		if p.controllers == nil {
			p.controllers = make(map[string]chan *deskv1.ConnectResponse)
		}
		p.controllers[row.ID] = a.reply
		a.peer = p
		return 0
	default:
		return deskv1.Reason_REASON_CONNECT_FAILED
	}
}

func (s *Server) forwardRelay(ctx context.Context, a *controllerAttempt) *deskv1.SignalMessage {
	s.mu.Lock()
	defer s.mu.Unlock()
	now := s.Now().UnixMilli()
	row, reason := s.controllerSession(ctx, a, now)
	if reason != 0 {
		return rejection(a.ticket.SessionId, reason)
	}
	secret := s.relaySecrets[row.RelayAddr]
	if secret == "" {
		return rejection(row.ID, deskv1.Reason_REASON_CONNECT_FAILED)
	}
	h := s.hub
	h.mu.RLock()
	defer h.mu.RUnlock()
	p := h.peers[row.DeviceID]
	if p != a.peer || !p.connectable() {
		return rejection(row.ID, deskv1.Reason_REASON_DEVICE_OFFLINE)
	}
	var channel uint64
	for channel == 0 {
		var raw [8]byte
		rand.Read(raw[:])
		channel = binary.BigEndian.Uint64(raw[:])
	}
	expiry := now + 30000
	info := func(side byte) *deskv1.SignalMessage {
		return &deskv1.SignalMessage{Body: &deskv1.SignalMessage_RelayInfo{RelayInfo: &deskv1.RelayInfo{
			SessionId: row.ID, ChannelId: channel, Side: uint32(side), ExpiresAtMs: expiry,
			BindToken: relay.BindToken(secret, channel, side, expiry),
		}}}
	}
	select {
	case p.out <- deviceDelivery{msg: info(1)}:
		// The relay logs the same half of the number when the channel closes.
		log.Printf("中继通道 session=%.8s channel=%08x", row.ID, channel>>32)
		return info(0)
	default:
		return rejection(row.ID, deskv1.Reason_REASON_CONNECT_FAILED)
	}
}
