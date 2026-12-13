package ticket

import (
	"bytes"
	"crypto/ed25519"
	"errors"
	"math"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"google.golang.org/protobuf/proto"

	deskv1 "desk/server/internal/pb/desk/v1"
)

func testSigner(t *testing.T) *Signer {
	t.Helper()
	s, err := NewSignerFromSeed(bytes.Repeat([]byte{1}, ed25519.SeedSize))
	if err != nil {
		t.Fatalf("NewSignerFromSeed: %v", err)
	}
	return s
}

func validTicket() *deskv1.SessionTicket {
	return &deskv1.SessionTicket{
		TicketId:         bytes.Repeat([]byte{7}, 16),
		SessionId:        "sess-1",
		UserId:           "user-1",
		Username:         "alice",
		ControllerPubkey: bytes.Repeat([]byte{9}, 32),
		DeviceId:         "dev-1",
		Permission:       deskv1.Permission_PERMISSION_CONTROL,
		IssuedAtMs:       1_800_000_000_000,
		ExpiresAtMs:      1_800_000_060_000,
	}
}

func TestSignThenVerify(t *testing.T) {
	s := testSigner(t)

	signed, err := s.Sign(validTicket())
	if err != nil {
		t.Fatalf("Sign: %v", err)
	}
	got, err := Verify(s.PublicKey(), signed)
	if err != nil {
		t.Fatalf("Verify: %v", err)
	}

	want := validTicket()
	want.KeyId = s.KeyID()
	if !proto.Equal(got, want) {
		t.Fatalf("verified ticket differs:\n got: %v\nwant: %v", got, want)
	}
}

func TestSignDoesNotModifyInput(t *testing.T) {
	s := testSigner(t)
	in := validTicket()

	if _, err := s.Sign(in); err != nil {
		t.Fatalf("Sign: %v", err)
	}
	if in.GetKeyId() != "" {
		t.Fatalf("Sign wrote key_id %q into the caller's ticket", in.GetKeyId())
	}
}

func TestVerifyRejectsTamperedTicket(t *testing.T) {
	s := testSigner(t)
	signed, err := s.Sign(validTicket())
	if err != nil {
		t.Fatalf("Sign: %v", err)
	}

	signed.Ticket[len(signed.Ticket)-1] ^= 0x01

	if _, err := Verify(s.PublicKey(), signed); err == nil {
		t.Fatal("Verify accepted a tampered ticket")
	}
}

func TestVerifyRejectsOtherKey(t *testing.T) {
	s := testSigner(t)
	other, err := NewSignerFromSeed(bytes.Repeat([]byte{2}, ed25519.SeedSize))
	if err != nil {
		t.Fatalf("NewSignerFromSeed: %v", err)
	}
	signed, err := s.Sign(validTicket())
	if err != nil {
		t.Fatalf("Sign: %v", err)
	}

	if _, err := Verify(other.PublicKey(), signed); err == nil {
		t.Fatal("Verify accepted a ticket signed by another key")
	}
}

