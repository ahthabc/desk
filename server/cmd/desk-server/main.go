package main

import (
	"bufio"
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/signal"
	"strings"
	"syscall"
	"time"

	"desk/server/internal/control"
	"desk/server/internal/relay"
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
	ctx := context.Background()
	if len(args) > 0 && args[0] == "serve" {
		var stop context.CancelFunc
		ctx, stop = signal.NotifyContext(ctx, os.Interrupt, syscall.SIGTERM)
		defer stop()
	}
	return runContext(ctx, args, in)
}

func runContext(ctx context.Context, args []string, in *os.File) error {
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
	if !c.HasRole("control") {
		if admin {
			return errors.New("admin init requires the control role")
		}
		return serve(ctx, c, nil)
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
	return serve(ctx, c, s)
}

func serve(ctx context.Context, c control.Config, s *control.Server) error {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	done := make(chan error, len(c.Roles))
	var udp *net.UDPConn
	if c.HasRole("relay") {
		addr, err := net.ResolveUDPAddr("udp", c.UDPListen)
		if err != nil {
			return err
		}
		udp, err = net.ListenUDP("udp", addr)
		if err != nil {
			return err
		}
		go func() { done <- relay.Serve(udp, c.Relays[0].Secret) }()
	}
	var srv *http.Server
	if s != nil {
		srv = &http.Server{
			Addr:              c.Listen,
			Handler:           s.HandlerWithContext(ctx),
			ReadHeaderTimeout: 5 * time.Second,
			ReadTimeout:       15 * time.Second,
			WriteTimeout:      30 * time.Second,
			IdleTimeout:       60 * time.Second,
		}
		go func() {
			if c.TLS.Enabled {
				done <- srv.ListenAndServeTLS(c.TLS.Cert, c.TLS.Key)
			} else {
				done <- srv.ListenAndServe()
			}
		}()
	}

	// An error in either service also stops its sibling before the DB closes.
	var err error
	pending := len(c.Roles)
	select {
	case err = <-done:
		pending--
	case <-ctx.Done():
	}
	cancel()
	if udp != nil {
		udp.Close()
	}
	if srv != nil {
		shutdown, stop := context.WithTimeout(context.Background(), 5*time.Second)
		defer stop()
		if e := srv.Shutdown(shutdown); e != nil {
			srv.Close()
			err = errors.Join(err, e)
		}
	}
	for range pending {
		<-done
	}
	return err
}
