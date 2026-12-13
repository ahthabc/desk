package main

import (
	"bufio"
	"context"
	"crypto/ed25519"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strings"
	"time"
)

type scenario struct {
	server, program, mode string
	clientProbe, caFile   string
	nat, desktop          bool
	proxy                 *signalProxy
}

func parseArgs(args []string) (scenario, error) {
	if len(args) == 2 && args[0] != "--net" && args[0] != "--desktop" && args[0] != "--client" {
		return scenario{server: args[0], program: args[1]}, nil
	}
	if len(args) == 5 && args[0] == "--client" && args[4] != "" {
		switch args[1] {
		case "direct", "view", "relay", "motion":
			return scenario{server: args[2], program: args[3], mode: args[1], clientProbe: args[4], desktop: true}, nil
		}
	}
	if len(args) == 4 && args[0] == "--desktop" {
		switch args[1] {
		case "direct", "relay", "view", "pause", "revoke", "pause-revoke", "switch", "reconnect", "disable", "delete-policy", "remove-member", "offline-recover", "offline-timeout":
			return scenario{server: args[2], program: args[3], mode: args[1], desktop: true}, nil
		}
	}
	if len(args) == 4 && args[0] == "--net" {
		switch args[1] {
		case "direct", "relay", "lan":
			return scenario{server: args[2], program: args[3], mode: args[1], nat: os.Getenv("DESK_NAT") == "1"}, nil
		}
	}
	return scenario{}, errors.New("usage: desk-smoke PATH_TO_DESK_SERVER PATH_TO_DESK_TICKET_VERIFY | desk-smoke --net direct|relay|lan PATH_TO_DESK_SERVER PATH_TO_PEER | desk-smoke --desktop MODE PATH_TO_DESK_SERVER PATH_TO_DESKTOP | desk-smoke --client direct|view|relay|motion SERVER AGENT PROBE")
}

func (s scenario) host() string {
	if s.nat {
		return "192.0.2.1"
	}
	return "127.0.0.1"
}

func (s scenario) peerCommand(ctx context.Context, role string) *exec.Cmd {
	var cmd *exec.Cmd
	if s.nat {
		cmd = exec.CommandContext(ctx, "ip", "netns", "exec", role, s.program, role)
	} else {
		cmd = exec.CommandContext(ctx, s.program, role)
	}
	// Namespace tests must exercise the network rules, even if a local smoke
	// switch was left enabled in the invoking shell.
	cmd.Env = []string{}
	for _, env := range os.Environ() {
		if !strings.HasPrefix(env, "DESK_SMOKE_NO_DIRECT=") && !strings.HasPrefix(env, "DESK_NAT=") {
			cmd.Env = append(cmd.Env, env)
		}
	}
	if s.nat {
		cmd.Env = append(cmd.Env, "DESK_NAT=1")
	} else if s.mode == "relay" && role == "agent" {
		cmd.Env = append(cmd.Env, "DESK_SMOKE_NO_DIRECT=1")
	}
	cmd.Stderr = os.Stderr
	return cmd
}

type peer struct {
	cmd *exec.Cmd
	out *bufio.Scanner
	in  io.WriteCloser
}

func startPeer(cmd *exec.Cmd, config map[string]string) (*peer, error) {
	in, err := cmd.StdinPipe()
	if err != nil {
		return nil, err
	}
	out, err := cmd.StdoutPipe()
	if err != nil {
		return nil, err
	}
	if err := cmd.Start(); err != nil {
		return nil, err
	}
	p := &peer{cmd, bufio.NewScanner(out), in}
	if err := json.NewEncoder(in).Encode(config); err != nil {
		p.stop()
		return nil, err
	}
	if (config["mode"] != "reconnect" && !strings.HasPrefix(config["mode"], "offline-")) || config["session_id"] == "" {
		in.Close()
	}
	return p, nil
}

func (p *peer) stop() {
	if p.cmd.ProcessState == nil {
		p.cmd.Process.Kill()
		p.cmd.Wait()
	}
}

func (p *peer) ready() error {
	if !p.out.Scan() || p.out.Text() != "READY" {
		return errors.New("agent did not report READY")
	}
	return nil
}

func (p *peer) checkPath(want string) error {
	var last string
	for p.out.Scan() {
		last = p.out.Text()
	}
	if err := p.out.Err(); err != nil {
		return err
	}
	if err := p.cmd.Wait(); err != nil {
		return err
	}
	if last != "PATH "+want {
		return fmt.Errorf("expected PATH %s", want)
	}
	return nil
}

