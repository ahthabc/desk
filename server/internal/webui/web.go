// Package webui serves the management console bundled with desk-server.
package webui

import (
	"embed"
	"io/fs"
	"net/http"
	"path"
	"regexp"
	"strings"
)

// all: 保留下划线开头的构建文件和未构建时的 .gitkeep。
//
//go:embed all:dist
var bundle embed.FS

// Handler 为控制面的 GET 和 HEAD 请求提供内嵌的管理后台。
func Handler() http.Handler {
	dist, err := fs.Sub(bundle, "dist")
	if err != nil {
		panic(err)
	}
	return newHandler(dist)
}

var hashedAsset = regexp.MustCompile(`-[a-zA-Z0-9_-]{8}\.[^./]+$`)

func newHandler(dist fs.FS) http.Handler {
	files := http.FS(dist)
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.Contains(r.URL.Path, "/.") {
			http.NotFound(w, r)
			return
		}
		name := strings.TrimPrefix(r.URL.Path, "/")
		if name == "" {
			name = "index.html"
		}
		asset := name == "assets" || strings.HasPrefix(name, "assets/")
		f, err := files.Open(name)
		// 仅页面路由回退到入口。过期的资源链接应明确返回 404。
		if err != nil && !asset && path.Ext(strings.TrimSuffix(name, "/")) == "" {
			name = "index.html"
			f, err = files.Open(name)
		}
		if err != nil {
			if name == "index.html" {
				w.Header().Set("Cache-Control", "no-store")
				http.Error(w, "Web 管理后台尚未构建，请在仓库根目录运行 make build-server。", http.StatusServiceUnavailable)
			} else {
				http.NotFound(w, r)
			}
			return
		}
		defer f.Close()
		info, err := f.Stat()
		if err != nil || info.IsDir() {
			http.NotFound(w, r)
			return
		}
		if asset && hashedAsset.MatchString(name) {
			w.Header().Set("Cache-Control", "public, max-age=31536000, immutable")
		} else {
			w.Header().Set("Cache-Control", "no-cache")
		}
		http.ServeContent(w, r, name, info.ModTime(), f)
	})
}
