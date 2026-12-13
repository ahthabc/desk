// desk-smoke 启动一次性控制面，验证票据或两个独立客户端之间的组网。
package main

import (
	"context"
	"crypto/rand"
	"errors"
	"fmt"
	"net"
	"net/http"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"
)

func main() {
	s, err := parseArgs(os.Args[1:])
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(2)
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM, syscall.SIGHUP)
	limit := 45 * time.Second
	switch s.mode {
	case "motion":
		limit = 100 * time.Second
	case "offline-timeout":
		// 等待真实授权时限和重连退避，以便核对迟到的结束审计。
		limit = 215 * time.Second
	}
	ctx, cancel := context.WithTimeout(ctx, limit)
	err = run(ctx, s)
	cancel()
	stop()
	if err != nil {
		fmt.Fprintln(os.Stderr, "desk-smoke:", err)
		os.Exit(1)
	}
	if s.desktop {
		fmt.Println("desk-smoke OK: desktop", s.mode, "with VP9 and audit")
	} else if s.mode != "" {
		fmt.Println("desk-smoke OK: network", s.mode)
	} else {
		fmt.Println("desk-smoke OK: TOTP, enrollment, WSS, authorization, Rust ticket verification, events, revocation and audit")
	}
}

func run(ctx context.Context, s scenario) error {
	return withServer(ctx, s, api.exercise)
}

func withServer(ctx context.Context, s scenario, exercise func(api, context.Context, string, scenario, string) error) error {
	dir, err := os.MkdirTemp("", "desk-smoke-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(dir)
	client, cert, err := localClient(dir, s.host())
	if err != nil {
		return err
	}
	defer client.CloseIdleConnections()
	s.caFile = filepath.Join(dir, "cert.pem")
	password := rand.Text()
	config := filepath.Join(dir, "desk.yaml")
	var relayConfig string
	if s.mode != "" {
		udp, err := net.ListenPacket("udp4", s.host()+":0")
		if err != nil {
			return err
		}
		addr := udp.LocalAddr().String()
		relayConfig = fmt.Sprintf("relays: [{address: %q, secret: %q}]\n", addr, rand.Text())
		if s.mode == "lan" {
			// Keep the port reserved but silent, so both echo attempts time out.
			defer udp.Close()
		} else {
			udp.Close()
			relayConfig += fmt.Sprintf("roles: [control, relay]\nudp_listen: %q\n", addr)
		}
	}
	for attempt := 0; attempt < 3; attempt++ {
		// 初始化期间占住端口，启动前才释放。若其他进程抢先绑定，换新端口重试。
		listener, err := net.Listen("tcp4", s.host()+":0")
		if err != nil {
			return err
		}
		addr := listener.Addr().String()
		a := api{http: client, origin: "https://" + addr}
		yaml := fmt.Sprintf("listen: %q\norigin: %q\ndata_dir: %q\ntls: {cert: %q, key: %q}\n",
			addr, a.origin, filepath.Join(dir, "data"), filepath.Join(dir, "cert.pem"), filepath.Join(dir, "key.pem"))
		err = os.WriteFile(config, []byte(yaml+relayConfig), 0600)
		if err == nil && attempt == 0 {
			init := exec.CommandContext(ctx, s.server, "admin", "init", "-config", config)
			init.Stdin = strings.NewReader(password + "\n")
			if e := init.Run(); e != nil {
				err = fmt.Errorf("desk-server admin init: %w", e)
			}
		}
		cmd := exec.CommandContext(ctx, s.server, "serve", "-config", config)
		listener.Close()
		if err != nil {
			return err
		}
		if err := cmd.Start(); err != nil {
			return err
		}
		done := make(chan struct{})
		go func() {
			cmd.Wait()
			close(done)
		}()
		if a.ready(ctx, done) {
			defer func() {
				cmd.Process.Kill()
				<-done
			}()
			return exercise(a, ctx, password, s, cert)
		}
		cmd.Process.Kill()
		<-done
		if err := ctx.Err(); err != nil {
			return fmt.Errorf("waiting for desk-server: %w", err)
		}
	}
	return errors.New("desk-server exited before serving HTTPS")
}

func (a api) ready(ctx context.Context, done <-chan struct{}) bool {
	for {
		select {
		case <-done:
			return false
		case <-ctx.Done():
			return false
		case <-time.After(25 * time.Millisecond):
			req, _ := http.NewRequestWithContext(ctx, "HEAD", a.origin, nil)
			if resp, err := a.http.Do(req); err == nil {
				resp.Body.Close()
				return true
			}
		}
	}
}
