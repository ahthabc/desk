package control

import (
	"fmt"
	"gorm.io/gorm"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"testing"
)

// 非 SQLite 测试只连接脚本新建的本机临时库，拒绝传入任意生产 DSN。
func testDB(t *testing.T) *gorm.DB {
	t.Helper()
	driver := os.Getenv("DESK_TEST_DRIVER")
	dsn := filepath.Join(t.TempDir(), "desk test.db")
	if driver == "" {
		driver = "sqlite"
	}
	if driver != "sqlite" {
		port, pw, name := os.Getenv("DESK_TEST_PORT"), os.Getenv("DESK_TEST_PASSWORD"), os.Getenv("DESK_TEST_DATABASE")
		if !regexp.MustCompile("^[0-9]{1,5}$").MatchString(port) || !regexp.MustCompile("^desk_test_[a-f0-9]{16}$").MatchString(name) || !regexp.MustCompile("^[a-f0-9]{32}$").MatchString(pw) {
			t.Fatal("use scripts/test-db.sh")
		}
		switch driver {
		case "postgres":
			dsn = fmt.Sprintf("host=127.0.0.1 port=%s user=desk password=%s dbname=%s sslmode=disable", port, pw, name)
		case "mysql":
			dsn = fmt.Sprintf("desk:%s@tcp(127.0.0.1:%s)/%s?parseTime=true&charset=utf8mb4", pw, port, name)
		default:
			t.Fatal("unknown DESK_TEST_DRIVER")
		}
	}
	db, err := OpenDatabase(driver, dsn, true)
	if err != nil {
		t.Fatal(err)
	}
	pool, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if driver != "sqlite" {
			for _, model := range []any{&Session{}, &AdminAuditLog{}, &Challenge{}, &RefreshToken{}, &Policy{}, &EnrollmentToken{}, &DeviceGroupMember{}, &UserGroupMember{}, &UserGroup{}, &DeviceGroup{}, &Device{}, &DeletedDesktopKey{}, &User{}, &Setting{}} {
				if err := db.Session(&gorm.Session{AllowGlobalUpdate: true}).Delete(model).Error; err != nil {
					t.Error(err)
				}
			}
		}
		if err := pool.Close(); err != nil {
			t.Error(err)
		}
	})
	return db
}
func TestStoreURI(t *testing.T) {
	for _, p := range []string{"C:/desk/a #?.db", "/var/desk/a #?.db"} {
		u, err := url.Parse(sqliteURI(p))
		want := p
		if p[0] != '/' {
			want = "/" + p
		}
		if err != nil || u.Host != "" || u.Path != want || u.Fragment != "" || len(u.Query()["_pragma"]) != 2 {
			t.Fatal(u, err)
		}
	}
}

func TestStore(t *testing.T) {
	db := testDB(t)
	if v, err := requireTOTP(db); !v || err != nil {
		t.Fatal(v, err)
	}
	if err := db.Model(&Setting{Key: "require_totp"}).Update("value", "false").Error; err != nil {
		t.Fatal(err)
	}
	if err := migrate(db, true); err != nil {
		t.Fatal(err)
	}
	if v, err := requireTOTP(db); v || err != nil {
		t.Fatal(v, err)
	}
	if db.Name() == "sqlite" {
		var mode string
		var timeout int
		if db.Raw("PRAGMA journal_mode").Scan(&mode).Error != nil || mode != "wal" {
			t.Fatal(mode)
		}
		if db.Raw("PRAGMA busy_timeout").Scan(&timeout).Error != nil || timeout != 5000 {
			t.Fatal(timeout)
		}
	}
}