func (s scenario) agent(ctx context.Context, origin, cert string, d enrollment, key ed25519.PrivateKey) (*peer, error) {
	return startPeer(s.peerCommand(ctx, "agent"), map[string]string{
		"mode": s.mode, "origin": origin, "cert": cert, "seed": hex.EncodeToString(key.Seed()),
		"device_id": d.DeviceID, "key_id": d.KeyID, "ticket_public_key": d.TicketPublicKey,
	})
}

func (s scenario) connect(ctx context.Context, agent *peer, origin, cert, token string, key ed25519.PrivateKey, result issuedSession, terminate func() error, renew func(string) (issuedSession, error)) error {
	if result.RelayAddr == "" {
		return errors.New("missing relay address in session")
	}
	controller, err := startPeer(s.peerCommand(ctx, "controller"), map[string]string{
		"mode": s.mode, "origin": origin, "cert": cert, "seed": hex.EncodeToString(key.Seed()),
		"access_token": token, "session_id": result.SessionID, "ticket": result.Ticket.Ticket,
		"signature": result.Ticket.Signature, "device_public_key": result.DevicePublicKey, "relay_addr": result.RelayAddr,
	})
	if err != nil {
		return err
	}
	defer controller.stop()
	if s.desktop && s.mode == "reconnect" {
		if !controller.out.Scan() || !agent.out.Scan() || agent.out.Text() != "ENDED" {
			return errors.New("missing end of interrupted session")
		}
		fields := strings.Fields(controller.out.Text())
		if len(fields) != 3 || fields[0] != "RECONNECT" || fields[1] != result.SessionID {
			return errors.New("wrong reconnect parent")
		}
		pub, err := hex.DecodeString(fields[2])
		if err != nil || len(pub) != ed25519.PublicKeySize || key.Public().(ed25519.PublicKey).Equal(ed25519.PublicKey(pub)) {
			return errors.New("expected fresh controller key")
		}
		next, err := renew(fields[2])
		if err != nil {
			return err
		}
		if err = json.NewEncoder(controller.in).Encode(map[string]string{
			"session_id": next.SessionID, "device_public_key": next.DevicePublicKey, "relay_addr": next.RelayAddr,
			"ticket": next.Ticket.Ticket, "signature": next.Ticket.Signature,
		}); err != nil {
			return err
		}
		controller.in.Close()
	}
	if s.proxy != nil {
		if err := s.offlineRevoke(agent, controller, terminate); err != nil {
			return err
		}
	}
	var start time.Time
	switch s.mode {
	case "revoke", "pause-revoke", "disable", "delete-policy", "remove-member":
		marker := "FIRST_FRAME"
		if s.mode == "pause-revoke" {
			marker = "PAUSED"
		}
		if err := controller.expect(marker); err != nil {
			return err
		}
		start = time.Now()
		if err := terminate(); err != nil {
			return err
		}
	}
	want := "direct"
	if s.mode == "relay" {
		want = "relay"
	}
	if err := controller.checkPath(want); err != nil {
		return fmt.Errorf("controller: %w", err)
	}
	if !start.IsZero() {
		elapsed := time.Since(start)
		fmt.Printf("%s: controller exited after %s\n", s.mode, elapsed)
		if elapsed > 5*time.Second {
			return errors.New("revocation exceeded 5s")
		}
	}
	if err := agent.checkPath(want); err != nil {
		return fmt.Errorf("agent: %w", err)
	}
	return nil
}

// clientProbe drives the real Dart bindings against a one-use local server.
// Never pass tokens on the command line or trust the test CA system-wide.
func (s scenario) runClient(ctx context.Context, agent *peer, origin, token, id string) (string, error) {
	cmd := exec.CommandContext(ctx, s.clientProbe)
	cmd.Env = append(os.Environ(), "SSL_CERT_FILE="+s.caFile, "SSL_CERT_DIR=")
	cmd.Stderr = os.Stderr
	client, err := startPeer(cmd, map[string]string{"origin": origin, "accessToken": token, "deviceId": id, "mode": s.mode})
	if err != nil {
		return "", err
	}
	defer client.stop()
	if !client.out.Scan() || !strings.HasPrefix(client.out.Text(), "SESSION ") {
		return "", errors.New("client did not request a session")
	}
	session := strings.TrimPrefix(client.out.Text(), "SESSION ")
	if b, err := hex.DecodeString(session); err != nil || len(b) != 16 {
		return "", errors.New("bad client session ID")
	}
	want := "direct"
	if s.mode == "relay" {
		want = "relay"
	}
	if err = client.checkPath(want); err != nil {
		return "", fmt.Errorf("client: %w", err)
	}
	if err = agent.checkPath(want); err != nil {
		return "", fmt.Errorf("agent: %w", err)
	}
	return session, nil
}
