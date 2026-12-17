// Package relay provides UDP address discovery and opaque QUIC forwarding.
package relay

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/binary"
	"errors"
	"fmt"
	"log"
	"net"
	"net/netip"
	"os"
	"time"
)

// BindToken authenticates the 17 bytes after the bind packet's type byte.
func BindToken(secret string, channel uint64, side byte, expiresMS int64) []byte {
	var fields [17]byte
	binary.BigEndian.PutUint64(fields[:8], channel)
	fields[8] = side
	binary.BigEndian.PutUint64(fields[9:], uint64(expiresMS))
	mac := hmac.New(sha256.New, []byte(secret))
	mac.Write(fields[:])
	return mac.Sum(nil)
}

const (
	echoRequest = 0x01
	echoReply   = 0x02
	bindRequest = 0x03
	bindAck     = 0x04
	dataPacket  = 0x05
	idleTimeout = 60 * time.Second
)

type channel struct {
	peers [2]netip.AddrPort
	last  time.Time

	// Counts only, for the one line a closed channel leaves behind.
	opened    time.Time
	forwarded [2]uint64 // packets of each side that reached the other
	early     [2]uint64 // packets of each side before the other had bound
	moved     uint64    // data from a bound host on a port it did not bind from
	rebind    uint64    // binds refused because that side is bound elsewhere
	stray     uint64    // data from any other address
}

type router struct {
	secret   string
	channels map[uint64]*channel
	report   func(string)
}

func newRouter(secret string) *router {
	return &router{secret: secret, channels: make(map[uint64]*channel), report: func(string) {}}
}

// summary names no address. The first half of the random channel number is
// enough to find the session the control service logged it for.
func (c *channel) summary(id uint64) string {
	return fmt.Sprintf(
		"relay channel=%08x open_ms=%d forwarded=%d/%d early=%d/%d moved=%d rebind=%d stray=%d",
		id>>32, c.last.Sub(c.opened).Milliseconds(),
		c.forwarded[0], c.forwarded[1], c.early[0], c.early[1], c.moved, c.rebind, c.stray,
	)
}

func (r *router) sweep(now time.Time) {
	for id, c := range r.channels {
		if now.Sub(c.last) >= idleTimeout {
			r.report(c.summary(id))
			delete(r.channels, id)
		}
	}
}

// handle reuses the input buffer. Only an authenticated bind can allocate state.
func (r *router) handle(p []byte, from netip.AddrPort, now time.Time) ([]byte, netip.AddrPort) {
	if len(p) < 9 {
		return nil, netip.AddrPort{}
	}
	id := binary.BigEndian.Uint64(p[1:9])
	switch p[0] {
	case echoRequest:
		if len(p) == 9 {
			p[0] = echoReply
			p = append(p, from.Addr().Unmap().AsSlice()...)
			return binary.BigEndian.AppendUint16(p, from.Port()), from
		}
	case bindRequest:
		if len(p) != 50 || id == 0 || p[9] > 1 {
			break
		}
		side := p[9]
		expiry := int64(binary.BigEndian.Uint64(p[10:18]))
		if expiry <= now.UnixMilli() || !hmac.Equal(p[18:], BindToken(r.secret, id, side, expiry)) {
			break
		}
		c := r.channels[id]
		if c == nil || now.Sub(c.last) >= idleTimeout {
			if c != nil {
				r.report(c.summary(id))
			}
			c = &channel{opened: now}
			r.channels[id] = c
		}
		// Allow a lost ACK to be retried, but never move a live binding.
		if peer := c.peers[side]; (peer.IsValid() && peer != from) || c.peers[1-side] == from {
			c.rebind++
			break
		}
		c.peers[side] = from
		c.last = now
		p[0] = bindAck
		return p[:9], from
	case dataPacket:
		if len(p) < 10 || p[9] < 0x40 {
			break
		}
		c := r.channels[id]
		if c == nil || now.Sub(c.last) >= idleTimeout {
			break
		}
		for i, peer := range c.peers {
			if peer != from {
				continue
			}
			if !c.peers[1-i].IsValid() {
				c.early[i]++
				return nil, netip.AddrPort{}
			}
			c.forwarded[i]++
			c.last = now
			return p, c.peers[1-i]
		}
		if c.peers[0].Addr() == from.Addr() || c.peers[1].Addr() == from.Addr() {
			c.moved++
		} else {
			c.stray++
		}
	}
	return nil, netip.AddrPort{}
}

// Serve runs until conn is closed or a read fails. The reader owns the routing
// table and wakes up even on a quiet socket to reclaim unused channels.
func Serve(conn *net.UDPConn, secret string) error {
	r := newRouter(secret)
	r.report = func(line string) { log.Print(line) }
	var buf [65536]byte
	var nextSweep time.Time
	for {
		now := time.Now()
		if !now.Before(nextSweep) {
			r.sweep(now)
			nextSweep = now.Add(time.Second)
			if err := conn.SetReadDeadline(nextSweep); err != nil {
				return err
			}
		}
		n, from, err := conn.ReadFromUDPAddrPort(buf[:])
		if errors.Is(err, os.ErrDeadlineExceeded) {
			continue
		}
		if err != nil {
			return err
		}
		if out, to := r.handle(buf[:n], from, time.Now()); out != nil {
			// A failed delivery to one peer must not interrupt other sessions.
			_, _ = conn.WriteToUDPAddrPort(out, to)
		}
	}
}
