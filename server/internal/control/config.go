package control

import (
	"errors"
	"io"
	"net"
	"net/netip"
	"net/url"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"

	"go.yaml.in/yaml/v3"
)

type Config struct {
	TrustedProxy string `yaml:"trusted_proxy"`
	Listen       string `yaml:"listen"`
	UDPListen    string `yaml:"udp_listen"`
	Origin       string `yaml:"origin"`
	DataDir      string `yaml:"data_dir"`
	Database     struct {
		Driver string `yaml:"driver"`
		DSN    string `yaml:"dsn"`
	} `yaml:"database"`
	TLS struct {
		Enabled bool   `yaml:"enabled"`
		Cert    string `yaml:"cert"`
		Key     string `yaml:"key"`
	} `yaml:"tls"`
	Roles  []string `yaml:"roles"`
	Relays []struct {
		Address string `yaml:"address"`
		Secret  string `yaml:"secret"`
	} `yaml:"relays"`
	RequireTOTP bool `yaml:"require_totp"`
}

func (c Config) HasRole(role string) bool {
	return slices.Contains(c.Roles, role)
}

func validAddr(address string) bool {
	_, port, err := net.SplitHostPort(address)
	n, e := strconv.Atoi(port)
	return err == nil && e == nil && n > 0 && n <= 65535
}

func normalizeOrigin(value string) (string, error) {
	u, err := url.Parse(value)
	if err != nil || !strings.EqualFold(u.Scheme, "https") || u.User != nil || u.Opaque != "" ||
		u.Path != "" || u.RawQuery != "" || u.ForceQuery || u.Fragment != "" || u.RawFragment != "" || strings.ContainsAny(value, "?#") {
		return "", errors.New("invalid https origin")
	}
	host := u.Hostname()
	if host == "" {
		return "", errors.New("invalid https origin")
	}
	bracketed := strings.HasPrefix(u.Host, "[")
	port := u.Port()
	portNumber := 0
	// URL.Port is empty for an explicitly empty port, so inspect the authority
	// to distinguish that invalid form from an origin without a port.
	if strings.HasSuffix(u.Host, ":") {
		return "", errors.New("invalid https origin")
	}
	if port != "" {
		portNumber, err = strconv.Atoi(port)
		if err != nil || portNumber < 1 || portNumber > 65535 {
			return "", errors.New("invalid https origin")
		}
	}
	canonicalHost := strings.ToLower(host)
	ip, ipErr := netip.ParseAddr(host)
	if bracketed {
		if ipErr != nil || !ip.Is6() || ip.Zone() != "" {
			return "", errors.New("invalid https origin")
		}
	} else if strings.Contains(host, ":") || ipErr == nil && ip.Is6() {
		return "", errors.New("invalid https origin")
	}
	if ipErr == nil {
		if ip.Zone() != "" {
			return "", errors.New("invalid https origin")
		}
		canonicalHost = ip.String()
		if ip.Is4In6() {
			b := ip.As16()
			canonicalHost = "::ffff:" + strconv.FormatUint(uint64(b[12])<<8|uint64(b[13]), 16) + ":" + strconv.FormatUint(uint64(b[14])<<8|uint64(b[15]), 16)
		}
	} else {
		for i := 0; i < len(host); i++ {
			if host[i] > 127 {
				return "", errors.New("invalid https origin")
			}
		}
		if bracketed || !validDNSHost(canonicalHost) {
			return "", errors.New("invalid https origin")
		}
	}
	if strings.Contains(canonicalHost, ":") {
		canonicalHost = "[" + canonicalHost + "]"
	}
	result := "https://" + canonicalHost
	if portNumber != 0 && portNumber != 443 {
		result += ":" + strconv.Itoa(portNumber)
	}
	return result, nil
}

