package control

import (
	"context"
	"net/http"
	"strings"

	"desk/server/internal/webui"
)

func (s *Server) Handler() http.Handler {
	return s.HandlerWithContext(context.Background())
}

// HandlerWithContext 让已升级的信令连接跟随服务退出，避免依赖 Hijack 后的请求上下文。
func (s *Server) HandlerWithContext(ctx context.Context) http.Handler {
	r := http.NewServeMux()
	s.authRoutes(r)
	s.adminRoutes(r)
	s.groupRoutes(r)
	s.deviceRoutes(r)
	s.logRoutes(r)
	s.accessRoutes(r)
	s.sessionRoutes(r)
	r.HandleFunc("GET /signal/device", func(w http.ResponseWriter, r *http.Request) { s.deviceSignal(ctx, w, r) })
	r.HandleFunc("GET /signal/controller", func(w http.ResponseWriter, r *http.Request) { s.controllerSignal(ctx, w, r) })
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
