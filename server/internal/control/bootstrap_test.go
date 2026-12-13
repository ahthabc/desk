package control

import (
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"gorm.io/gorm"
)

func TestInitAdmin(t *testing.T) {
	db := testDB(t)
	if err := InitAdmin(db, "Root", testPassword); err != nil {
		t.Fatal(err)
	}
	if err := InitAdmin(db, "other", testPassword); err == nil {
		t.Fatal("second init")
	}
	var users []User
	if db.Find(&users).Error != nil || len(users) != 1 || users[0].Role != "super_admin" || users[0].Username != "root" || !verifyPassword(users[0].PasswordHash, testPassword) {
		t.Fatal("wrong bootstrap account")
	}
}

func TestInitAdminTOTPTransaction(t *testing.T) {
	db := testDB(t)
	reject := errors.New("reject user insert")
	if err := db.Callback().Create().Before("gorm:create").Register("test:reject_user", func(tx *gorm.DB) {
		if _, ok := tx.Statement.Dest.(*User); ok {
			tx.AddError(reject)
		}
	}); err != nil {
		t.Fatal(err)
	}
	if err := InitAdminWithTOTP(db, "root", testPassword, false); !errors.Is(err, reject) {
		t.Fatal("expected user insert failure", err)
	}
	if required, err := requireTOTP(db); err != nil || !required {
		t.Fatal("failed insert changed TOTP setting", err)
	}
	if err := db.Callback().Create().Remove("test:reject_user"); err != nil {
		t.Fatal(err)
	}
	if err := InitAdminWithTOTP(db, "root", testPassword, false); err != nil {
		t.Fatal(err)
	}
	if err := InitAdminWithTOTP(db, "other", testPassword, true); err == nil {
		t.Fatal("second init succeeded")
	}
	if required, err := requireTOTP(db); err != nil || required {
		t.Fatal("expected TOTP setting from successful init", err)
	}
}

func TestKeyRecovery(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "instance", "data")
	c := Config{DataDir: dir, RequireTOTP: true, Origin: "https://desk.test"}
	c.Database.Driver = "sqlite"
	c.Database.DSN = filepath.Join(dir, "desk.db")
	s, err := OpenServer(c, true)
	if err != nil {
		t.Fatal(err)
	}
	if err = InitAdmin(s.DB, "root", testPassword); err != nil {
		t.Fatal(err)
	}
	pool, _ := s.DB.DB()
	pool.Close()
	// 恢复时可能通过文本编辑器或命令行写入，不能改变实际密钥。
	for name, suffix := range map[string]string{"master.key": "\n", "jwt.key": "\r\n"} {
		p := filepath.Join(dir, name)
		raw, err := os.ReadFile(p)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte(" \t"+string(raw)+suffix), 0600); err != nil {
			t.Fatal(err)
		}
	}
	reopened, err := OpenServer(c, false)
	if err != nil {
		t.Fatal(err)
	}
	if s.Master != reopened.Master || s.JWT != reopened.JWT || s.Signer.KeyID() != reopened.Signer.KeyID() {
		t.Fatal("replaced an existing key")
	}
	pool, _ = reopened.DB.DB()
	pool.Close()
	for _, name := range []string{"ticket.key", "jwt.key", "master.key"} {
		p := filepath.Join(dir, name)
		if err = os.Rename(p, p+".backup"); err != nil {
			t.Fatal(err)
		}
		if _, err = OpenServer(c, false); err == nil {
			t.Fatal("silently recreated", name)
		}
		if _, err = os.Stat(p); !os.IsNotExist(err) {
			t.Fatal("key should be absent")
		}
		if err = os.Rename(p+".backup", p); err != nil {
			t.Fatal(err)
		}
	}
	t.Run("initialized database with no users", func(t *testing.T) {
		db, err := OpenDatabase(c.Database.Driver, c.Database.DSN, c.RequireTOTP)
		if err != nil {
			t.Fatal(err)
		}
		dbPool, err := db.DB()
		if err != nil {
			t.Fatal(err)
		}
		defer dbPool.Close()
		if err := db.Where("username = ?", "root").Delete(&User{}).Error; err != nil {
			t.Fatal(err)
		}
		p := filepath.Join(dir, "master.key")
		if err := os.Rename(p, p+".backup"); err != nil {
			t.Fatal(err)
		}
		opened, err := OpenServer(c, true)
		if err == nil {
			pool, _ := opened.DB.DB()
			pool.Close()
			t.Error("accepted initialization of a previously initialized database")
		}
		if _, err := os.Lstat(p); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("key must remain missing: %v", err)
		}
	})
}

