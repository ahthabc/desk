package main

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os/exec"
	"strconv"
	"strings"
	"time"

	deskv1 "desk/server/internal/pb/desk/v1"
	"desk/server/internal/ticket"
	"github.com/coder/websocket"
	"github.com/pquerna/otp/totp"
)

type api struct {
	http   *http.Client
	origin string
}

func (a api) request(ctx context.Context, method, path, token string, body, out any, want int) error {
	var buf bytes.Buffer
	if body != nil {
		if err := json.NewEncoder(&buf).Encode(body); err != nil {
			return err
		}
	}
	req, err := http.NewRequestWithContext(ctx, method, a.origin+path, &buf)
	if err != nil {
		return err
	}
	req.Header.Set("Origin", a.origin)
	req.Header.Set("Content-Type", "application/json")
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	resp, err := a.http.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	// 只报告状态码，认证响应和错误正文都可能含有凭据。
	var envelope struct {
		Code *int
		Data json.RawMessage
	}
	if resp.StatusCode != want || json.NewDecoder(io.LimitReader(resp.Body, 1<<20)).Decode(&envelope) != nil ||
		envelope.Code == nil || (want == 200) != (*envelope.Code == 0) {
		return fmt.Errorf("%s %s: unexpected response (HTTP %d, expected %d)", method, path, resp.StatusCode, want)
	}
	if want != http.StatusOK && len(envelope.Data) != 0 && string(envelope.Data) != "null" {
		return fmt.Errorf("%s %s: denied request returned data", method, path)
	}
	if out != nil && json.Unmarshal(envelope.Data, out) != nil {
		return fmt.Errorf("%s %s: invalid data", method, path)
	}
	return nil
}

type enrollment struct {
	DeviceID, State, KeyID, TicketPublicKey string
}

type issuedSession struct {
	SessionID, DevicePublicKey, RelayAddr string
	Ticket                                struct{ Ticket, Signature string }
}

func (s issuedSession) check(device enrollment, userID string, controller ed25519.PublicKey, output string) error {
	pub, err := hex.DecodeString(device.TicketPublicKey)
	if err != nil || ticket.KeyID(pub) != device.KeyID {
		return errors.New("invalid enrolled ticket key")
	}
	raw, err := hex.DecodeString(s.Ticket.Ticket)
	if err != nil || strings.ToLower(s.Ticket.Ticket) != s.Ticket.Ticket {
		return errors.New("invalid ticket hex")
	}
	sig, err := hex.DecodeString(s.Ticket.Signature)
	if err != nil || strings.ToLower(s.Ticket.Signature) != s.Ticket.Signature {
		return errors.New("invalid signature hex")
	}
	t, err := ticket.Verify(pub, &deskv1.SignedTicket{Ticket: raw, Signature: sig})
	if err != nil {
		return errors.New("Go ticket verification failed")
	}
	if s.SessionID == "" || t.SessionId != s.SessionID || t.KeyId != device.KeyID ||
		t.UserId != userID || t.Username != "alice" || t.DeviceId != device.DeviceID ||
		!bytes.Equal(t.ControllerPubkey, controller) || t.Permission != deskv1.Permission_PERMISSION_CONTROL ||
		t.ExpiresAtMs-t.IssuedAtMs != 60_000 || t.ReconnectOf != "" {
		return errors.New("ticket does not match the requested session")
	}
	want := fmt.Sprintf("session_id=%s\nuser_id=%s\nusername=alice\ndevice_id=%s\npermission=control\n"+
		"issued_at_ms=%d\nexpires_at_ms=%d\nreconnect_of=\n", s.SessionID, userID, device.DeviceID, t.IssuedAtMs, t.ExpiresAtMs)
	if output != want {
		return errors.New("Rust ticket fields do not match the signed session")
	}
	return nil
}

