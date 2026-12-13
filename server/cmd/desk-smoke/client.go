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
		origin := a.origin
		if strings.HasPrefix(s.mode, "offline-") {
			s.proxy, err = newSignalProxy(ctx, origin)
			if err != nil {
				return err
			}
			defer s.proxy.Close()
			origin = "https://" + s.proxy.Addr().String()
		}
		agent, err = s.agent(ctx, origin, cert, device, key)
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
	var policy, group struct{ ID string }
	if s.mode == "remove-member" {
		if err := a.request(ctx, "POST", "/api/admin/user-groups", admin, map[string]string{"name": "support"}, &group, 200); err != nil {
			return err
		}
		if err := a.request(ctx, "PUT", "/api/admin/user-groups/"+group.ID+"/members/"+user.ID, admin, nil, nil, 200); err != nil {
			return err
		}
		grant["subjectType"], grant["subjectId"] = "user_group", group.ID
	}
	if err := a.request(ctx, "POST", "/api/admin/policies", admin, grant, &policy, 200); err != nil {
		return err
	}
	var result, resumed issuedSession
	var revokedAt int64
	auditPath := "/api/admin/sessions?deviceId=" + device.DeviceID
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
				switch s.mode {
				case "disable", "offline-recover", "offline-timeout":
					err := a.request(ctx, "PATCH", "/api/admin/users/"+user.ID, admin, map[string]bool{"disabled": true}, nil, 200)
					if err != nil || s.proxy == nil {
						return err
					}
					var page sessionPage
					if err := a.request(ctx, "GET", auditPath, admin, nil, &page, 200); err != nil {
						return err
					}
					if len(page.Items) != 1 || page.Items[0].ID != result.SessionID || page.Items[0].Reason != "REVOKED" ||
						page.Items[0].State != "ended" || page.Items[0].RevokedAtMS == 0 || page.Items[0].EndedAtMS != 0 {
						return errors.New("expected revocation with no actual end time while offline")
					}
					revokedAt = page.Items[0].RevokedAtMS
					return nil
				case "delete-policy":
					return a.request(ctx, "DELETE", "/api/admin/policies/"+policy.ID, admin, nil, nil, 200)
				case "remove-member":
					return a.request(ctx, "DELETE", "/api/admin/user-groups/"+group.ID+"/members/"+user.ID, admin, nil, nil, 200)
				default:
					return a.request(ctx, "POST", "/api/admin/sessions/"+result.SessionID+"/terminate", admin, nil, nil, 200)
				}
			}, renew)
			if err != nil || !s.desktop {
				return err
			}
		}
	}
	if agent != nil {
		var page sessionPage
		if err = a.request(ctx, "GET", auditPath, admin, nil, &page, 200); err != nil {
			return err
		}
		for _, row := range page.Items {
			if row.UserID != user.ID || row.Username != "alice" || row.DeviceID != device.DeviceID || row.DeviceName != enroll["hostname"] ||
				row.ControllerIP != s.host() || row.Permission != issue["permission"] || row.ReservedAtMS <= 0 ||
				row.StartedAtMS < row.ReservedAtMS || row.EndedAtMS < row.StartedAtMS || row.EndEstimated || row.State != "ended" {
				return errors.New("wrong session identity, permission or timestamps")
			}
		}
		if s.mode == "reconnect" {
			if len(page.Items) != 2 {
				return errors.New("missing reconnect audit")
			}
			orig, next := page.Items[0], page.Items[1]
			if next.ID == result.SessionID {
				orig, next = next, orig
			}
			if orig.ID != result.SessionID || orig.Reason != "CHANNEL_LOST" || orig.Path != "direct" ||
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
		if s.proxy != nil {
			if row.RevokedAtMS != revokedAt || row.EndedAtMS <= revokedAt {
				return errors.New("late end changed revocation or failed to record actual stop")
			}
			if elapsed := row.EndedAtMS - row.ReservedAtMS; s.mode == "offline-timeout" && (elapsed < 119_900 || elapsed > 120_000) {
				return fmt.Errorf("authorization stop outside 119900–120000ms: %dms", elapsed)
			}
			fmt.Printf("%s: end - reserve %d ms, end - revoke %d ms\n", s.mode, row.EndedAtMS-row.ReservedAtMS, row.EndedAtMS-row.RevokedAtMS)
		}
		path, reason := "direct", "BYE"
		switch s.mode {
		case "relay":
			path = "relay"
		case "revoke", "pause-revoke", "disable", "delete-policy", "remove-member", "offline-recover", "offline-timeout":
			reason = "REVOKED"
		case "switch":
			reason = "LOCAL_SESSION_CHANGED"
		}
		if row.ID != result.SessionID || row.Path != path || row.Reason != reason || (reason == "REVOKED") != (row.RevokedAtMS > 0) {
			return fmt.Errorf("invalid desktop audit state=%s path=%s reason=%s", row.State, row.Path, row.Reason)
		}
		return a.adminAudit(ctx, admin, s.mode, policy.ID, user.ID, grant, row)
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
