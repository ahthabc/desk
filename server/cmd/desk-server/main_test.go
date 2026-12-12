package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func passwordPipe(t *testing.T, text string) *os.File {
	t.Helper()
	r, w, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { r.Close() })
	_, err = w.WriteString(text)
	closeErr := w.Close()
	if err != nil {
		t.Fatal(err)
	}
	if closeErr != nil {
		t.Fatal(closeErr)
	}
	return r
}

func TestAdminCommand(t *testing.T) {
	dir := t.TempDir()
	file := filepath.Join(dir, "desk.yaml")
	config := "origin: https://desk.test\nlisten: 127.0.0.1:8080\ntls: {enabled: false}\ndata_dir: " + filepath.Join(dir, "data") + "\n"
	if err := os.WriteFile(file, []byte(config), 0600); err != nil {
		t.Fatal(err)
	}
	args := []string{"admin", "init", "-username", "root", "-config", file}
	const password = "sample-password-42\n"
	if err := run(args, passwordPipe(t, password)); err != nil {
		t.Fatal(err)
	}
	if err := run(args, passwordPipe(t, password)); err == nil {
		t.Fatal("second init succeeded with a valid password")
	}
	for _, name := range []string{"ticket.key", "jwt.key", "master.key"} {
		if _, err := os.Stat(filepath.Join(dir, "data", name)); err != nil {
			t.Fatal(err)
		}
	}
}

func TestAdminCommandRejectsPasswordArguments(t *testing.T) {
	const password = "sample-password-42"
	for _, args := range [][]string{
		{"--password=" + password},
		{password},
		{"---" + password},
	} {
		err := run(append([]string{"admin", "init"}, args...), nil)
		if err == nil || strings.Contains(err.Error(), password) {
			t.Error("argument parser accepted or exposed a password")
		}
	}
}

func TestPasswordPipeLineEndings(t *testing.T) {
	for _, tc := range []struct {
		name, input, want string
	}{
		{"LF", "sample-password-42\nignored", "sample-password-42"},
		{"CRLF", "sample-password-42\r\n", "sample-password-42"},
		{"EOF", "sample-password-42", "sample-password-42"},
		{"CR before EOF", "sample-password-42\r", "sample-password-42\r"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			password, err := readPassword(passwordPipe(t, tc.input))
			if err != nil {
				t.Fatal(err)
			}
			if password != tc.want {
				t.Fatal("password bytes changed while reading the line")
			}
		})
	}
}
