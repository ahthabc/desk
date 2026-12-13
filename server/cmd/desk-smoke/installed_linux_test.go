//go:build desk_deb_accept

package main

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"strings"
	"testing"
	"time"
)

// Only compiled for test-deb.sh. The container starts without host networking,
// graphical sessions, existing agent state or any writable host mounts.
func TestInstalledAgent(t *testing.T) {
	if _, err := os.Stat("/.dockerenv"); err != nil || os.Getenv("DESK_DISPOSABLE") != "1" {
		t.Fatal("requires a disposable test container")
	}
	if _, err := os.Stat("/var/lib/desk/identity"); !os.IsNotExist(err) {
		t.Fatal("unexpected machine identity")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 45*time.Second)
	defer cancel()
	if err := withServer(ctx, scenario{server: "/check/desk-server"}, api.installed); err != nil {
		t.Fatal(err)
	}
}

func (a api) installed(ctx context.Context, password string, s scenario, _ string) error {
	admin, err := a.login(ctx, "admin", password, "web")
	if err != nil {
		return err
	}
	const agent = "/usr/bin/desk-agent"
	run := func(args ...string) (string, error) {
		cmd := exec.CommandContext(ctx, agent, args...)
		cmd.Stderr = os.Stderr
		data, err := cmd.Output()
		return strings.TrimSpace(string(data)), err
	}
	service := exec.CommandContext(ctx, agent, "service")
	service.Stderr = os.Stderr
	if err := service.Start(); err != nil {
		return err
	}
	defer func() { service.Process.Kill(); service.Wait() }()
	const offline = "state=unenrolled signal=offline worker=offline"
	wait := func(want string) error {
		deadline := time.Now().Add(10 * time.Second)
		for {
			got, err := run("status")
			if err != nil {
				return err
			}
			if got == want {
				return nil
			}
			if time.Now().After(deadline) {
				return fmt.Errorf("status mismatch: %q", got)
			}
			time.Sleep(200 * time.Millisecond)
		}
	}
	if err := wait(offline); err != nil {
		return err
	}
	for _, method := range []string{"approval", "token"} {
		args := []string{"enroll", "--server", a.origin, "--ca", s.caFile}
		state := "pending"
		if method == "token" {
			var token struct{ Token string }
			in := map[string]any{"maxUses": 1, "expiresAtMs": time.Now().Add(time.Minute).UnixMilli()}
			if err := a.request(ctx, "POST", "/api/admin/enrollment-tokens", admin, in, &token, 200); err != nil {
				return err
			}
			args = append(args, "--token", token.Token)
			state = "active"
		}
		output, err := run(args...)
		if err != nil {
			return err
		}
		id, got, ok := strings.Cut(output, " ")
		if !ok || got != state || len(id) != 32 {
			return errors.New("unexpected enrollment result")
		}
		info, err := os.Stat("/var/lib/desk/identity")
		if err != nil || info.Mode().Perm() != 0600 {
			return errors.New("bad identity mode")
		}
		path := "/api/admin/devices/" + id
		if method == "approval" {
			if err := wait("device=" + id + " state=pending signal=online worker=offline"); err != nil {
				return err
			}
			if err := a.request(ctx, "POST", path+"/approve", admin, nil, nil, 200); err != nil {
				return err
			}
		}
		if err := wait("device=" + id + " state=active signal=online worker=offline"); err != nil {
			return err
		}
		var device struct {
			ID, State, OS string
			Online        bool
		}
		if err := a.request(ctx, "GET", path, admin, nil, &device, 200); err != nil {
			return err
		}
		if device.ID != id || device.State != "active" || device.OS != "linux" || !device.Online {
			return errors.New("device inventory mismatch")
		}
		if _, err := run("unenroll"); err != nil {
			return err
		}
		if err := wait(offline); err != nil {
			return err
		}
		for deadline := time.Now().Add(6 * time.Second); device.Online; {
			if time.Now().After(deadline) {
				return errors.New("still online after unenrollment")
			}
			time.Sleep(200 * time.Millisecond)
			if err := a.request(ctx, "GET", path, admin, nil, &device, 200); err != nil {
				return err
			}
		}
		fmt.Println("installed desk-agent OK:", method, "enrollment, WSS, inventory, unenrollment")
	}
	return nil
}
