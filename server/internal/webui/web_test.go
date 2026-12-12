package webui

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"testing/fstest"
)

func TestWebUI(t *testing.T) {
	const page = "<!doctype html><title>Desk</title>"
	h := newHandler(fstest.MapFS{
		"index.html":              {Data: []byte(page)},
		"assets/app-Bj3x5upD.js":  {Data: []byte("main()")},
		"assets/app-x34_o8qE.css": {Data: []byte("body{}")},
		"_app.config.js":          {Data: []byte("config()")},
		"app-settings.js":         {Data: []byte("settings()")},
		".gitkeep":                {},
	})
	const immutable = "public, max-age=31536000, immutable"
	for _, tc := range []struct{ method, path, mime, cache, body string }{
		{"GET", "/", "text/html", "no-cache", page},
		{"GET", "/index.html", "text/html", "no-cache", page},
		{"GET", "/admin/users?page=1", "text/html", "no-cache", page},
		{"HEAD", "/auth/login/", "text/html", "no-cache", ""},
		{"GET", "/assets/app-Bj3x5upD.js", "javascript", immutable, "main()"},
		{"HEAD", "/assets/app-Bj3x5upD.js", "javascript", immutable, ""},
		{"GET", "/assets/app-x34_o8qE.css", "text/css", immutable, "body{}"},
		{"GET", "/_app.config.js", "javascript", "no-cache", "config()"},
		{"GET", "/app-settings.js", "javascript", "no-cache", "settings()"},
	} {
		w := httptest.NewRecorder()
		h.ServeHTTP(w, httptest.NewRequest(tc.method, tc.path, nil))
		if w.Code != http.StatusOK || !strings.Contains(w.Header().Get("Content-Type"), tc.mime) ||
			w.Header().Get("Cache-Control") != tc.cache || w.Body.String() != tc.body {
			t.Errorf("%s %s: status=%d headers=%v body=%q", tc.method, tc.path, w.Code, w.Header(), w.Body)
		}
	}
	for _, path := range []string{"/assets", "/assets/", "/assets/missing", "/style.css", "/favicon.ico", "/.gitkeep", "/%2e%2e/index.html"} {
		w := httptest.NewRecorder()
		h.ServeHTTP(w, httptest.NewRequest("GET", path, nil))
		if w.Code != http.StatusNotFound || strings.Contains(w.Header().Get("Content-Type"), "html") {
			t.Errorf("GET %s: status=%d headers=%v", path, w.Code, w.Header())
		}
	}
}

func TestWebUIWithoutBuild(t *testing.T) {
	h := newHandler(fstest.MapFS{".gitkeep": {}})
	for _, path := range []string{"/", "/auth/login"} {
		w := httptest.NewRecorder()
		h.ServeHTTP(w, httptest.NewRequest("GET", path, nil))
		if w.Code != http.StatusServiceUnavailable || !strings.Contains(w.Body.String(), "make build-server") {
			t.Errorf("GET %s: status=%d body=%q", path, w.Code, w.Body)
		}
	}
}