func (a api) login(ctx context.Context, name, password, client string) (string, error) {
	var login struct{ Step, ChallengeToken, AccessToken string }
	in := map[string]string{"username": name, "password": password, "client": client}
	if err := a.request(ctx, "POST", "/api/auth/login", "", in, &login, 200); err != nil {
		return "", err
	}
	if login.Step != "setup" || login.AccessToken != "" || login.ChallengeToken == "" {
		return "", errors.New("first login must require TOTP enrollment")
	}
	var setup struct{ Secret, ChallengeToken string }
	in = map[string]string{"challengeToken": login.ChallengeToken}
	if err := a.request(ctx, "POST", "/api/auth/totp/setup", "", in, &setup, 200); err != nil {
		return "", err
	}
	code, err := totp.GenerateCode(setup.Secret, time.Now())
	if err != nil || setup.Secret == "" || setup.ChallengeToken == "" {
		return "", errors.New("invalid TOTP setup")
	}
	var auth struct{ AccessToken string }
	in = map[string]string{"challengeToken": setup.ChallengeToken, "code": code}
	if err := a.request(ctx, "POST", "/api/auth/totp/activate", "", in, &auth, 200); err != nil {
		return "", err
	}
	if auth.AccessToken == "" {
		return "", errors.New("missing access token")
	}
	return auth.AccessToken, nil
}

