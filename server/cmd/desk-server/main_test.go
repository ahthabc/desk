package main

import (
	"context"
	"errors"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"desk/server/internal/control"
)

func passwordPipe(t *testing.T, text string) *os.File {
	t.Helper()
	r, w, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { r.Close() })
	_, err = w.WriteString(text)
	closeErr := w.Close()
	if err != nil {
		t.Fatal(err)
	}
	if closeErr != nil {
		t.Fatal(closeErr)
	}
	return r
}

func writeConfig(t *testing.T, dir string, required bool) string {
	t.Helper()
	file := filepath.Join(dir, "desk.yaml")
	config := "origin: https://desk.test\nlisten: 127.0.0.1:8080\ntls: {enabled: false}\ndata_dir: " + filepath.Join(dir, "data") + "\n"
	config += "require_totp: " + strconv.FormatBool(required) + "\n"
	if err := os.WriteFile(file, []byte(config), 0600); err != nil {
		t.Fatal(err)
	}
	return file
}

func TestAdminCommand(t *testing.T) {
	dir := t.TempDir()
	file := writeConfig(t, dir, true)
	args := []string{"admin", "init", "-username", "root", "-config", file}
	const password = "sample-password-42\n"
	if err := run(args, passwordPipe(t, password)); err != nil {
		t.Fatal(err)
	}
	if err := run(args, passwordPipe(t, password)); err == nil {
		t.Fatal("second init succeeded with a valid password")
	}
	for _, name := range []string{"ticket.key", "jwt.key", "master.key"} {
		if _, err := os.Stat(filepath.Join(dir, "data", name)); err != nil {
			t.Fatal(err)
		}
	}
}

func TestAdminCommandRejectsPasswordArguments(t *testing.T) {
	const password = "sample-password-42"
	for _, args := range [][]string{
		{"--password=" + password},
		{password},
		{"---" + password},
	} {
		err := run(append([]string{"admin", "init"}, args...), nil)
		if err == nil || strings.Contains(err.Error(), password) {
			t.Error("argument parser accepted or exposed a password")
		}
	}
}

func TestPasswordPipeLineEndings(t *testing.T) {
	for _, tc := range []struct {
		name, input, want string
	}{
		{"LF", "sample-password-42\nignored", "sample-password-42"},
		{"CRLF", "sample-password-42\r\n", "sample-password-42"},
		{"EOF", "sample-password-42", "sample-password-42"},
		{"CR before EOF", "sample-password-42\r", "sample-password-42\r"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			password, err := readPassword(passwordPipe(t, tc.input))
			if err != nil {
				t.Fatal(err)
			}
			if password != tc.want {
				t.Fatal("password bytes changed while reading the line")
			}
		})
	}
}

func TestAdminCommandRetry(t *testing.T) {
	for _, tc := range []struct {
		name, password string
		required       bool
	}{
		{"invalid UTF-8", "invalid-password-42\xff", true},
		{"short password", "short", true},
		{"empty serve", "", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			if err := os.Mkdir(filepath.Join(dir, "data"), 0700); err != nil {
				t.Fatal(err)
			}
			file := writeConfig(t, dir, !tc.required)
			args := []string{"admin", "init", "-config", file}
			if tc.password == "" {
				if err := run([]string{"serve", "-config", file}, nil); err == nil {
					t.Fatal("serve accepted an empty database")
				}
			} else if err := run(args, passwordPipe(t, tc.password+"\n")); err == nil || strings.Contains(err.Error(), tc.password) {
				t.Fatal("accepted or exposed an invalid password")
			}

			writeConfig(t, dir, tc.required)
			const password = "sample-password-42\r\n"
			if err := run(args, passwordPipe(t, password)); err != nil {
				t.Fatal(err)
			}
			writeConfig(t, dir, !tc.required)
			if err := run(args, passwordPipe(t, password)); err == nil {
				t.Fatal("second init succeeded")
			}
			c, err := control.LoadConfig(file)
			if err != nil {
				t.Fatal(err)
			}
			s, err := control.OpenServer(c, false)
			if err != nil {
				t.Fatal(err)
			}
			pool, err := s.DB.DB()
			if err != nil {
				t.Fatal(err)
			}
			defer pool.Close()
			var setting control.Setting
			if err := s.DB.First(&setting, &control.Setting{Key: "require_totp"}).Error; err != nil {
				t.Fatal(err)
			}
			if setting.Value != strconv.FormatBool(tc.required) {
				t.Fatalf("require_totp after restart = %s, want %t from successful init", setting.Value, tc.required)
			}
		})
	}
}

