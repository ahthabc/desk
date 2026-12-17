package control

import (
	"errors"
	"gorm.io/driver/mysql"
	"gorm.io/driver/postgres"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
	_ "modernc.org/sqlite"
	"net/url"
	"path/filepath"
	"strconv"
)

func sqliteURI(path string) string {
	if len(path) > 2 && path[1] == ':' && path[2] == '/' {
		path = "/" + path
	}
	u := url.URL{Scheme: "file", Path: path}
	u.RawQuery = url.Values{"_pragma": {"busy_timeout(5000)", "journal_mode(WAL)"}}.Encode()
	return u.String()
}

func OpenDatabase(driver, dsn string, initialTOTP bool) (*gorm.DB, error) {
	var d gorm.Dialector
	if dsn == "" {
		return nil, errors.New("empty database connection")
	}
	switch driver {
	case "sqlite":
		path, err := filepath.Abs(dsn)
		if err != nil {
			return nil, err
		}
		d = sqlite.New(sqlite.Config{DriverName: "sqlite", DSN: sqliteURI(filepath.ToSlash(path))})
	case "mysql":
		d = mysql.Open(dsn)
	case "postgres":
		d = postgres.Open(dsn)
	default:
		return nil, errors.New("unsupported database")
	}
	db, err := gorm.Open(d, &gorm.Config{Logger: logger.Default.LogMode(logger.Silent), TranslateError: true})
	if err != nil {
		return nil, errors.New("cannot open database")
	}
	sqlDB, err := db.DB()
	if err != nil {
		return nil, err
	}
	if driver == "sqlite" {
		sqlDB.SetMaxOpenConns(1)
	}
	if err = migrate(db, initialTOTP); err != nil {
		sqlDB.Close()
		return nil, err
	}
	return db, nil
}

func migrate(db *gorm.DB, initial bool) error {
	if err := db.AutoMigrate(&User{}, &RefreshToken{}, &Challenge{}, &UserGroup{}, &UserGroupMember{},
		&Device{}, &DeletedDesktopKey{}, &DeviceGroup{}, &DeviceGroupMember{}, &EnrollmentToken{}, &Policy{}, &AdminAuditLog{}, &Session{}, &SessionFact{}, &Setting{}); err != nil {
		return err
	}
	row := Setting{Key: "require_totp", Value: strconv.FormatBool(initial)}
	return db.Where(&Setting{Key: row.Key}).FirstOrCreate(&row).Error
}

func setRequireTOTP(db *gorm.DB, required bool) error {
	return db.Save(&Setting{Key: "require_totp", Value: strconv.FormatBool(required)}).Error
}

func requireTOTP(db *gorm.DB) (bool, error) {
	var row Setting
	if err := db.First(&row, &Setting{Key: "require_totp"}).Error; err != nil {
		return false, err
	}
	return strconv.ParseBool(row.Value)
}
