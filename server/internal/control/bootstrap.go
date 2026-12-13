package control

import (
	"bytes"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"

	"desk/server/internal/ticket"
	"gorm.io/gorm"
)

const adminInitializedSetting = "admin_initialized"

// InitAdmin 保留数据库现有的 TOTP 设置。
func InitAdmin(db *gorm.DB, username, password string) error {
	return initAdmin(db, username, password, nil)
}

// InitAdminWithTOTP 在首次成功初始化时写入当次配置，覆盖空库迁移的临时值。
func InitAdminWithTOTP(db *gorm.DB, username, password string, required bool) error {
	return initAdmin(db, username, password, &required)
}

func initAdmin(db *gorm.DB, username, password string, required *bool) error {
	name, err := normalizeUsername(username)
	if err != nil {
		return err
	}
	hash, err := hashPassword(password)
	if err != nil {
		return err
	}
	return db.Transaction(func(tx *gorm.DB) error {
		var count int64
		if err := tx.Model(&User{}).Count(&count).Error; err != nil {
			return err
		}
		if count != 0 {
			return errors.New("administrator already initialized")
		}
		if err := tx.Create(&Setting{Key: adminInitializedSetting, Value: "true"}).Error; err != nil {
			return err
		}
		if required != nil {
			if err := setRequireTOTP(tx, *required); err != nil {
				return err
			}
		}
		return tx.Create(&User{ID: randomID(), Username: name, Role: "super_admin", PasswordHash: hash, Version: 1}).Error
	})
}

// 首次初始化时只发布完整的随机密钥。重启时丢失或损坏必须显式恢复。
func secretFile(path string, create bool) ([32]byte, error) {
	var key [32]byte
	info, err := os.Lstat(path)
	if os.IsNotExist(err) && create {
		if err = publishSecret(path); err != nil && !errors.Is(err, os.ErrExist) {
			return key, err
		}
		info, err = os.Lstat(path)
	}
	if err != nil {
		return key, err
	}
	if !info.Mode().IsRegular() {
		return key, errors.New("expected a regular key file")
	}
	f, err := os.Open(path)
	if err != nil {
		return key, err
	}
	defer f.Close()
	opened, err := f.Stat()
	if err != nil {
		return key, err
	}
	if !opened.Mode().IsRegular() || !os.SameFile(info, opened) {
		return key, errors.New("key file changed while opening")
	}
	if runtime.GOOS != "windows" && opened.Mode().Perm() != 0600 {
		return key, errors.New("bad key file permissions")
	}
	// 允许恢复工具写入首尾空白。多读一字节，避免把截断后的前缀当作完整密钥。
	const maxKeyFileSize = 4096
	data, err := io.ReadAll(io.LimitReader(f, maxKeyFileSize+1))
	if err != nil {
		return key, err
	}
	if len(data) > maxKeyFileSize {
		return key, errors.New("bad key file size")
	}
	data = bytes.TrimSpace(data)
	if len(data) != hex.EncodedLen(len(key)) {
		return key, errors.New("bad key file size")
	}
	if _, err = hex.Decode(key[:], data); err != nil {
		return [32]byte{}, errors.New("bad key file encoding")
	}
	return key, nil
}

func publishSecret(path string) error {
	dir := filepath.Dir(path)
	f, err := os.CreateTemp(dir, ".secret-*")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name())
	defer f.Close()
	if runtime.GOOS != "windows" {
		if err := f.Chmod(0600); err != nil {
			return err
		}
	}
	var key [32]byte
	rand.Read(key[:])
	if _, err = f.WriteString(hex.EncodeToString(key[:])); err != nil {
		return err
	}
	if err = f.Sync(); err != nil {
		return err
	}
	if err = f.Close(); err != nil {
		return err
	}
	linkErr := os.Link(f.Name(), path)
	if linkErr != nil && !errors.Is(linkErr, os.ErrExist) {
		return linkErr
	}
	if err = os.Remove(f.Name()); err != nil {
		return err
	}
	if runtime.GOOS != "windows" {
		d, err := os.Open(dir)
		if err != nil {
			return err
		}
		defer d.Close()
		if err := d.Sync(); err != nil {
			return err
		}
	}
	return linkErr
}

func OpenServer(c Config, init bool) (*Server, error) {
	if init {
		if err := ticket.EnsureKeyDirectory(c.DataDir); err != nil {
			return nil, err
		}
	}
	info, err := os.Lstat(c.DataDir)
	if err != nil || !info.IsDir() || runtime.GOOS != "windows" && info.Mode().Perm() != 0700 {
		return nil, errors.New("use a private data directory (0700)")
	}
	db, err := OpenDatabase(c.Database.Driver, c.Database.DSN, c.RequireTOTP)
	if err != nil {
		return nil, err
	}
	ready := false
	defer func() {
		if !ready {
			pool, _ := db.DB()
			_ = pool.Close()
		}
	}()
	var n int64
	if err = db.Model(&User{}).Count(&n).Error; err != nil {
		return nil, err
	}
	if init != (n == 0) {
		return nil, errors.New("run admin init exactly once before serve")
	}
	if init {
		if err := db.Model(&Setting{}).Where(&Setting{Key: adminInitializedSetting}).Count(&n).Error; err != nil {
			return nil, err
		}
		if n != 0 {
			return nil, errors.New("administrator already initialized")
		}
	}
	master, err := secretFile(filepath.Join(c.DataDir, "master.key"), init)
	if err != nil {
		return nil, fmt.Errorf("load master key: %w", err)
	}
	jwt, err := secretFile(filepath.Join(c.DataDir, "jwt.key"), init)
	if err != nil {
		return nil, fmt.Errorf("load JWT key: %w", err)
	}
	if master == jwt {
		return nil, errors.New("master and JWT keys must differ")
	}
	path := filepath.Join(c.DataDir, "ticket.key")
	loadSigner := ticket.LoadSigner
	if init {
		loadSigner = ticket.LoadOrCreateSigner
	}
	signer, err := loadSigner(path)
	if err != nil {
		return nil, err
	}
	ready = true
	s := NewServer(db, signer, master, jwt, c.Origin)
	s.TrustedProxy = c.TrustedProxy
	s.relaySecrets = make(map[string]string, len(c.Relays))
	for _, relay := range c.Relays {
		s.relayAddrs = append(s.relayAddrs, relay.Address)
		s.relaySecrets[relay.Address] = relay.Secret
	}
	return s, nil
}
