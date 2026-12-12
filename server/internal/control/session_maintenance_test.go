package control

import (
	"testing"
	"time"
)

// HTTP 和 WebSocket 全部空闲时，仍应自动收尾，不依赖下一次请求。
func TestIdleSessionSweep(t *testing.T) {
	s := testServer(t)
	row := Session{ID: randomID(), State: "issued", IssuedAtMS: s.Now().UnixMilli() - 120001}
	if err := s.DB.Create(&row).Error; err != nil {
		t.Fatal(err)
	}
	stop := s.startSessionSweeper(5 * time.Millisecond)
	defer stop()
	deadline := time.NewTimer(3 * time.Second)
	defer deadline.Stop()
	check := time.NewTicker(10 * time.Millisecond)
	defer check.Stop()
	for {
		select {
		case <-deadline.C:
			t.Fatal("idle session was never swept")
		case <-check.C:
			var stored Session
			if err := s.DB.Take(&stored, "id = ?", row.ID).Error; err != nil {
				t.Fatal(err)
			}
			if stored.State == "failed" && stored.Reason == "NOT_CONNECTED" {
				return
			}
		}
	}
}