func validDNSHost(host string) bool {
	if host == "" || len(host) > 254 {
		return false
	}
	for i := 0; i < len(host); i++ {
		if host[i] > 127 {
			return false
		}
	}
	// Browsers interpret a numeric final label as an IPv4 address candidate.
	withoutRoot := strings.TrimSuffix(host, ".")
	if withoutRoot == "" {
		return false
	}
	last := withoutRoot[strings.LastIndex(withoutRoot, ".")+1:]
	if last == "" {
		return false
	}
	allDecimal := true
	for i := range last {
		if last[i] < '0' || last[i] > '9' {
			allDecimal = false
			break
		}
	}
	allHex := strings.HasPrefix(last, "0x")
	if allHex {
		for i := 2; i < len(last); i++ {
			c := last[i]
			if !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
				allHex = false
				break
			}
		}
	}
	if allDecimal || allHex {
		return false
	}
	labels := strings.Split(withoutRoot, ".")
	for _, label := range labels {
		if len(label) == 0 || len(label) > 63 || label[0] == '-' || label[len(label)-1] == '-' {
			return false
		}
		for i := range label {
			c := label[i]
			if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '-') {
				return false
			}
		}
	}
	return true
}

func LoadConfig(path string) (Config, error) {
	c := Config{Listen: ":443", UDPListen: ":443", Roles: []string{"control"}, RequireTOTP: true}
	c.TLS.Enabled = true
	c.Database.Driver = "sqlite"
	f, err := os.Open(path)
	if err != nil {
		return Config{}, err
	}
	defer f.Close()
	d := yaml.NewDecoder(f)
	d.KnownFields(true)
	if d.Decode(&c) != nil || d.Decode(new(any)) != io.EOF {
		return Config{}, errors.New("invalid YAML configuration")
	}
	if len(c.Roles) == 0 {
		return Config{}, errors.New("missing roles")
	}
	for i, role := range c.Roles {
		if (role != "control" && role != "relay") || slices.Contains(c.Roles[:i], role) {
			return Config{}, errors.New("unknown or duplicate role")
		}
	}
	if !validAddr(c.UDPListen) {
		return Config{}, errors.New("invalid UDP listen address")
	}
	if c.HasRole("relay") && len(c.Relays) != 1 {
		return Config{}, errors.New("relay role requires exactly one relay address and secret")
	}
	seen := make(map[string]bool)
	for _, relay := range c.Relays {
		host, _, _ := net.SplitHostPort(relay.Address)
		if host == "" || !validAddr(relay.Address) || strings.TrimSpace(relay.Secret) == "" || seen[relay.Address] {
			return Config{}, errors.New("invalid relay configuration")
		}
		seen[relay.Address] = true
	}
	if !c.HasRole("control") {
		return c, nil
	}
	c.Origin, err = normalizeOrigin(c.Origin)
	if err != nil {
		return Config{}, err
	}
	if !validAddr(c.Listen) || !filepath.IsAbs(c.DataDir) {
		return Config{}, errors.New("invalid listen address or absolute data_dir required")
	}
	if c.TrustedProxy != "" && !net.ParseIP(c.TrustedProxy).IsLoopback() {
		return Config{}, errors.New("trusted_proxy requires a single loopback IP")
	}
	if c.TLS.Enabled {
		if c.TLS.Cert == "" || c.TLS.Key == "" {
			return Config{}, errors.New("missing TLS files")
		}
	} else {
		host, _, _ := net.SplitHostPort(c.Listen)
		if !net.ParseIP(host).IsLoopback() {
			return Config{}, errors.New("plain HTTP must bind a loopback address behind a local TLS proxy")
		}
	}
	switch c.Database.Driver {
	case "sqlite":
		if c.Database.DSN == "" {
			c.Database.DSN = filepath.Join(c.DataDir, "desk.db")
		}
		if !filepath.IsAbs(c.Database.DSN) {
			return Config{}, errors.New("SQLite requires an absolute path")
		}
	case "postgres", "mysql":
		if c.Database.DSN == "" {
			return Config{}, errors.New("missing database DSN")
		}
	default:
		return Config{}, errors.New("invalid database driver")
	}
	return c, nil
}
