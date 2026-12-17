package relay

import (
	"bytes"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"net"
	"net/netip"
	"syscall"
	"testing"
	"time"
)

func TestBindToken(t *testing.T) {
	// OpenSSL HMAC-SHA256 over 0102030405060708 01 0000018bcfe56800.
	want := "9cff85de147d0b598cdb0725eee10ed2bdff11f34e02ff173ea8ef09a66a4fa6"
	got := BindToken("only-for-tests", 0x0102030405060708, 1, 1700000000000)
	if hex.EncodeToString(got) != want {
		t.Fatalf("unexpected token %x", got)
	}
}

const testSecret = "udp test secret"

func bind(id uint64, side byte, expiry time.Time) []byte {
	ms := expiry.UnixMilli()
	p := binary.BigEndian.AppendUint64([]byte{3}, id)
	p = binary.BigEndian.AppendUint64(append(p, side), uint64(ms))
	return append(p, BindToken(testSecret, id, side, ms)...)
}

func TestServeUDP(t *testing.T) {
	for _, ip := range []string{"127.0.0.1", "::1"} {
		t.Run(ip, func(t *testing.T) {
			server, err := net.ListenUDP("udp", &net.UDPAddr{IP: net.ParseIP(ip)})
			if err != nil {
				if ip == "::1" && errors.Is(err, syscall.EAFNOSUPPORT) {
					t.Skip("IPv6 unavailable")
				}
				t.Fatal(err)
			}
			done := make(chan error, 1)
			go func() { done <- Serve(server, testSecret) }()
			t.Cleanup(func() {
				server.Close()
				select {
				case err := <-done:
					if !errors.Is(err, net.ErrClosed) {
						t.Errorf("serve exit: %v", err)
					}
				case <-time.After(2 * time.Second):
					t.Error("Serve still running after close")
				}
			})
			dial := func() *net.UDPConn {
				t.Helper()
				c, err := net.DialUDP("udp", nil, server.LocalAddr().(*net.UDPAddr))
				if err != nil {
					t.Fatal(err)
				}
				t.Cleanup(func() { c.Close() })
				return c
			}
			send := func(from, to *net.UDPConn, packet, want []byte) {
				t.Helper()
				if _, err := from.Write(packet); err != nil {
					t.Fatal(err)
				}
				if err := to.SetReadDeadline(time.Now().Add(2 * time.Second)); err != nil {
					t.Fatal(err)
				}
				buf := make([]byte, 2048)
				n, err := to.Read(buf)
				if err != nil || !bytes.Equal(buf[:n], want) {
					t.Fatalf("got %x, %v; want %x", buf[:n], err, want)
				}
			}
			a, b := dial(), dial()
			addr := a.LocalAddr().(*net.UDPAddr)
			echo := append([]byte{2, 1, 2, 3, 4, 5, 6, 7, 8}, netip.MustParseAddr(ip).AsSlice()...)
			send(a, a, []byte{1, 1, 2, 3, 4, 5, 6, 7, 8}, binary.BigEndian.AppendUint16(echo, uint16(addr.Port)))
			expiry := time.Now().Add(time.Minute)
			wantAck := []byte{4, 1, 2, 3, 4, 5, 6, 7, 8}
			send(a, a, bind(0x0102030405060708, 0, expiry), wantAck)
			send(a, a, bind(0x0102030405060708, 0, expiry), wantAck)
			send(b, b, bind(0x0102030405060708, 1, expiry), wantAck)
			data := []byte{5, 1, 2, 3, 4, 5, 6, 7, 8, 0x40, 0xaa}
			send(a, b, data, data)
			data[9] = 0xc0
			send(b, a, data, data)
		})
	}
}

func TestInvalidPacketsDoNotClaimBindings(t *testing.T) {
	r := newRouter(testSecret)
	now := time.Unix(1700000000, 0)
	future := now.Add(time.Second)
	src := netip.MustParseAddrPort("127.0.0.1:1234")
	good := bind(1, 0, future)
	badMAC := bytes.Clone(good)
	badMAC[49] ^= 1
	changedSide := bytes.Clone(good)
	changedSide[9] ^= 1
	for _, p := range [][]byte{
		nil, {1}, {2}, {4}, {5}, {0xc0}, make([]byte, 50),
		{1, 0, 0, 0, 0, 0, 0, 0, 0, 0}, good[:49], append(bytes.Clone(good), 0),
		badMAC, changedSide, bind(0, 0, future), bind(1, 2, future), bind(1, 0, now), bind(1, 0, now.Add(-time.Second)),
	} {
		if out, _ := r.handle(p, src, now); out != nil {
			t.Errorf("invalid packet %x received a response", p)
		}
	}
	if out, _ := r.handle(good, netip.MustParseAddrPort("127.0.0.1:1235"), now); out == nil {
		t.Fatal("invalid bind claimed the address")
	}
}

