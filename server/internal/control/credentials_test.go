package control

import (
	"strings"
	"testing"
)

func TestPasswordFormat(t *testing.T) {
	const password = "correct-horse"
	a, err := hashPassword(password)
	if err != nil {
		t.Fatal(err)
	}
	b, err := hashPassword(password)
	if err != nil || a == b || !strings.HasPrefix(a, "$argon2id$v=19$m=19456,t=2,p=1$") || !verifyPassword(a, password) {
		t.Fatal("salt or PHC format")
	}
	if verifyPassword(a, "wrong") || verifyPassword("bad", password) || verifyPassword(a+"x", password) {
		t.Fatal("malformed password hash accepted")
	}
	for _, n := range []int{11, 12, 128, 129} {
		_, err := hashPassword(strings.Repeat("a", n))
		if (err == nil) != (n == 12 || n == 128) {
			t.Fatalf("length %d: %v", n, err)
		}
	}
}

func TestEncryptedTOTP(t *testing.T) {
	var key [32]byte
	const secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
	a, err := sealTOTP(key, "u1", secret)
	if err != nil {
		t.Fatal(err)
	}
	b, err := sealTOTP(key, "u1", secret)
	if err != nil || a == b || strings.Contains(a, secret) {
		t.Fatal("nonce or encryption")
	}
	if got, err := openTOTP(key, "u1", a); err != nil || got != secret {
		t.Fatal("round trip", err)
	}
	if _, err := openTOTP(key, "u2", a); err == nil {
		t.Fatal("AAD not checked")
	}
	if _, err := openTOTP(key, "u1", a[2:]); err == nil {
		t.Fatal("tampered ciphertext")
	}
	// RFC 6238 附录 B，SHA-1 测试向量 94287082 的末六位。
	if step, ok := totpStep(secret, "287082", 59_000, 0); !ok || step != 1 {
		t.Fatal("valid TOTP")
	}
	for _, tc := range [][2]int64{{59_000, 1}, {90_000, 0}} {
		if _, ok := totpStep(secret, "287082", tc[0], tc[1]); ok {
			t.Fatal("old TOTP accepted")
		}
	}
}
