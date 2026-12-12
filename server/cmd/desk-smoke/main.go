// desk-smoke 仅在本机启动一次性控制面，见 scripts/test-control.sh。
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
	if len(os.Args) != 3 {
		fmt.Fprintln(os.Stderr, "usage: desk-smoke PATH_TO_DESK_SERVER PATH_TO_DESK_TICKET_VERIFY")
		os.Exit(2)
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM, syscall.SIGHUP)
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	err := run(ctx, os.Args[1], os.Args[2])
	cancel()
	stop()
	if err != nil {
		fmt.Fprintln(os.Stderr, "desk-smoke:", err)
		os.Exit(1)
	}
	fmt.Println("desk-smoke OK: TOTP, enrollment, WSS, authorization, Rust ticket verification, events, revocation and audit")
}

func run(ctx context.Context, server, verifier string) error {
	dir, err := os.MkdirTemp("", "desk-smoke-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(dir)
	client, err := localClient(dir)
	if err != nil {
		return err
	}
	defer client.CloseIdleConnections()
	password := rand.Text()
	config := filepath.Join(dir, "desk.yaml")
	for attempt := 0; attempt < 3; attempt++ {
		// 初始化期间占住端口，启动前才释放。若其他进程抢先绑定，换新端口重试。
		listener, err := net.Listen("tcp4", "127.0.0.1:0")
		if err != nil {
			return err
		}
		addr := listener.Addr().String()
		a := api{http: client, origin: "https://" + addr}
		yaml := fmt.Sprintf("listen: %q\norigin: %q\ndata_dir: %q\ntls: {cert: %q, key: %q}\n",
			addr, a.origin, filepath.Join(dir, "data"), filepath.Join(dir, "cert.pem"), filepath.Join(dir, "key.pem"))
		err = os.WriteFile(config, []byte(yaml), 0600)
		if err == nil && attempt == 0 {
			init := exec.CommandContext(ctx, server, "admin", "init", "-config", config)
			init.Stdin = strings.NewReader(password + "\n")
			if e := init.Run(); e != nil {
				err = fmt.Errorf("desk-server admin init: %w", e)
			}
		}
		cmd := exec.CommandContext(ctx, server, "serve", "-config", config)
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
			return a.exercise(ctx, password, verifier)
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
