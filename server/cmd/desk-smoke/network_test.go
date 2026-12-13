package main

import (
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/exec"
	"slices"
	"strings"
	"testing"
)

func TestSmokeModes(t *testing.T) {
	t.Setenv("DESK_NAT", "1")
	t.Setenv("DESK_SMOKE_NO_DIRECT", "1")
	legacy, err := parseArgs([]string{"server", "verify"})
	if err != nil || legacy.host() != "127.0.0.1" || legacy.mode != "" || legacy.program != "verify" {
		t.Fatal("ordinary control smoke must remain local")
	}
	for _, mode := range []string{"direct", "relay", "lan"} {
		s, err := parseArgs([]string{"--net", mode, "server", "/bin/peer"})
		if err != nil || s.host() != "192.0.2.1" || s.server != "server" {
			t.Fatalf("network mode %s: %v", mode, err)
		}
		cmd := s.peerCommand(t.Context(), "agent")
		if !slices.Equal(cmd.Args, []string{"ip", "netns", "exec", "agent", "/bin/peer", "agent"}) ||
			slices.Contains(cmd.Environ(), "DESK_SMOKE_NO_DIRECT=1") {
			t.Fatalf("NAT mode %s must use real network conditions", mode)
		}
	}
	for _, args := range [][]string{nil, {"--net", "relay"}, {"--net", "other", "server", "peer"}, {"--net", "direct", "peer"}} {
		if _, err := parseArgs(args); err == nil {
			t.Errorf("accepted %v", args)
		}
	}
	t.Setenv("DESK_NAT", "0")
	s, err := parseArgs([]string{"--net", "relay", "server", "peer"})
	if err != nil || s.host() != "127.0.0.1" {
		t.Fatal("expected local fallback smoke")
	}
	for _, role := range []string{"agent", "controller"} {
		cmd := s.peerCommand(t.Context(), role)
		if !slices.Equal(cmd.Args, []string{"peer", role}) || slices.Contains(cmd.Environ(), "DESK_NAT=0") ||
			slices.Contains(cmd.Environ(), "DESK_SMOKE_NO_DIRECT=1") != (role == "agent") {
			t.Fatalf("unexpected local command for %s", role)
		}
	}
}

func TestPeerProcess(t *testing.T) {
	if action := os.Getenv("DESK_TEST_PEER_ACTION"); action != "" {
		raw, err := io.ReadAll(os.Stdin)
		var config map[string]string
		if err != nil || strings.Count(string(raw), "\n") != 1 || json.Unmarshal(raw, &config) != nil ||
			config["seed"] != "only-stdin" || strings.Contains(strings.Join(os.Args, " "), "only-stdin") {
			os.Exit(2)
		}
		switch action {
		case "agent":
			fmt.Println("READY\nPATH direct")
		case "controller":
			fmt.Println("PATH relay")
		case "early":
			fmt.Println("PATH direct")
		case "wrong":
			fmt.Println("READY\nPATH relay")
		case "extra":
			fmt.Println("READY\nPATH direct\nonly-stdin")
		case "failed":
			fmt.Println("READY\nPATH direct")
			os.Exit(1)
		}
		os.Exit(0)
	}
	for _, action := range []string{"agent", "controller", "early", "wrong", "extra", "failed"} {
		t.Run(action, func(t *testing.T) {
			cmd := exec.CommandContext(t.Context(), os.Args[0], "-test.run=^TestPeerProcess$")
			cmd.Env = append(os.Environ(), "DESK_TEST_PEER_ACTION="+action)
			p, err := startPeer(cmd, map[string]string{"seed": "only-stdin"})
			if err != nil {
				t.Fatal(err)
			}
			defer p.stop()
			want := "direct"
			if action == "controller" {
				want = "relay"
			} else {
				err = p.ready()
			}
			if err == nil {
				err = p.checkPath(want)
			}
			if (err == nil) != (action == "agent" || action == "controller") ||
				err != nil && strings.Contains(err.Error(), "only-stdin") {
				t.Fatalf("unexpected peer result %v", err)
			}
		})
	}
}

func TestDesktopScenarios(t *testing.T) {
	for _, mode := range []string{"direct", "relay", "view", "pause", "revoke", "pause-revoke", "switch", "reconnect", "disable", "delete-policy", "remove-member", "offline-recover", "offline-timeout"} {
		s, err := parseArgs([]string{"--desktop", mode, "server", "desktop"})
		if err != nil || s.mode != mode {
			t.Fatalf("%s %v", mode, err)
		}
		if _, err = parseArgs([]string{"--net", "pause", "server", "peer"}); err == nil {
			t.Fatal("desktop mode on network-only command")
		}
	}
}

func TestClientSmokeLocalOnly(t *testing.T) {
	t.Setenv("DESK_NAT", "1")
	for _, mode := range []string{"direct", "relay", "view", "motion"} {
		s, err := parseArgs([]string{"--client", mode, "server", "fake-agent", "dart-probe"})
		if err != nil || !s.desktop || s.mode != mode || s.host() != "127.0.0.1" {
			t.Fatalf("bad client smoke scenario %v", err)
		}
	}
	for _, args := range [][]string{{"--client", "other", "s", "a", "p"}, {"--client", "s"}} {
		if _, err := parseArgs(args); err == nil {
			t.Fatalf("accepted invalid args %v", args)
		}
	}
}
