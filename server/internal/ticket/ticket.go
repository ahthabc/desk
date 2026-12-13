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
	"io"
	"math"
	"os"
	"path/filepath"
	"runtime"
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

// LoadOrCreateSigner 从 path 读取签名密钥。文件不存在时生成并原子发布新密钥。
// 文件内容是种子的十六进制。在 POSIX 系统上，密钥文件的权限必须为 0600。
func LoadOrCreateSigner(path string) (*Signer, error) {
	signer, err := LoadSigner(path)
	if errors.Is(err, os.ErrNotExist) {
		return createSigner(path)
	}
	return signer, err
}

// LoadSigner 从已有的普通文件读取签名密钥。
func LoadSigner(path string) (*Signer, error) {
	// 先排除管道等特殊文件，打开后再次检查实际读取的文件。
	info, err := os.Lstat(path)
	if err != nil {
		return nil, fmt.Errorf("ticket: stat signing key: %w", err)
	}
	if !info.Mode().IsRegular() {
		return nil, errors.New("ticket: signing key must be a regular file")
	}

	f, err := os.Open(path)
	if err != nil {
		return nil, fmt.Errorf("ticket: open signing key: %w", err)
	}
	defer f.Close()

	opened, err := f.Stat()
	if err != nil {
		return nil, fmt.Errorf("ticket: stat open signing key: %w", err)
	}
	if !opened.Mode().IsRegular() || !os.SameFile(info, opened) {
		return nil, errors.New("ticket: signing key must be a regular file")
	}
	if runtime.GOOS != "windows" && opened.Mode().Perm() != 0o600 {
		return nil, fmt.Errorf("ticket: signing key permissions must be 0600, got %04o", opened.Mode().Perm())
	}
	raw, err := io.ReadAll(f)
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
	dir := filepath.Dir(path)
	if err := EnsureKeyDirectory(dir); err != nil {
		return nil, err
	}
	f, err := os.CreateTemp(dir, ".ticket-signing-*")
	if err != nil {
		return nil, fmt.Errorf("ticket: create temporary signing key: %w", err)
	}
	tempPath := f.Name()
	defer func() {
		if tempPath != "" {
			os.Remove(tempPath)
		}
	}()
	defer f.Close()

	if runtime.GOOS != "windows" {
		if err := f.Chmod(0o600); err != nil {
			return nil, fmt.Errorf("ticket: set signing key permissions: %w", err)
		}
	}
	if _, err := f.WriteString(hex.EncodeToString(seed) + "\n"); err != nil {
		return nil, fmt.Errorf("ticket: write signing key: %w", err)
	}
	if err := f.Sync(); err != nil {
		return nil, fmt.Errorf("ticket: sync signing key: %w", err)
	}
	if err := f.Close(); err != nil {
		return nil, fmt.Errorf("ticket: close signing key: %w", err)
	}

	// 硬链接在最终路径上一次性发布完整文件，已存在的密钥会保留。
	linkErr := os.Link(tempPath, path)
	if linkErr != nil && !errors.Is(linkErr, os.ErrExist) {
		return nil, fmt.Errorf("ticket: publish signing key: %w", linkErr)
	}
	// 在同步目录前尝试移除临时名称，只保留发布后的密钥路径。
	if err := os.Remove(tempPath); err == nil {
		tempPath = ""
	}
	if runtime.GOOS != "windows" {
		if err := syncKeyDirectory(dir); err != nil {
			return nil, err
		}
	}
	if linkErr != nil {
		return LoadSigner(path)
	}
	return NewSignerFromSeed(seed)
}

// EnsureKeyDirectory 创建缺失的密钥目录，并同步 Unix 上新建目录的父目录。
func EnsureKeyDirectory(dir string) error {
	if runtime.GOOS == "windows" {
		if err := os.MkdirAll(dir, 0o700); err != nil {
			return fmt.Errorf("ticket: create key directory: %w", err)
		}
		return nil
	}
	info, err := os.Stat(dir)
	if err == nil {
		if info.IsDir() {
			return nil
		}
		return fmt.Errorf("ticket: create key directory %s: %w", dir, os.ErrExist)
	}
	parent := filepath.Dir(dir)
	if !errors.Is(err, os.ErrNotExist) || parent == dir {
		return fmt.Errorf("ticket: create key directory: %w", err)
	}
	if err := EnsureKeyDirectory(parent); err != nil {
		return err
	}
	// 先打开父目录，避免打开失败后留下未经同步的目录项。
	f, err := os.Open(parent)
	if err != nil {
		return fmt.Errorf("ticket: sync key directory: %w", err)
	}
	defer f.Close()

	mkdirErr := os.Mkdir(dir, 0o700)
	if mkdirErr != nil {
		if !errors.Is(mkdirErr, os.ErrExist) {
			return fmt.Errorf("ticket: create key directory: %w", mkdirErr)
		}
		// 并发创建同一目录时也同步其目录项。
		info, err := os.Stat(dir)
		if err != nil || !info.IsDir() {
			return fmt.Errorf("ticket: create key directory: %w", mkdirErr)
		}
	}
	if err := f.Sync(); err != nil {
		if mkdirErr == nil {
			// 只尝试删除本次创建且仍为空的目录。
			_ = os.Remove(dir)
		}
		return fmt.Errorf("ticket: sync key directory: %w", err)
	}
	return nil
}

func syncKeyDirectory(dir string) error {
	f, err := os.Open(dir)
	if err != nil {
		return fmt.Errorf("ticket: sync key directory: %w", err)
	}
	defer f.Close()
	if err := f.Sync(); err != nil {
		return fmt.Errorf("ticket: sync key directory: %w", err)
	}
	return nil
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
	if id := t.GetDesktopId(); id != "" {
		if _, err := hex.DecodeString(id); err != nil || len(id) != 32 || id != strings.ToLower(id) {
			return errors.New("ticket: invalid desktop_id")
		}
	}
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
