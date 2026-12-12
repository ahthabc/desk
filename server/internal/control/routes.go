package control

import "net/http"

func (s *Server) Handler() http.Handler {
	r := http.NewServeMux()
	s.authRoutes(r)
	s.adminRoutes(r)
	s.groupRoutes(r)
	s.deviceRoutes(r)
	s.accessRoutes(r)
	s.sessionRoutes(r)
	r.HandleFunc("GET /signal/device", s.deviceSignal)
	r.HandleFunc("/", func(w http.ResponseWriter, req *http.Request) { respond(w, nil, fail(404, "not found")) })
	return r
}