func TestSignRejectsIncompleteTicket(t *testing.T) {
	cases := []struct {
		name   string
		mutate func(*deskv1.SessionTicket)
		want   string
	}{
		{"short ticket_id", func(x *deskv1.SessionTicket) { x.TicketId = []byte{1, 2} }, "ticket_id"},
		{"invalid desktop", func(x *deskv1.SessionTicket) { x.DesktopId = "other" }, "desktop_id"},
		{"empty session_id", func(x *deskv1.SessionTicket) { x.SessionId = "" }, "session_id"},
		{"empty user_id", func(x *deskv1.SessionTicket) { x.UserId = "" }, "user_id"},
		{"short controller_pubkey", func(x *deskv1.SessionTicket) { x.ControllerPubkey = []byte{1} }, "controller_pubkey"},
		{"empty device_id", func(x *deskv1.SessionTicket) { x.DeviceId = "" }, "device_id"},
		{"unspecified permission", func(x *deskv1.SessionTicket) { x.Permission = deskv1.Permission_PERMISSION_UNSPECIFIED }, "permission"},
		{"expiry not after issue", func(x *deskv1.SessionTicket) { x.ExpiresAtMs = x.IssuedAtMs }, "expires_at_ms"},
		{"short lifetime", func(x *deskv1.SessionTicket) { x.ExpiresAtMs = x.IssuedAtMs + 59_000 }, "expires_at_ms"},
		{"long lifetime", func(x *deskv1.SessionTicket) { x.ExpiresAtMs = x.IssuedAtMs + 61_000 }, "expires_at_ms"},
		{"negative issue time", func(x *deskv1.SessionTicket) { x.IssuedAtMs, x.ExpiresAtMs = -1, 59_999 }, "issued_at_ms"},
		{"negative expiry", func(x *deskv1.SessionTicket) { x.ExpiresAtMs = -1 }, "expires_at_ms"},
		{"earliest time underflow", func(x *deskv1.SessionTicket) {
			x.IssuedAtMs, x.ExpiresAtMs = math.MinInt64, math.MinInt64+60_000
		}, "issued_at_ms"},
		{"accepted time overflow", func(x *deskv1.SessionTicket) {
			x.IssuedAtMs, x.ExpiresAtMs = math.MaxInt64-60_000, math.MaxInt64
		}, "expires_at_ms"},
		{"replay retention overflow", func(x *deskv1.SessionTicket) {
			x.IssuedAtMs, x.ExpiresAtMs = math.MaxInt64-119_999, math.MaxInt64-59_999
		}, "expires_at_ms"},
	}
	s := testSigner(t)

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			in := validTicket()
			tc.mutate(in)

			_, err := s.Sign(in)
			if err == nil {
				t.Fatal("Sign accepted an invalid ticket")
			}
			if !strings.Contains(err.Error(), tc.want) {
				t.Fatalf("error %q does not mention %q", err, tc.want)
			}
		})
	}
}

func TestKeyIDIsStableForAKey(t *testing.T) {
	a := testSigner(t)
	b := testSigner(t)

	if a.KeyID() == "" || a.KeyID() != b.KeyID() {
		t.Fatalf("key ids differ for the same seed: %q vs %q", a.KeyID(), b.KeyID())
	}
	if len(a.KeyID()) != 16 {
		t.Fatalf("key id %q is not 16 hex characters", a.KeyID())
	}
}

func TestLoadOrCreateSignerPersistsKey(t *testing.T) {
	path := filepath.Join(t.TempDir(), "keys", "nested", "ticket_signing.key")

	first, err := LoadOrCreateSigner(path)
	if err != nil {
		t.Fatalf("first LoadOrCreateSigner: %v", err)
	}
	second, err := LoadOrCreateSigner(path)
	if err != nil {
		t.Fatalf("second LoadOrCreateSigner: %v", err)
	}

	if !first.PublicKey().Equal(second.PublicKey()) {
		t.Fatal("reloading produced a different key")
	}
	if runtime.GOOS != "windows" {
		info, err := os.Stat(path)
		if err != nil {
			t.Fatalf("stat: %v", err)
		}
		if perm := info.Mode().Perm(); perm != 0o600 {
			t.Fatalf("key file mode is %o, want 600", perm)
		}
	}
}

func TestLoadOrCreateSignerConcurrentFirstUse(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "keys", "nested")
	path := filepath.Join(dir, "ticket_signing.key")
	start := make(chan struct{})
	type loadResult struct {
		signer *Signer
		err    error
	}

	const callers = 16
	results := make(chan loadResult, callers)
	for range callers {
		go func() {
			<-start
			signer, err := LoadOrCreateSigner(path)
			results <- loadResult{signer, err}
		}()
	}
	close(start)

	var publicKey ed25519.PublicKey
	for range callers {
		result := <-results
		if result.err != nil {
			t.Errorf("concurrent LoadOrCreateSigner: %v", result.err)
			continue
		}
		if publicKey == nil {
			publicKey = result.signer.PublicKey()
		}
		if !result.signer.PublicKey().Equal(publicKey) {
			t.Error("concurrent callers loaded different keys")
		}
	}

	persisted, err := LoadOrCreateSigner(path)
	if err != nil {
		t.Fatalf("reload: %v", err)
	}
	if !persisted.PublicKey().Equal(publicKey) {
		t.Error("reloading produced a different key from concurrent first use")
	}

	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("read key directory: %v", err)
	}
	if len(entries) != 1 || entries[0].Name() != filepath.Base(path) {
		t.Errorf("key directory = %v, want only the published key", entries)
	}
}

