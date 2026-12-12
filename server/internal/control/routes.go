package control

import (
	"net/http"
	"strings"

	"desk/server/internal/webui"
)

func (s *Server) Handler() http.Handler {
	r := http.NewServeMux()
	s.authRoutes(r)
	s.adminRoutes(r)
	s.groupRoutes(r)
	s.deviceRoutes(r)
	s.accessRoutes(r)
	s.sessionRoutes(r)
	r.HandleFunc("GET /signal/device", s.deviceSignal)
	ui := webui.Handler()
	r.HandleFunc("/", func(w http.ResponseWriter, req *http.Request) {
		prefix, _, _ := strings.Cut(strings.TrimPrefix(req.URL.Path, "/"), "/")
		if prefix == "api" || prefix == "signal" || (req.Method != http.MethodGet && req.Method != http.MethodHead) {
			respond(w, nil, fail(404, "not found"))
			return
		}
		ui.ServeHTTP(w, req)
	})
	return r
}
