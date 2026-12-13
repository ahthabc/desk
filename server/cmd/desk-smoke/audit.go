package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
)

type sessionAudit struct {
	ID, State, Path, Reason, Permission, ReconnectOf     string
	UserID, Username, DeviceID, DeviceName, ControllerIP string
	ReservedAtMS, StartedAtMS, EndedAtMS, RevokedAtMS    int64
	EndEstimated                                         bool
}

type sessionPage struct{ Items []sessionAudit }

// 校验操作日志中记录的身份和变更内容，避免仅凭操作名称便认定通过。
func (a api) adminAudit(ctx context.Context, admin, mode, policyID, userID string, grant map[string]string, session sessionAudit) error {
	var actor struct{ ID string }
	if err := a.request(ctx, "GET", "/api/user/info", admin, nil, &actor, 200); err != nil {
		return err
	}
	if actor.ID == "" {
		return errors.New("missing admin identity")
	}
	type fields map[string]any
	match := func(raw string, want fields) bool {
		var got fields
		if json.Unmarshal([]byte(raw), &got) != nil || (got == nil) != (want == nil) {
			return false
		}
		for key, value := range want {
			if got[key] != value {
				return false
			}
		}
		return true
	}
	check := func(action, object string, before, after fields) error {
		var page struct {
			Items []struct {
				Action, ActorID, Object, Before, After string
				AtMS                                   int64
			}
		}
		if err := a.request(ctx, "GET", "/api/admin/audit-logs?action="+action, admin, nil, &page, 200); err != nil {
			return err
		}
		if len(page.Items) != 1 {
			return fmt.Errorf("expected one %s audit entry", action)
		}
		entry := page.Items[0]
		if entry.ActorID != actor.ID || entry.Action != action || entry.Object != object || entry.AtMS <= 0 ||
			!match(entry.Before, before) || !match(entry.After, after) {
			return fmt.Errorf("invalid %s audit entry", action)
		}
		return nil
	}
	policy := fields{"id": policyID, "createdBy": actor.ID}
	for k, v := range grant {
		policy[k] = v
	}
	if err := check("policy.create", policyID, nil, policy); err != nil {
		return err
	}
	switch mode {
	case "delete-policy":
		return check("policy.delete", policyID, policy, nil)
	case "remove-member":
		group := grant["subjectId"]
		return check("user_group.remove", group, fields{"groupId": group, "userId": userID}, nil)
	case "disable", "offline-recover", "offline-timeout":
		return check("user.update", userID, fields{"disabled": false}, fields{"disabled": true})
	case "revoke", "pause-revoke":
		return check("session.terminate", session.ID, fields{"state": "established"}, fields{"state": "ended", "reason": "REVOKED", "revokedAtMs": float64(session.RevokedAtMS)})
	}
	return nil
}
