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