func TestOpenServerReportsParentDirectorySyncFailure(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("directory syncing is not used on Windows")
	}
	parent := t.TempDir()
	if err := os.Chmod(parent, 0300); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.Chmod(parent, 0700); err != nil {
			t.Error(err)
		}
	})
	// Creating an entry requires write and search access, while opening the
	// parent for sync also requires read access.
	if f, err := os.Open(parent); err == nil {
		f.Close()
		t.Skip("process can open the parent directory despite its permissions")
	}
	c := Config{DataDir: filepath.Join(parent, "instance", "data")}
	c.Database.Driver = "sqlite"
	c.Database.DSN = filepath.Join(c.DataDir, "desk.db")
	for attempt := 1; attempt <= 2; attempt++ {
		opened, err := OpenServer(c, true)
		if err == nil {
			pool, _ := opened.DB.DB()
			pool.Close()
		}
		if !errors.Is(err, os.ErrPermission) || !strings.Contains(err.Error(), "sync key directory") {
			t.Errorf("OpenServer attempt %d = %v, want parent directory sync permission error", attempt, err)
		}
		for _, name := range []string{"desk.db", "master.key", "jwt.key", "ticket.key"} {
			if _, err := os.Lstat(filepath.Join(c.DataDir, name)); !errors.Is(err, os.ErrNotExist) {
				t.Errorf("stat %s after attempt %d = %v, want missing file", name, attempt, err)
			}
		}
	}
}

func TestOpenServerRejectsTicketKeySymlink(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "data")
	c := Config{DataDir: dir}
	c.Database.Driver = "sqlite"
	c.Database.DSN = filepath.Join(dir, "desk.db")
	s, err := OpenServer(c, true)
	if err != nil {
		t.Fatal(err)
	}
	pool, err := s.DB.DB()
	if err != nil {
		t.Fatal(err)
	}
	if err := InitAdmin(s.DB, "root", testPassword); err != nil {
		t.Fatal(err)
	}
	if err := pool.Close(); err != nil {
		t.Fatal(err)
	}
	p := filepath.Join(dir, "ticket.key")
	if err := os.Rename(p, p+".backup"); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(p+".backup", p); err != nil {
		if runtime.GOOS == "windows" {
			t.Skipf("symlinks unavailable: %v", err)
		}
		t.Fatal(err)
	}
	opened, err := OpenServer(c, false)
	if err == nil {
		pool, _ := opened.DB.DB()
		pool.Close()
		t.Fatal("accepted a symbolic link for the ticket key")
	}
}

func TestOpenServerRejectsDataDirectoryWithoutOwnerAccess(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("Unix permission bits")
	}
	dir := t.TempDir()
	if err := os.Chmod(dir, 0300); err != nil {
		t.Fatal(err)
	}
	defer os.Chmod(dir, 0700)
	c := Config{DataDir: dir}
	c.Database.Driver = "sqlite"
	c.Database.DSN = filepath.Join(dir, "desk.db")
	if _, err := OpenServer(c, true); err == nil || err.Error() != "use a private data directory (0700)" {
		t.Fatalf("expected error for non-0700 data directory, got %v", err)
	}
	if _, err := os.Lstat(c.Database.DSN); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("database should not exist: %v", err)
	}
}

func TestSecretFileRejectsMalformedKeys(t *testing.T) {
	path := filepath.Join(t.TempDir(), "master.key")
	key := strings.Repeat("ab", 32)
	for i, raw := range []string{
		"\n", key[:63] + "\n", key + "0", key[:32] + " " + key[32:], key[:63] + "z",
		key + "\ntrailing", key + strings.Repeat(" ", 4096) + "trailing",
	} {
		if err := os.WriteFile(path, []byte(raw), 0600); err != nil {
			t.Fatal(err)
		}
		if _, err := secretFile(path, false); err == nil {
			t.Errorf("accepted malformed key, case %d", i)
		}
	}
}
