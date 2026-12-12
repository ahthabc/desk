package control

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"crypto/subtle"
	"encoding/base64"
	"errors"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/pquerna/otp/totp"
	"golang.org/x/crypto/argon2"
)

const phcPrefix = "$argon2id$v=19$m=19456,t=2,p=1$"

func derive(password string, salt []byte) []byte {
	return argon2.IDKey([]byte(password), salt, 2, 19*1024, 1, 32)
}

func hashPassword(password string) (string, error) {
	if len(password) < 12 || len(password) > 128 {
		return "", errors.New("password must be 12–128 bytes")
	}
	if !utf8.ValidString(password) {
		return "", errors.New("password must be valid UTF-8")
	}
	salt := make([]byte, 16)
	if _, err := rand.Read(salt); err != nil {
		return "", err
	}
	enc := base64.RawStdEncoding
	return phcPrefix + enc.EncodeToString(salt) + "$" + enc.EncodeToString(derive(password, salt)), nil
}

func verifyPassword(encoded, password string) bool {
	// 参数仅接受已支持的固定组合，避免损坏的记录要求任意内存。
	raw, prefix := strings.CutPrefix(encoded, phcPrefix)
	a, b, ok := strings.Cut(raw, "$")
	enc := base64.RawStdEncoding.Strict()
	// Strict 仍会跳过 CR/LF，解码前先核对无填充编码长度。
	if !prefix || !ok || len(a) != enc.EncodedLen(16) || len(b) != enc.EncodedLen(32) || len(password) > 128 {
		return false
	}
	salt, e1 := enc.DecodeString(a)
	hash, e2 := enc.DecodeString(b)
	if e1 != nil || e2 != nil || len(salt) != 16 || len(hash) != 32 {
		return false
	}
	return subtle.ConstantTimeCompare(derive(password, salt), hash) == 1
}

func totpCipher(key [32]byte) (cipher.AEAD, error) {
	block, err := aes.NewCipher(key[:])
	if err != nil {
		return nil, err
	}
	return cipher.NewGCMWithRandomNonce(block)
}

func sealTOTP(key [32]byte, userID, secret string) (string, error) {
	a, err := totpCipher(key)
	if err != nil {
		return "", err
	}
	raw := a.Seal(nil, nil, []byte(secret), []byte("desk-totp-v1:"+userID))
	return base64.RawStdEncoding.EncodeToString(raw), nil
}

func openTOTP(key [32]byte, userID, encrypted string) (string, error) {
	a, err := totpCipher(key)
	if err != nil {
		return "", err
	}
	raw, err := base64.RawStdEncoding.DecodeString(encrypted)
	if err != nil {
		return "", err
	}
	secret, err := a.Open(nil, nil, raw, []byte("desk-totp-v1:"+userID))
	return string(secret), err
}

// 返回真实匹配的时间步，供消费挑战的同一事务防重放。
func totpStep(secret, code string, nowMS, last int64) (int64, bool) {
	for _, offset := range []int64{0, -1, 1} {
		step := nowMS/30_000 + offset
		if step < 0 {
			continue
		}
		want, err := totp.GenerateCode(secret, time.Unix(step*30, 0))
		if err == nil && subtle.ConstantTimeCompare([]byte(code), []byte(want)) == 1 {
			return step, step > last
		}
	}
	return 0, false
}
