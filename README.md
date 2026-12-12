# Desk

Desk 是面向企业内网的跨平台远程桌面项目。当前实现覆盖 [子项目 1a](docs/superpowers/plans/2026-12-13-sp1a-protocol-and-ticket.md)，包括协议、Go 票据签发、Rust 验票和设备密钥。控制面服务和桌面客户端将在后续子项目实现。整体架构与安全约定见[设计文档](docs/superpowers/specs/2026-12-13-remote-desktop-design.md)。

## 开发环境

需要 Go 1.24 及以上、Rust 1.85 及以上、buf 1.40 及以上，以及 Make 和兼容 POSIX 的 shell。Rust 构建使用 `protoc-bin-vendored`，无需在系统中安装 `protoc`。首次构建需要下载依赖或准备好缓存。

从仓库根目录运行 `make test`，依次检查协议并运行 Go 和 Rust 的测试。

| 命令 | 用途 |
|---|---|
| `make tools` | 将固定版本的 Go 生成插件安装到本仓库的 `server/bin/` |
| `make proto` | 自动准备插件并重新生成 Go 绑定 |
| `make proto-lint` | 用 buf 检查协议定义 |
| `make test-go`、`make test-rust` | 单独测试 Go 或 Rust |
| `make vectors` | 使用固定测试密钥重新生成跨语言向量 |

## 修改协议

1. 编辑 `proto/desk/v1/` 下的 Protobuf 文件。两种语言共用这一份定义。
2. 执行 `make proto`，核对并提交 `server/internal/pb/desk/v1/` 的变化。Rust 的 `core/crates/proto/` 会在构建时自动生成绑定。
3. 如果票据的预期行为有变化，更新 `server/internal/ticket/vectors_test.go` 及 Rust 端的断言，执行 `make vectors` 并核对 `proto/testdata/tickets.json`。该文件里的种子仅供测试。
4. 执行 `make test` 和以下静态检查。

```sh
(cd server && gofmt -l . && go vet ./...)
(cd core && cargo fmt --all --check && cargo clippy --locked --workspace --all-targets -- -D warnings)
```

## 单张票据校验

`core/crates/auth/` 的 `desk-ticket-verify` 用于联调。公钥、票据原始字节和签名用十六进制传入，两个时间参数使用服务端的 Unix 毫秒。以下示例使用测试向量，需安装 `jq`。

```sh
file=proto/testdata/tickets.json
cargo run --quiet --locked --manifest-path core/Cargo.toml --bin desk-ticket-verify -- \
  --public-key "$(jq -r .public_key_hex "$file")" \
  --key-id "$(jq -r .key_id "$file")" \
  --device-id "$(jq -r .device_id "$file")" \
  --boot-ms "$(jq -r .boot_baseline_ms "$file")" \
  --now-ms "$(jq -r '.vectors[0].now_ms' "$file")" \
  --ticket "$(jq -r '.vectors[0].ticket_hex' "$file")" \
  --signature "$(jq -r '.vectors[0].signature_hex' "$file")"
```

每次命令单独启动一个校验器，成功时输出解码字段，失败时以非零状态退出。设备端需要在同一服务进程内持续使用同一个校验器，才能识别重复票据。Windows 的设备密钥保护安排在系统服务阶段实现。