func TestLoadOrCreateSignerReportsDirectorySyncErrors(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("directory syncing is not used on Windows")
	}

	for _, tc := range []struct {
		name      string
		nested    string
		published bool
	}{
		{name: "published key", published: true},
		{name: "new parent directory", nested: filepath.Join("keys", "nested")},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			if err := os.Chmod(dir, 0o300); err != nil {
				t.Fatalf("chmod: %v", err)
			}
			t.Cleanup(func() {
				if err := os.Chmod(dir, 0o700); err != nil {
					t.Errorf("restore directory permissions: %v", err)
				}
			})
			// Permit creating entries while denying the read-open needed for syncing.
			if f, err := os.Open(dir); err == nil {
				f.Close()
				t.Skip("process can open the directory despite its permissions")
			}

			path := filepath.Join(dir, tc.nested, "ticket_signing.key")
			_, err := LoadOrCreateSigner(path)
			if !errors.Is(err, os.ErrPermission) || !strings.Contains(err.Error(), "sync key directory") {
				t.Fatalf("LoadOrCreateSigner = %v, want directory sync permission error", err)
			}

			_, err = os.Stat(path)
			if tc.published && err != nil {
				t.Errorf("stat published signing key: %v", err)
			}
			if !tc.published && !errors.Is(err, os.ErrNotExist) {
				t.Errorf("stat signing key = %v, want a missing key", err)
			}
		})
	}
}

func TestLoadOrCreateSignerRejectsInsecurePermissions(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("Windows file permissions are controlled by ACLs")
	}
	path := filepath.Join(t.TempDir(), "ticket_signing.key")
	if err := os.WriteFile(path, []byte(strings.Repeat("01", ed25519.SeedSize)), 0o600); err != nil {
		t.Fatalf("write: %v", err)
	}
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatalf("chmod: %v", err)
	}

	if _, err := LoadOrCreateSigner(path); err == nil || !strings.Contains(err.Error(), "permissions") {
		t.Fatalf("LoadOrCreateSigner with a 0644 key = %v, want permissions error", err)
	}
}

func TestLoadOrCreateSignerRejectsDirectory(t *testing.T) {
	if _, err := LoadOrCreateSigner(t.TempDir()); err == nil || !strings.Contains(err.Error(), "regular file") {
		t.Fatalf("LoadOrCreateSigner on a directory = %v, want regular file error", err)
	}
}

func TestLoadOrCreateSignerRejectsCorruptFile(t *testing.T) {
	path := filepath.Join(t.TempDir(), "ticket_signing.key")
	if err := os.WriteFile(path, []byte("not hex"), 0o600); err != nil {
		t.Fatalf("write: %v", err)
	}

	if _, err := LoadOrCreateSigner(path); err == nil {
		t.Fatal("LoadOrCreateSigner accepted a corrupt key file")
	}
}

func TestSignAcceptsTimeBoundaries(t *testing.T) {
	for _, tc := range []struct {
		name            string
		issued, expires int64
	}{
		{"Unix epoch", 0, 60_000},
		{"latest replay deadline", math.MaxInt64 - 120_000, math.MaxInt64 - 60_000},
	} {
		t.Run(tc.name, func(t *testing.T) {
			in := validTicket()
			in.IssuedAtMs, in.ExpiresAtMs = tc.issued, tc.expires

			if _, err := testSigner(t).Sign(in); err != nil {
				t.Fatalf("Sign: %v", err)
			}
		})
	}
}

func TestVerifyAuthenticatesBeforeDecoding(t *testing.T) {
	s := testSigner(t)
	raw := []byte{0xFF}
	signed := &deskv1.SignedTicket{
		Ticket:    raw,
		Signature: ed25519.Sign(s.priv, append([]byte(SignContext), raw...)),
	}

	if _, err := Verify(s.PublicKey(), signed); err == nil || !strings.Contains(err.Error(), "unmarshal") {
		t.Fatalf("Verify of signed malformed bytes = %v, want unmarshal error", err)
	}
	signed.Signature[0] ^= 1
	if _, err := Verify(s.PublicKey(), signed); err == nil || !strings.Contains(err.Error(), "bad signature") {
		t.Fatalf("Verify of unsigned malformed bytes = %v, want bad signature error", err)
	}
}

func TestVerifyRejectsInvalidPublicKeyLength(t *testing.T) {
	s := testSigner(t)
	signed, err := s.Sign(validTicket())
	if err != nil {
		t.Fatalf("Sign: %v", err)
	}

	if _, err := Verify(ed25519.PublicKey{1}, signed); err == nil {
		t.Fatal("Verify accepted an invalid public key length")
	}
}