func TestForwardingRequiresTwoDistinctBoundAddresses(t *testing.T) {
	r := newRouter(testSecret)
	now := time.Unix(1700000000, 0)
	future := now.Add(time.Second)
	a := netip.MustParseAddrPort("127.0.0.1:1234")
	b := netip.MustParseAddrPort("[::1]:1234")
	other := netip.MustParseAddrPort("127.0.0.1:1235")
	data := []byte{5, 0, 0, 0, 0, 0, 0, 0, 1, 0x40}
	drop := func(p []byte, from netip.AddrPort) {
		t.Helper()
		if out, _ := r.handle(p, from, now); out != nil {
			t.Fatalf("accepted packet %x from %v", p, from)
		}
	}
	drop(data, a)
	r.handle(bind(1, 0, future), a, now)
	drop(data, a)
	drop(bind(1, 1, future), a)
	r.handle(bind(1, 1, future), b, now)
	drop(bind(1, 0, future), other)
	drop(data, other)
	drop(data[:9], a)
	drop([]byte{5, 0, 0, 0, 0, 0, 0, 0, 1, 0x3f}, a)
	drop([]byte{5, 0, 0, 0, 0, 0, 0, 0, 2, 0x40}, a)
	if out, dst := r.handle(data, b, now.Add(time.Second)); dst != a || !bytes.Equal(out, data) {
		t.Fatal("valid binding lost after attempted takeover or token expiry")
	}
}

func TestChannelIdleTimeout(t *testing.T) {
	r := newRouter(testSecret)
	now := time.Unix(1700000000, 0)
	a := netip.MustParseAddrPort("127.0.0.1:1234")
	b := netip.MustParseAddrPort("127.0.0.1:1235")
	other := netip.MustParseAddrPort("127.0.0.1:1236")
	r.handle(bind(1, 0, now.Add(time.Second)), a, now)
	r.handle(bind(1, 1, now.Add(time.Second)), b, now)
	r.handle(bind(2, 0, now.Add(time.Second)), a, now)
	data := []byte{5, 0, 0, 0, 0, 0, 0, 0, 1, 0x40}
	r.handle(data, a, now.Add(time.Second))
	r.sweep(now.Add(time.Minute))
	if len(r.channels) != 1 {
		t.Fatal("sweep did not keep only the active channel")
	}
	r.handle(data, other, now.Add(time.Minute))
	if out, _ := r.handle(data, a, now.Add(61*time.Second)); out != nil {
		t.Fatal("forwarded on expired channel between sweeps")
	}
	r.sweep(now.Add(61 * time.Second))
	if len(r.channels) != 0 {
		t.Fatal("unbound traffic kept idle channel alive")
	}
}

// A channel that stops carrying packets leaves no other trace on the server.
// Its closing line says who sent what, and whether a peer's address moved.
func TestClosedChannelReportsWhatItCarried(t *testing.T) {
	r := newRouter(testSecret)
	var lines []string
	r.report = func(line string) { lines = append(lines, line) }
	now := time.UnixMilli(1700000000000)
	future := now.Add(time.Second)
	a := netip.MustParseAddrPort("192.0.2.1:1000")
	b := netip.MustParseAddrPort("198.51.100.2:2000")
	data := binary.BigEndian.AppendUint64([]byte{5}, 0x0102030405060708)
	data = append(data, 0x40, 9)

	r.handle(bind(0x0102030405060708, 0, future), a, now)
	// The other side has not bound yet.
	r.handle(data, a, now)
	r.handle(bind(0x0102030405060708, 1, future), b, now)
	for range 3 {
		r.handle(data, a, now)
	}
	r.handle(data, b, now)
	// The same host from another port: a NAT that changed its mapping.
	r.handle(data, netip.MustParseAddrPort("198.51.100.2:2001"), now)
	r.handle(bind(0x0102030405060708, 1, future), netip.MustParseAddrPort("198.51.100.2:2001"), now)
	// An address neither side bound from.
	r.handle(data, netip.MustParseAddrPort("203.0.113.3:3000"), now)
	if len(lines) != 0 {
		t.Fatalf("reported a live channel: %q", lines)
	}

	r.sweep(now.Add(2 * time.Second))
	if len(lines) != 0 {
		t.Fatalf("reported a live channel: %q", lines)
	}
	r.sweep(now.Add(time.Minute))
	want := "relay channel=01020304 open_ms=0 forwarded=3/1 early=1/0 moved=1 rebind=1 stray=1"
	if len(lines) != 1 || lines[0] != want {
		t.Fatalf("got %q, want %q", lines, want)
	}
}
