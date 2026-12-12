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
}
