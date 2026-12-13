PROTOC_GEN_GO_VERSION := v1.36.12
TOOL_BIN := server/bin/$(PROTOC_GEN_GO_VERSION)
PROTOC_GEN_GO := $(TOOL_BIN)/protoc-gen-go

.PHONY: tools proto proto-lint test-go test-rust test-control test vectors

tools: $(PROTOC_GEN_GO)

$(PROTOC_GEN_GO):
	GOBIN="$(CURDIR)/$(TOOL_BIN)" go install google.golang.org/protobuf/cmd/protoc-gen-go@$(PROTOC_GEN_GO_VERSION)

proto: tools
	cd proto && PATH="$(CURDIR)/$(TOOL_BIN):$$PATH" buf generate

proto-lint:
	cd proto && buf lint

# 测试向量位于 Go 模块之外，禁用测试缓存以确保每次都读取文件。
test-go:
	cd server && go test -count=1 ./...

vectors:
	cd server && UPDATE_VECTORS=1 go test -count=1 ./internal/ticket/ -run '^TestVectorsFile$$'

test-rust:
	cd core && cargo test --locked --workspace

test-control:
	sh server/scripts/test-control.sh

test: proto-lint test-go test-rust

PNPM ?= corepack pnpm
override WEB_DIST := server/internal/webui/dist

.PHONY: web-deps web build-server test-web test-web-e2e dev-web

web-deps:
	cd web && $(PNPM) install --frozen-lockfile

web: web-deps
	cd web && $(PNPM) run build
	find $(WEB_DIST) -mindepth 1 -maxdepth 1 ! -name .gitkeep -exec rm -rf {} +
	cp -R web/apps/web-antd/dist/. $(WEB_DIST)/
	cp web/LICENSE $(WEB_DIST)/vben-license.txt

build-server: web
	cd server && CGO_ENABLED=0 go build -o bin/desk-server ./cmd/desk-server

test-web: web-deps
	cd web && $(PNPM) run typecheck && $(PNPM) test

test-web-e2e: build-server
	cd web && $(PNPM) run e2e

dev-web: web-deps
	cd web && $(PNPM) run dev

.PHONY: test-net test-nat

test-net:
	sh server/scripts/test-net.sh

test-nat:
	sh server/scripts/test-nat.sh

.PHONY: test-desktop test-desktop-linux

test-desktop:
	sh server/scripts/test-desktop.sh

test-desktop-linux:
	sh server/scripts/test-desktop-linux.sh

.PHONY: build-client package-client test-client

build-client:
	python3 -B app/tool/build.py

# Development installers only. Signing and publication are separate actions.
package-client:
	python3 -B app/tool/build.py --package development

test-client:
	python3 -B app/tool/test_build.py
	python3 -B packaging/test_package.py
	sh server/scripts/test-client.sh

.PHONY: test-desktop-timeout test-client-motion test-client-widget test-deb test-phase1

test-desktop-timeout:
	sh server/scripts/test-desktop.sh --offline-timeout

test-client-motion:
	sh server/scripts/test-client.sh --motion

test-client-widget:
	python3 -B app/tool/test_widget_session.py

test-deb:
	sh server/scripts/test-deb.sh "$(DEB)"

# Run the automated acceptance suite sequentially, including the real 120 s lease.
test-phase1:
	$(MAKE) test
	cd server && sh scripts/test-db.sh postgres && sh scripts/test-db.sh mysql
	$(MAKE) test-control
	$(MAKE) test-web
	$(MAKE) test-web-e2e
	$(MAKE) test-net
	$(MAKE) test-nat
	$(MAKE) test-desktop
	$(MAKE) test-desktop-linux
	$(MAKE) test-desktop-timeout
	$(MAKE) test-client
	$(MAKE) test-client-widget
	$(MAKE) test-client-motion