func TestRoleLifecycle(t *testing.T) {
	for _, roles := range []string{"relay", "control", "control, relay"} {
		t.Run(roles, func(t *testing.T) {
			withHTTP := strings.Contains(roles, "control")
			withUDP := strings.Contains(roles, "relay")
			dir := t.TempDir()
			tcp, err := net.Listen("tcp", "127.0.0.1:0")
			if err != nil {
				t.Fatal(err)
			}
			defer tcp.Close()
			udp, err := net.ListenPacket("udp", "127.0.0.1:0")
			if err != nil {
				t.Fatal(err)
			}
			defer udp.Close()
			httpAddr, udpAddr := tcp.Addr().String(), udp.LocalAddr().String()
			file := filepath.Join(dir, "desk.yaml")
			config := "roles: [" + roles + "]\nlisten: " + httpAddr + "\nudp_listen: " + udpAddr + "\nrelays: [{address: 'relay.test:443', secret: test-only}]\n"
			if withHTTP {
				config += "data_dir: " + filepath.Join(dir, "data") + "\norigin: https://desk.test\ntls: {enabled: false}\n"
			}
			if err := os.WriteFile(file, []byte(config), 0600); err != nil {
				t.Fatal(err)
			}

			// Admin initialization never opens listeners, even in the combined role.
			initErr := run([]string{"admin", "init", "-config", file}, passwordPipe(t, "sample-password-42\n"))
			if withHTTP && initErr != nil || !withHTTP && initErr == nil {
				t.Fatalf("admin init returned %v", initErr)
			}
			args := []string{"serve", "-config", file}
			if withUDP {
				udp.Close()
			}
			if withHTTP && withUDP {
				ctx, cancel := context.WithTimeout(t.Context(), 3*time.Second)
				defer cancel()
				addrInUse := syscall.EADDRINUSE
				if runtime.GOOS == "windows" {
					addrInUse = syscall.Errno(10048) // Winsock WSAEADDRINUSE
				}
				if err := runContext(ctx, args, nil); !errors.Is(err, addrInUse) {
					t.Fatalf("expected HTTP bind failure, got %v", err)
				}
			}
			if withHTTP {
				tcp.Close()
			}
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			done := make(chan error, 1)
			go func() { done <- runContext(ctx, args, nil) }()
			until := time.Now().Add(5 * time.Second)
			for {
				select {
				case err := <-done:
					t.Fatalf("exited before ready: %v", err)
				default:
				}
				if (!withUDP || echoReady(udpAddr)) && (!withHTTP || httpReady(httpAddr)) {
					break
				}
				if time.Now().After(until) {
					t.Fatal("server did not become ready")
				}
				time.Sleep(20 * time.Millisecond)
			}
			cancel()
			select {
			case err := <-done:
				if err != nil {
					t.Fatal(err)
				}
			case <-time.After(5 * time.Second):
				t.Fatal("server did not stop")
			}
			if withHTTP {
				reopened, err := net.Listen("tcp", httpAddr)
				if err != nil {
					t.Fatal(err)
				}
				reopened.Close()
			}
			if withUDP {
				reopened, err := net.ListenPacket("udp", udpAddr)
				if err != nil {
					t.Fatal(err)
				}
				reopened.Close()
			}
		})
	}
}

func echoReady(addr string) bool {
	c, err := net.Dial("udp", addr)
	if err != nil {
		return false
	}
	defer c.Close()
	c.SetDeadline(time.Now().Add(100 * time.Millisecond))
	if _, err = c.Write([]byte{1, 1, 2, 3, 4, 5, 6, 7, 8}); err != nil {
		return false
	}
	var b [32]byte
	n, err := c.Read(b[:])
	return err == nil && n == 15 && b[0] == 2
}

func httpReady(addr string) bool {
	client := http.Client{Timeout: 500 * time.Millisecond}
	// A clean checkout has no embedded web build. Probe the control API itself.
	r, err := client.Get("http://" + addr + "/api/user/info")
	if err != nil {
		return false
	}
	defer r.Body.Close()
	return r.StatusCode == http.StatusUnauthorized
}
