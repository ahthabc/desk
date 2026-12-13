package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"strings"
	"time"
)

// 仅转发被控端的 TLS 字节流。主控端、管理 API、UDP 直连均不经过此监听器。
type signalProxy struct {
	net.Listener
	cut, restore chan struct{}
}

func newSignalProxy(ctx context.Context, origin string) (*signalProxy, error) {
	listener, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		return nil, err
	}
	p := &signalProxy{listener, make(chan struct{}), make(chan struct{})}
	go func() {
		for first := true; ; first = false {
			device, err := p.Accept()
			if err != nil {
				return
			}
			if !first {
				select {
				case <-p.restore:
				default:
					device.Close()
					continue
				}
			}
			server, err := (&net.Dialer{}).DialContext(ctx, "tcp4", strings.TrimPrefix(origin, "https://"))
			if err != nil {
				device.Close()
				return
			}
			go forward(server, device)
			go forward(device, server)
			if !first {
				return
			}
			select {
			case <-p.cut:
				device.Close()
			case <-ctx.Done():
				device.Close()
				return
			}
		}
	}()
	return p, nil
}

func forward(dst, src net.Conn) {
	defer dst.Close()
	defer src.Close()
	io.Copy(dst, src)
}

func (p *peer) expect(marker string) error {
	if !p.out.Scan() || p.out.Text() != marker {
		return fmt.Errorf("missing %s", marker)
	}
	return nil
}

func (s scenario) offlineRevoke(agent, controller *peer, disable func() error) error {
	if err := controller.expect("FIRST_FRAME"); err != nil {
		return err
	}
	if err := agent.expect("ESTABLISHED"); err != nil {
		return err
	}
	close(s.proxy.cut)
	if err := agent.expect("OFFLINE"); err != nil {
		return err
	}
	start := time.Now()
	if err := disable(); err != nil {
		return err
	}
	if err := json.NewEncoder(controller.in).Encode(map[string]string{"status": "disabled"}); err != nil {
		return err
	}
	controller.in.Close()
	if err := controller.expect("DIRECT_ACTIVE"); err != nil {
		return err
	}
	if s.mode == "offline-recover" {
		close(s.proxy.restore)
		if err := agent.expect("REAUTHENTICATED"); err != nil {
			return err
		}
		start = time.Now()
	}
	if err := controller.expect("SESSION_ENDED"); err != nil {
		return err
	}
	elapsed := time.Since(start)
	fmt.Printf("%s: controller received SessionEnd after %s\n", s.mode, elapsed)
	if s.mode == "offline-timeout" {
		// 直到主控端确认授权超时后才允许重连，核对补报的真实结束时刻。
		close(s.proxy.restore)
		return agent.expect("REAUTHENTICATED")
	}
	if elapsed > 5*time.Second {
		return errors.New("revocation exceeded 5s after reauthentication")
	}
	return nil
}