func (a api) exercise(ctx context.Context, password string, s scenario, cert string) error {
	admin, err := a.login(ctx, "admin", password, "web")
	if err != nil {
		return fmt.Errorf("web login: %w", err)
	}
	userPassword := rand.Text()
	var user struct{ ID string }
	create := map[string]string{"username": "alice", "password": userPassword, "role": "user"}
	if err := a.request(ctx, "POST", "/api/admin/users", admin, create, &user, 200); err != nil {
		return err
	}
	var token struct{ Token string }
	limit := map[string]any{"maxUses": 1, "expiresAtMs": time.Now().Add(time.Minute).UnixMilli()}
	if err := a.request(ctx, "POST", "/api/admin/enrollment-tokens", admin, limit, &token, 200); err != nil {
		return err
	}
	pub, key, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		return err
	}
	var device enrollment
	enroll := map[string]string{"hostname": "lab", "os": "linux", "publicKey": hex.EncodeToString(pub), "token": token.Token}
	if err := a.request(ctx, "POST", "/api/device/enroll", "", enroll, &device, 200); err != nil {
		return err
	}
	if device.DeviceID == "" || device.State != "active" {
		return errors.New("device was not activated on enrollment")
	}
	var agent *peer
	var ws *websocket.Conn
	var boot int64
	if s.mode != "" {
		agent, err = s.agent(ctx, a.origin, cert, device, key)
		if err != nil {
			return fmt.Errorf("start agent: %w", err)
		}
		defer agent.stop()
		if err := agent.ready(); err != nil {
			return err
		}
	} else {
		ws, _, err = websocket.Dial(ctx, "wss://"+strings.TrimPrefix(a.origin, "https://")+"/signal/device", &websocket.DialOptions{HTTPClient: a.http})
		if err != nil {
			return fmt.Errorf("device signal: %w", err)
		}
		defer ws.CloseNow()
		boot, err = authenticate(ctx, ws, device.DeviceID, key)
		if err != nil {
			return err
		}
	}
	desktop, err := a.login(ctx, "alice", userPassword, "desktop")
	if err != nil {
		return fmt.Errorf("desktop login: %w", err)
	}
	controller, controllerKey, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		return err
	}
	issue := map[string]string{"deviceId": device.DeviceID, "permission": "control", "controllerPubkey": hex.EncodeToString(controller)}
	if s.mode == "view" {
		issue["permission"] = "view"
	}
	const sessions = "/api/client/sessions"
	if err := a.request(ctx, "POST", sessions, desktop, issue, nil, 403); err != nil {
		return fmt.Errorf("before grant: %w", err)
	}
	grant := map[string]string{
		"name": "lab-control", "subjectType": "user", "subjectId": user.ID,
		"targetType": "device", "targetId": device.DeviceID, "permission": issue["permission"],
	}
	if err := a.request(ctx, "POST", "/api/admin/policies", admin, grant, nil, 200); err != nil {
		return err
	}
	var result, resumed issuedSession
	if s.clientProbe != "" {
		result.SessionID, err = s.runClient(ctx, agent, a.origin, desktop, device.DeviceID)
		if err != nil {
			return err
		}
	} else {
		if err := a.request(ctx, "POST", sessions, desktop, issue, &result, 200); err != nil {
			return err
		}
		if result.DevicePublicKey != enroll["publicKey"] {
			return errors.New("session device key differs from enrollment")
		}
		if agent != nil {
			renew := func(pub string) (issuedSession, error) {
				issue["controllerPubkey"] = pub
				issue["reconnectOf"] = result.SessionID
				err := a.request(ctx, "POST", sessions, desktop, issue, &resumed, 200)
				return resumed, err
			}
			err = s.connect(ctx, agent, a.origin, cert, desktop, controllerKey, result, func() error {
				return a.request(ctx, "POST", "/api/admin/sessions/"+result.SessionID+"/terminate", admin, nil, nil, 200)
			}, renew)
			if err != nil || !s.desktop {
				return err
			}
		}
	}
	if agent != nil {
		var page struct {
			Items []struct {
				ID, State, Path, Reason, Permission, ReconnectOf  string
				ReservedAtMS, StartedAtMS, EndedAtMS, RevokedAtMS int64
				EndEstimated                                      bool
			}
		}
		if err = a.request(ctx, "GET", "/api/admin/sessions?deviceId="+device.DeviceID, admin, nil, &page, 200); err != nil {
			return err
		}
		if s.mode == "reconnect" {
			if len(page.Items) != 2 {
				return errors.New("missing reconnect audit")
			}
			orig, next := page.Items[0], page.Items[1]
			if next.ID == result.SessionID {
				orig, next = next, orig
			}
			if orig.ID != result.SessionID || orig.Reason != "CHANNEL_LOST" || orig.State != "ended" || orig.EndEstimated ||
				orig.EndedAtMS < orig.StartedAtMS || orig.StartedAtMS <= 0 ||
				next.ID != resumed.SessionID || next.ReconnectOf != orig.ID || next.ReservedAtMS < orig.EndedAtMS {
				return errors.New("invalid reconnect audit")
			}
			page.Items = page.Items[:1]
			page.Items[0] = next
			result = resumed
		}
		if len(page.Items) != 1 {
			return errors.New("missing desktop audit")
		}
		row := page.Items[0]
		path, reason := "direct", "BYE"
		switch s.mode {
		case "relay":
			path = "relay"
		case "revoke", "pause-revoke":
			reason = "REVOKED"
		case "switch":
			reason = "LOCAL_SESSION_CHANGED"
		}
		if row.ID != result.SessionID || row.State != "ended" || row.Permission != issue["permission"] ||
			row.EndEstimated || row.Path != path || row.Reason != reason || row.ReservedAtMS <= 0 ||
			row.StartedAtMS < row.ReservedAtMS || row.EndedAtMS < row.StartedAtMS || (reason == "REVOKED" && row.RevokedAtMS == 0) {
			return fmt.Errorf("invalid desktop audit state=%s path=%s reason=%s", row.State, row.Path, row.Reason)
		}
		return nil
	}
	out, err := exec.CommandContext(ctx, s.program,
		"--public-key", device.TicketPublicKey, "--key-id", device.KeyID, "--device-id", device.DeviceID,
		"--boot-ms", strconv.FormatInt(boot, 10), "--now-ms", strconv.FormatInt(time.Now().UnixMilli(), 10),
		"--ticket", result.Ticket.Ticket, "--signature", result.Ticket.Signature).Output()
	if err != nil {
		return fmt.Errorf("desk-ticket-verify: %w", err)
	}
	if err := result.check(device, user.ID, controller, string(out)); err != nil {
		return err
	}
	return a.revoke(ctx, ws, admin, device.DeviceID, result.SessionID)
}
