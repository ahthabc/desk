// Package ticket 管理票据签名密钥，并对会话票据签名和验签。
// 票据格式见设计 4.5 节。
package ticket

import (
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"strings"

	"google.golang.org/protobuf/proto"

	deskv1 "desk/server/internal/pb/desk/v1"
)

// SignContext 是签名时拼在票据字节前面的固定前缀，防止签名被挪用到其他用途。
const SignContext = "desk-ticket-v1"

const (
	ticketIDSize      = 16
	pubkeySize        = ed25519.PublicKeySize
	ticketLifetimeMs  = 60_000
	replayRetentionMs = 60_000
)

// Signer 持有一把票据签名私钥。
type Signer struct {
	keyID string
	priv  ed25519.PrivateKey
}

// NewSignerFromSeed 由 32 字节种子构造 Signer。
func NewSignerFromSeed(seed []byte) (*Signer, error) {
	if len(seed) != ed25519.SeedSize {
		return nil, fmt.Errorf("ticket: seed must be %d bytes, got %d", ed25519.SeedSize, len(seed))
	}
	priv := ed25519.NewKeyFromSeed(seed)
	return &Signer{keyID: KeyID(priv.Public().(ed25519.PublicKey)), priv: priv}, nil
}

// LoadOrCreateSigner 从 path 读取签名密钥；文件不存在时生成一把新的并写入。
// 文件内容是种子的十六进制，权限 0600。
func LoadOrCreateSigner(path string) (*Signer, error) {
	raw, err := os.ReadFile(path)
	if errors.Is(err, os.ErrNotExist) {
		return createSigner(path)
	}
	if err != nil {
		return nil, fmt.Errorf("ticket: read signing key: %w", err)
	}
	seed, err := hex.DecodeString(strings.TrimSpace(string(raw)))
	if err != nil {
		return nil, fmt.Errorf("ticket: signing key file %s is not hex: %w", path, err)
	}
	return NewSignerFromSeed(seed)
}

func createSigner(path string) (*Signer, error) {
	seed := make([]byte, ed25519.SeedSize)
	if _, err := rand.Read(seed); err != nil {
		return nil, fmt.Errorf("ticket: generate signing key: %w", err)
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return nil, fmt.Errorf("ticket: create key directory: %w", err)
	}
	// O_EXCL：如果另一个进程抢先创建了文件，这里报错而不是覆盖它。
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return nil, fmt.Errorf("ticket: create signing key file: %w", err)
	}
	if _, err := f.WriteString(hex.EncodeToString(seed) + "\n"); err != nil {
		f.Close()
		return nil, fmt.Errorf("ticket: write signing key: %w", err)
	}
	if err := f.Close(); err != nil {
		return nil, fmt.Errorf("ticket: close signing key file: %w", err)
	}
	return NewSignerFromSeed(seed)
}

// KeyID 由公钥算出密钥编号：SHA-256 的前 8 字节，十六进制。
func KeyID(pub ed25519.PublicKey) string {
	sum := sha256.Sum256(pub)
	return hex.EncodeToString(sum[:8])
}

// KeyID 返回这把密钥的编号。
func (s *Signer) KeyID() string { return s.keyID }

// PublicKey 返回公钥。设备入网时拿到它，此后只信任这把公钥签出的票据。
func (s *Signer) PublicKey() ed25519.PublicKey {
	return s.priv.Public().(ed25519.PublicKey)
}

// Sign 检查票据字段，填入 key_id，然后签名。传入的票据不会被修改。
func (s *Signer) Sign(t *deskv1.SessionTicket) (*deskv1.SignedTicket, error) {
	if err := validate(t); err != nil {
		return nil, err
	}
	c := proto.Clone(t).(*deskv1.SessionTicket)
	c.KeyId = s.keyID
	return signRaw(s.priv, c)
}

// signRaw 不做任何检查，直接序列化并签名。测试向量用它构造不合规的票据。
func signRaw(priv ed25519.PrivateKey, t *deskv1.SessionTicket) (*deskv1.SignedTicket, error) {
	raw, err := proto.MarshalOptions{Deterministic: true}.Marshal(t)
	if err != nil {
		return nil, fmt.Errorf("ticket: marshal: %w", err)
	}
	return &deskv1.SignedTicket{
		Ticket:    raw,
		Signature: ed25519.Sign(priv, signingInput(raw)),
	}, nil
}

// Verify 先对票据的原始字节验签，通过之后才解析。
func Verify(pub ed25519.PublicKey, st *deskv1.SignedTicket) (*deskv1.SessionTicket, error) {
	if len(pub) != ed25519.PublicKeySize || !ed25519.Verify(pub, signingInput(st.GetTicket()), st.GetSignature()) {
		return nil, errors.New("ticket: bad signature")
	}
	var t deskv1.SessionTicket
	if err := proto.Unmarshal(st.GetTicket(), &t); err != nil {
		return nil, fmt.Errorf("ticket: unmarshal: %w", err)
	}
	return &t, nil
}

func signingInput(raw []byte) []byte {
	out := make([]byte, 0, len(SignContext)+len(raw))
	out = append(out, SignContext...)
	return append(out, raw...)
}

func validate(t *deskv1.SessionTicket) error {
	issuedAt, expiresAt := t.GetIssuedAtMs(), t.GetExpiresAtMs()
	switch {
	case len(t.GetTicketId()) != ticketIDSize:
		return fmt.Errorf("ticket: ticket_id must be %d bytes", ticketIDSize)
	case t.GetSessionId() == "":
		return errors.New("ticket: session_id is empty")
	case t.GetUserId() == "":
		return errors.New("ticket: user_id is empty")
	case len(t.GetControllerPubkey()) != pubkeySize:
		return fmt.Errorf("ticket: controller_pubkey must be %d bytes", pubkeySize)
	case t.GetDeviceId() == "":
		return errors.New("ticket: device_id is empty")
	case t.GetPermission() != deskv1.Permission_PERMISSION_VIEW &&
		t.GetPermission() != deskv1.Permission_PERMISSION_CONTROL:
		return errors.New("ticket: permission must be VIEW or CONTROL")
	case issuedAt < 0:
		// 非负的签发时间减去 30 秒不会下溢。
		return errors.New("ticket: issued_at_ms must be nonnegative")
	case expiresAt < 0:
		return errors.New("ticket: expires_at_ms must be nonnegative")
	case expiresAt > math.MaxInt64-replayRetentionMs:
		// 给防重放清理留出 60 秒也能覆盖过期后的 30 秒时钟偏差。
		return errors.New("ticket: expires_at_ms leaves no room for replay retention")
	case expiresAt-issuedAt != ticketLifetimeMs:
		return fmt.Errorf("ticket: expires_at_ms must be %d ms after issued_at_ms", ticketLifetimeMs)
	}
	return nil
}
