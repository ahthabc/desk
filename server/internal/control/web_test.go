package control

import (
	"net/http/httptest"
	"strings"
	"testing"
)

func TestWebFallback(t *testing.T) {
	h := new(Server).Handler()
	for _, path := range []string{"/", "/admin/devices/42", "/apiary", "/signaling"} {
		w := httptest.NewRecorder()
		h.ServeHTTP(w, httptest.NewRequest("GET", path, nil))
		switch w.Code {
		case 200:
			if !strings.HasPrefix(w.Header().Get("Content-Type"), "text/html") {
				t.Errorf("GET %s: expected HTML", path)
			}
		case 503:
			if !strings.Contains(w.Body.String(), "make build-server") {
				t.Errorf("GET %s: expected build instructions", path)
			}
		default:
			t.Errorf("GET %s: status %d", path, w.Code)
		}
	}
}

func TestWebPreservesControlRoutes(t *testing.T) {
	s := new(Server)
	for _, tc := range []struct{ method, path string }{
		{"GET", "/api"}, {"GET", "/api/missing"}, {"GET", "/api/auth/login"},
		{"GET", "/signal"}, {"GET", "/signal/missing"}, {"POST", "/signal/device"},
		{"POST", "/"}, {"DELETE", "/admin/devices/42"},
	} {
		request(t, s, tc.method, tc.path, "", nil, 404)
	}
}
