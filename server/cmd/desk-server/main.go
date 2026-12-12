package main

import (
	"bufio"
	"errors"
	"flag"
	"fmt"
	"io"
	"net/http"
	"os"
	"strings"
	"time"

	"desk/server/internal/control"
	"golang.org/x/term"
)

func main() {
	if err := run(os.Args[1:], os.Stdin); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func readPassword(f *os.File) (string, error) {
	if term.IsTerminal(int(f.Fd())) {
		fmt.Fprint(os.Stderr, "管理员密码 ")
		raw, err := term.ReadPassword(int(f.Fd()))
		fmt.Fprintln(os.Stderr)
		return string(raw), err
	}
	line, err := bufio.NewReader(io.LimitReader(f, 131)).ReadString('\n')
	if err == io.EOF {
		return line, nil
	}
	if err != nil {
		return "", err
	}
	return strings.TrimSuffix(strings.TrimSuffix(line, "\n"), "\r"), nil
}

func run(args []string, in *os.File) error {
	fs := flag.NewFlagSet("desk-server", flag.ContinueOnError)
	// Flag errors can quote untrusted arguments, including a misplaced password.
	fs.SetOutput(io.Discard)
	file := fs.String("config", "desk.yaml", "YAML configuration")
	admin := len(args) >= 2 && args[0] == "admin" && args[1] == "init"
	var user string
	switch {
	case admin:
		fs.StringVar(&user, "username", "admin", "first super administrator")
		args = args[2:]
	case len(args) > 0 && args[0] == "serve":
		args = args[1:]
	default:
		return errors.New("usage: desk-server admin init [-config FILE] [-username NAME] | desk-server serve [-config FILE]")
	}
	if err := fs.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			fs.SetOutput(os.Stderr)
			fs.Usage()
			return nil
		}
		return errors.New("invalid command flags (use -help for options)")
	}
	if fs.NArg() != 0 {
		return errors.New("unexpected positional argument")
	}
	c, err := control.LoadConfig(*file)
	if err != nil {
		return err
	}
	s, err := control.OpenServer(c, admin)
	if err != nil {
		return err
	}
	pool, err := s.DB.DB()
	if err != nil {
		return err
	}
	defer pool.Close()
	if admin {
		password, err := readPassword(in)
		if err != nil {
			return err
		}
		return control.InitAdminWithTOTP(s.DB, user, password, c.RequireTOTP)
	}
	stopSweeper := s.StartSessionSweeper()
	defer stopSweeper()
	srv := http.Server{
		Addr:              c.Listen,
		Handler:           s.Handler(),
		ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout:       15 * time.Second,
		WriteTimeout:      30 * time.Second,
		IdleTimeout:       60 * time.Second,
	}
	if c.TLS.Enabled {
		return srv.ListenAndServeTLS(c.TLS.Cert, c.TLS.Key)
	}
	return srv.ListenAndServe()
}
