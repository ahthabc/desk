package control

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestConfig(t *testing.T) {
	dir := t.TempDir()
	p := filepath.Join(dir, "desk.yaml")
	base := "origin: https://desk.test\ndata_dir: " + dir + "\n"
	tls := "tls: {cert: tls.crt, key: tls.key}\n"
	load := func(text string) (Config, error) {
		if err := os.WriteFile(p, []byte(text), 0600); err != nil {
			t.Fatal(err)
		}
		return LoadConfig(p)
	}
	c, err := load(base + tls)
	if err != nil || !c.TLS.Enabled || !c.RequireTOTP || c.Listen != ":443" || c.UDPListen != ":443" || c.Database.Driver != "sqlite" || c.Database.DSN != filepath.Join(dir, "desk.db") {
		t.Fatal("invalid defaults", err)
	}
	for _, bad := range []string{"", tls + "requre_totp: false", tls + "---\nroles: [control]", tls + "roles: [relay]", tls + "database: {driver: mysql}", "tls: {enabled: false}", "tls: {enabled: false}\nlisten: 0.0.0.0:8080"} {
		if _, err := load(base + bad); err == nil {
			t.Fatal("accepted", bad)
		}
	}
	c, err = load(base + "listen: 127.0.0.1:8080\ntls: {enabled: false}\nrequire_totp: false\nrelays: [{address: 'relay.test:443', secret: only-for-tests}]")
	if err != nil || c.RequireTOTP || len(c.Relays) != 1 {
		t.Fatal(err)
	}
	if _, err = load(base + tls + "database: {driver: mysql, dsn: do-not-log, unknown: x}"); err == nil || strings.Contains(err.Error(), "do-not-log") {
		t.Fatal("invalid config diagnostics")
	}
	for input, want := range map[string]string{
		"HTTPS://Desk.Test:443":      "https://desk.test",
		"https://desk.test:0443":     "https://desk.test",
		"https://desk.test:8443":     "https://desk.test:8443",
		"https://[2001:DB8::1]:443":  "https://[2001:db8::1]",
		"https://[2001:db8::1]:9443": "https://[2001:db8::1]:9443",
		"https://[::ffff:192.0.2.1]": "https://[::ffff:c000:201]",
		"https://Desk.Test.":         "https://desk.test.",
		"https://host.0xyz":          "https://host.0xyz",
	} {
		got, err := load("origin: " + input + "\ndata_dir: " + dir + "\n" + tls)
		if err != nil || got.Origin != want {
			t.Errorf("origin %q normalized to %q, error %v; want %q", input, got.Origin, err, want)
		}
	}
	for _, input := range []string{
		"https://desk.test:", "https://desk.test:0", "https://desk.test:65536",
		"https://desk.test/path", "https://user@desk.test", "https://desk.test?x=1", "https://desk.test#frag", "https://desk.test#",
		"https://127.1", "https://café.test", "https://İ.test", "https://[desk.test]", "https://[127.0.0.1]",
		"https://[fe80::1%25en0]", "https://2001:db8::1", "https://host.123.",
		"https://0x", "https://host.0x",
	} {
		if _, err := load("origin: " + input + "\ndata_dir: " + dir + "\n" + tls); err == nil {
			t.Errorf("accepted invalid origin %q", input)
		}
	}
}
