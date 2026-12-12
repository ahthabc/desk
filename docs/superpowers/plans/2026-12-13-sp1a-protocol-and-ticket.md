# 子项目 1a：仓库、协议与票据 Implementation Plan

> **执行记录（2026-12-13）**　1a 的 11 项任务已完成。勾选表示相应结果已交付，关联步骤有合并提交。下方分步代码保留执行前的方案，包含测试占位实现。后续开发从[仓库说明](../../../README.md)、[协议定义](../../../proto/desk/v1/)和已提交的代码开始，无需重新执行建库命令。
>
> - 构建时先创建 Rust 库入口，再添加依赖。Go 模块声明 1.24.0，生成器和运行库固定为 v1.36.12。`make test` 禁用 Go 测试缓存并锁定 Rust 依赖。
> - 信令增加 `SessionEventAck`，并分别报告 macOS 屏幕录制和辅助功能权限。视频帧时间戳使用相对会话开始时刻的单调时钟微秒。
> - Go 签发和 Rust 验票都要求有效期恰好为 60,000 毫秒并检查溢出。设备端用 `accept_if` 在预留成功后消耗票据。清理时间回拨不会重新放行已清理的票据。
> - `make vectors` 生成 18 组跨语言向量，包含 59 秒、61 秒和溢出用例。成功向量同时核对权限和 `reconnect_of`。
> - 两端私钥先完整写入临时文件，再以不覆盖已有文件的方式发布。Rust 的 `tempfile` 为运行时依赖。命令行校验器转义文本中的控制字符，并支持 `--device-id=--node`。

**Goal:** 建好仓库骨架，定义全部 Protobuf 消息，实现 Go 一侧的票据签发和 Rust 一侧的票据校验，并用一组跨语言测试向量证明两边行为一致。

**Architecture:** `proto/` 是 Go 和 Rust 共用的唯一协议来源。Go 用 buf 生成代码并提交进仓库；Rust 在构建时用 prost 生成。票据按「序列化后的原始字节」签名，Rust 先验签再解析，所以两种语言的序列化差异不影响结果。

**Tech Stack:** Go 1.27、`google.golang.org/protobuf`、buf 1.50；Rust 1.96（edition 2024）、prost、ed25519-dalek 2、protoc-bin-vendored。

**设计文档：** `docs/superpowers/specs/2026-12-13-remote-desktop-design.md`（以下简称「设计」）。本计划实现其中的 §4.1（设备密钥）、§4.5（票据）、§5.4 与 §7（消息定义）、§12（跨语言测试向量）。

---

## 子项目 1 的三份计划

设计 §14 的子项目 1「协议与控制面」拆成三份计划，按顺序执行。每一份结束时都有可以运行的测试。

| 计划 | 内容 | 结束时能做什么 |
|---|---|---|
| **1a（本文）** | 仓库骨架、全部 Protobuf 消息、Go 票据签发、Rust 票据校验与设备密钥、跨语言测试向量 | `make test` 通过；Go 签出的票据能被 Rust 命令行工具校验 |
| 1b | 配置、数据库（SQLite / PostgreSQL / MySQL）、登录与 TOTP、角色、管理接口、操作日志、设备入网、授权判定 | 用 HTTP 完成后台的全部管理操作 |
| 1c | 票据签发接口、会话状态与超时收尾、撤销与授权确认、设备信令、命令行端到端验收 | 用命令行完成入网、登录、申请票据，Rust 校验通过 |

1b 和 1c 在 1a 执行完之后再写，这样它们可以基于已经生成并验证过的代码。

## 目录结构

本计划结束时仓库里新增这些文件：

```
Makefile                                  # 统一入口：生成、检查、测试
README.md                                 # 开发环境和常用命令
proto/
  buf.yaml                                # buf 模块与 lint 规则
  buf.gen.yaml                            # Go 代码生成配置
  desk/v1/common.proto                    # 权限、原因码
  desk/v1/ticket.proto                    # 会话票据
  desk/v1/signal.proto                    # 信令消息
  desk/v1/channel.proto                   # 设备间通道上的消息
  testdata/tickets.json                   # 跨语言测试向量（由 Go 生成）
server/
  go.mod
  internal/pb/desk/v1/*.pb.go             # 生成的 Go 代码（提交进仓库）
  internal/pb/pb_test.go                  # 生成代码的冒烟测试
  internal/ticket/ticket.go               # 签名密钥、签发、验签
  internal/ticket/ticket_test.go
  internal/ticket/vectors_test.go         # 生成并核对测试向量
core/
  Cargo.toml                              # Rust workspace
  crates/proto/                           # desk-proto：生成的消息类型
  crates/auth/                            # desk-auth：票据校验、设备密钥
    src/lib.rs
    src/ticket.rs                         # TicketVerifier
    src/device_key.rs                     # DeviceKey
    src/bin/desk-ticket-verify.rs         # 命令行校验工具
    tests/vectors.rs                      # 读取测试向量
    tests/cli.rs                          # 命令行工具的测试
```

约定：

- Go 模块名是 `desk/server`，生成代码的包路径是 `desk/server/internal/pb/desk/v1`，包名 `deskv1`。
- Rust crate 名是 `desk-proto` 和 `desk-auth`。其他 crate 通过 `desk_proto::prost` 使用 prost，不单独依赖它，避免版本不一致。
- 绝对时间采用服务端 Unix 毫秒，类型为 `int64` / `i64`，字段名以 `_ms` 结尾。视频帧的 `timestamp_us` 是相对时间。
- 所有命令都从当前工作树的仓库根目录执行，除非步骤里写了 `cd`。

---

### Task 1: 仓库骨架

**Files:**
- Create: `Makefile`
- Create: `README.md`
- Modify: `.gitignore`

- [x] **Step 1: 确认工具版本**

Run: `go version && cargo --version && buf --version`

Expected: Go 不低于 1.24，cargo 不低于 1.85，buf 不低于 1.40。例如：

```
go version go1.27.1 darwin/arm64
cargo 1.96.0 (30a34c682 2026-05-25)
1.50.0
```

任何一个缺失或版本过低就停下来，先安装。

- [x] **Step 2: 写 `.gitignore`**

把 `.gitignore` 的内容替换为：

```gitignore
.tmp/
core/target/
server/bin/
*.db
*.db-shm
*.db-wal
.DS_Store
```

- [x] **Step 3: 写 `Makefile`**

注意：Makefile 的命令行必须用 Tab 缩进，不能用空格。

```makefile
GOBIN := $(shell go env GOPATH)/bin

.PHONY: tools proto proto-lint test-go test-rust test

# 安装代码生成需要的 Go 插件
tools:
	go install google.golang.org/protobuf/cmd/protoc-gen-go@latest

# 由 proto/ 重新生成 Go 代码
proto:
	cd proto && PATH="$(GOBIN):$$PATH" buf generate

proto-lint:
	cd proto && buf lint

test-go:
	cd server && go test ./...

test-rust:
	cd core && cargo test --workspace

test: proto-lint test-go test-rust
```

- [x] **Step 4: 写 `README.md`**

```markdown
# Desk

企业内部使用的跨平台远程桌面系统。设计文档见 `docs/superpowers/specs/`。

## 目录

| 目录 | 语言 | 内容 |
|---|---|---|
| `proto/` | Protobuf | Go 与 Rust 共用的协议定义和测试向量 |
| `server/` | Go | 服务端 |
| `core/` | Rust | 客户端核心 |

## 开发环境

需要 Go 1.24 以上、Rust 1.85 以上、buf 1.40 以上。不需要单独安装 protoc。

## 常用命令

| 命令 | 作用 |
|---|---|
| `make tools` | 安装 Go 代码生成插件，首次使用前执行一次 |
| `make proto` | 修改 `proto/` 后重新生成 Go 代码 |
| `make test` | 检查协议定义并运行 Go 和 Rust 的全部测试 |

Rust 的协议代码在构建时自动生成，不需要手动执行命令。

修改票据格式后，用下面的命令重新生成跨语言测试向量：

    cd server && UPDATE_VECTORS=1 go test ./internal/ticket/ -run TestVectorsFile
```

- [x] **Step 5: Commit**

```bash
git add Makefile README.md .gitignore
git commit -m "chore: add repository skeleton"
```

---

### Task 2: 公共定义与票据消息，生成 Go 代码

**Files:**
- Create: `proto/buf.yaml`
- Create: `proto/buf.gen.yaml`
- Create: `proto/desk/v1/common.proto`
- Create: `proto/desk/v1/ticket.proto`
- Create: `server/go.mod`（由命令生成）
- Create: `server/internal/pb/desk/v1/common.pb.go`、`ticket.pb.go`（由命令生成）
- Test: `server/internal/pb/pb_test.go`

- [x] **Step 1: 写 `proto/buf.yaml`**

```yaml
version: v2
modules:
  - path: .
lint:
  use:
    - STANDARD
breaking:
  use:
    - FILE
```

- [x] **Step 2: 写 `proto/buf.gen.yaml`**

```yaml
version: v2
plugins:
  - local: protoc-gen-go
    out: ../server/internal/pb
    opt:
      - paths=source_relative
```

- [x] **Step 3: 写 `proto/desk/v1/common.proto`**

```protobuf
syntax = "proto3";

package desk.v1;

option go_package = "desk/server/internal/pb/desk/v1;deskv1";

// 一次会话被授予的权限。CONTROL 包含 VIEW。
enum Permission {
  PERMISSION_UNSPECIFIED = 0;
  PERMISSION_VIEW = 1;
  PERMISSION_CONTROL = 2;
}

// 连接被拒绝、会话失败或结束的原因。对应设计第 11 节。
enum Reason {
  REASON_UNSPECIFIED = 0;
  REASON_NOT_AUTHORIZED = 1;
  REASON_DEVICE_OFFLINE = 2;
  REASON_DEVICE_BUSY = 3;
  REASON_NO_ACTIVE_SESSION = 4;
  REASON_DESKTOP_UNAVAILABLE = 5;
  REASON_UNSUPPORTED_ENVIRONMENT = 6;
  REASON_RECONNECT_REFUSED = 7;
  REASON_PERMISSION_NOT_GRANTED = 8;
  REASON_TICKET_INVALID = 9;
  REASON_CONNECT_FAILED = 10;
  REASON_VERSION_MISMATCH = 11;
  REASON_REVOKED = 12;
  REASON_AUTH_CONFIRM_TIMEOUT = 13;
  REASON_LOCAL_SESSION_CHANGED = 14;
  REASON_CHANNEL_LOST = 15;
  // 任意一端主动结束会话。
  REASON_BYE = 16;
  // 以下三个只由服务端的超时收尾写入（设计 4.8 节）。
  REASON_NOT_CONNECTED = 17;
  REASON_ESTABLISH_TIMEOUT = 18;
  REASON_LOST_CONTACT = 19;
}
```

- [x] **Step 4: 写 `proto/desk/v1/ticket.proto`**

```protobuf
syntax = "proto3";

package desk.v1;

import "desk/v1/common.proto";

option go_package = "desk/server/internal/pb/desk/v1;deskv1";

// 会话票据。设计 4.5 节。
message SessionTicket {
  // 16 字节随机数，同时用于防重放。
  bytes ticket_id = 1;
  // 签名密钥编号。
  string key_id = 2;
  string session_id = 3;
  string user_id = 4;
  string username = 5;
  // 主控端为本次会话临时生成的 Ed25519 公钥，32 字节。
  bytes controller_pubkey = 6;
  string device_id = 7;
  Permission permission = 8;
  // 服务端时间，Unix 毫秒。
  int64 issued_at_ms = 9;
  int64 expires_at_ms = 10;
  // 自动重连时填原会话的编号，否则为空。
  string reconnect_of = 11;
}

// 签名后的票据。signature 是对 "desk-ticket-v1" || ticket 的 Ed25519 签名。
// 校验方必须先对 ticket 的原始字节验签，通过之后才解析。
message SignedTicket {
  // SessionTicket 序列化后的字节。
  bytes ticket = 1;
  bytes signature = 2;
}
```

- [x] **Step 5: 检查协议定义**

Run: `make proto-lint`

Expected: 没有任何输出，退出码 0。

- [x] **Step 6: 初始化 Go 模块**

```bash
mkdir -p server && cd server && go mod init desk/server && go get google.golang.org/protobuf@latest
```

Expected: 生成 `server/go.mod` 和 `server/go.sum`，`go.mod` 第一行是 `module desk/server`。

- [x] **Step 7: 写失败的测试 `server/internal/pb/pb_test.go`**

```go
package pb_test

import (
	"testing"

	"google.golang.org/protobuf/proto"

	deskv1 "desk/server/internal/pb/desk/v1"
)

func TestSessionTicketRoundTrip(t *testing.T) {
	in := &deskv1.SessionTicket{
		TicketId:         []byte("0123456789abcdef"),
		KeyId:            "k1",
		SessionId:        "s1",
		UserId:           "u1",
		Username:         "alice",
		ControllerPubkey: make([]byte, 32),
		DeviceId:         "d1",
		Permission:       deskv1.Permission_PERMISSION_CONTROL,
		IssuedAtMs:       1_800_000_000_000,
		ExpiresAtMs:      1_800_000_060_000,
		ReconnectOf:      "s0",
	}

	raw, err := proto.Marshal(in)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	var out deskv1.SessionTicket
	if err := proto.Unmarshal(raw, &out); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	if !proto.Equal(in, &out) {
		t.Fatalf("round trip changed the ticket:\n in: %v\nout: %v", in, &out)
	}
}
```

- [x] **Step 8: 运行测试，确认失败**

Run: `cd server && go test ./internal/pb/`

Expected: FAIL，错误信息包含 `package desk/server/internal/pb/desk/v1 is not in std` 或 `no required module provides package`。

- [x] **Step 9: 生成 Go 代码**

Run: `make tools && make proto`

Expected: 出现 `server/internal/pb/desk/v1/common.pb.go` 和 `server/internal/pb/desk/v1/ticket.pb.go`。

- [x] **Step 10: 运行测试，确认通过**

Run: `cd server && go mod tidy && go test ./internal/pb/`

Expected: `ok  	desk/server/internal/pb`

- [x] **Step 11: Commit**

```bash
git add proto server
git commit -m "feat(proto): add common and ticket messages with Go bindings"
```

---

### Task 3: 信令消息与通道消息

设计 §14 要求子项目 1 定义 `proto/` 的全部消息。这里把后续子项目要用的信令和通道消息一次定义完，本计划只验证它们能生成、能编解码。

**Files:**
- Create: `proto/desk/v1/signal.proto`
- Create: `proto/desk/v1/channel.proto`
- Create: `server/internal/pb/desk/v1/signal.pb.go`、`channel.pb.go`（由命令生成）
- Modify: `server/internal/pb/pb_test.go`

- [x] **Step 1: 写 `proto/desk/v1/signal.proto`**

```protobuf
syntax = "proto3";

package desk.v1;

import "desk/v1/common.proto";
import "desk/v1/ticket.proto";

option go_package = "desk/server/internal/pb/desk/v1;deskv1";

// 信令连接上的每一个 WebSocket 二进制帧都是一个 SignalMessage。设计 5.4 节。
message SignalMessage {
  oneof body {
    Challenge challenge = 1;
    DeviceAuth device_auth = 2;
    AuthOk auth_ok = 3;
    AuthRejected auth_rejected = 4;
    ControllerAuth controller_auth = 5;
    ConnectRequest connect_request = 6;
    ConnectResponse connect_response = 7;
    RelayRequest relay_request = 8;
    RelayInfo relay_info = 9;
    SessionEvent session_event = 10;
    SessionReport session_report = 11;
    SessionVerdict session_verdict = 12;
    Revoke revoke = 13;
    DeviceApproved device_approved = 14;
    AgentStatus agent_status = 15;
  }
}

// 服务端 -> 设备：认证挑战。
message Challenge {
  bytes nonce = 1;
  int64 server_time_ms = 2;
}

// 设备 -> 服务端：signature 是设备私钥对 "desk-signal-v1" || nonce 的签名。
message DeviceAuth {
  string device_id = 1;
  bytes signature = 2;
}

enum DeviceState {
  DEVICE_STATE_UNSPECIFIED = 0;
  DEVICE_STATE_PENDING = 1;
  DEVICE_STATE_ACTIVE = 2;
}

// 服务端 -> 设备：认证成功。
// 进程启动后第一次收到的 server_time_ms 就是票据校验用的启动基准时间（设计 4.5 节）。
message AuthOk {
  int64 server_time_ms = 1;
  DeviceState device_state = 2;
}

enum AuthRejectReason {
  AUTH_REJECT_REASON_UNSPECIFIED = 0;
  // 设备不存在或已被删除。设备应清除本地入网信息。
  AUTH_REJECT_REASON_UNKNOWN_DEVICE = 1;
  AUTH_REJECT_REASON_DISABLED = 2;
  AUTH_REJECT_REASON_BAD_SIGNATURE = 3;
}

message AuthRejected {
  AuthRejectReason reason = 1;
}

// 主控 -> 服务端：主控连接的第一条消息。
message ControllerAuth {
  string access_token = 1;
}

// 主控 -> 服务端 -> 被控。relay_addr 由服务端在转发时填入。
message ConnectRequest {
  SignedTicket ticket = 1;
  // 候选地址，形如 "192.168.1.5:40000" 或 "[fe80::1]:40000"。
  repeated string candidates = 2;
  string relay_addr = 3;
}

// 被控 -> 服务端 -> 主控。
message ConnectResponse {
  string session_id = 1;
  bool accepted = 2;
  // accepted 为 false 时的原因。
  Reason reason = 3;
  repeated string candidates = 4;
}

message RelayRequest {
  string session_id = 1;
}

// 服务端 -> 两端：中继通道的绑定信息。设计 5.5 节。
message RelayInfo {
  string session_id = 1;
  fixed64 channel_id = 2;
  // 0 表示主控端，1 表示被控端。
  uint32 side = 3;
  int64 expires_at_ms = 4;
  // HMAC-SHA256(共享密钥, channel_id || side || expires_at_ms)。
  bytes bind_token = 5;
}

enum SessionEventType {
  SESSION_EVENT_TYPE_UNSPECIFIED = 0;
  SESSION_EVENT_TYPE_RESERVED = 1;
  SESSION_EVENT_TYPE_ESTABLISHED = 2;
  SESSION_EVENT_TYPE_ENDED = 3;
  SESSION_EVENT_TYPE_FAILED = 4;
}

enum ConnectionPath {
  CONNECTION_PATH_UNSPECIFIED = 0;
  CONNECTION_PATH_DIRECT = 1;
  CONNECTION_PATH_RELAY = 2;
}

// 被控 -> 服务端：会话状态变化，用于审计。可重复发送。设计 4.8 节。
message SessionEvent {
  string session_id = 1;
  SessionEventType type = 2;
  // 事件发生的时间，按服务端时间校正。
  int64 at_ms = 3;
  ConnectionPath path = 4;
  Reason reason = 5;
}

enum ReportedState {
  REPORTED_STATE_UNSPECIFIED = 0;
  REPORTED_STATE_RESERVED = 1;
  REPORTED_STATE_ESTABLISHED = 2;
}

message ReportedSession {
  string session_id = 1;
  ReportedState state = 2;
}

// 被控 -> 服务端：当前已预留和已建立的会话。设计 4.7 节。
message SessionReport {
  repeated ReportedSession sessions = 1;
}

message Verdict {
  string session_id = 1;
  // true 表示会话可以继续，这是一次授权确认。
  bool proceed = 2;
  // proceed 为 false 时的原因。
  Reason reason = 3;
}

// 服务端 -> 被控：对 SessionReport 的答复。
message SessionVerdict {
  repeated Verdict verdicts = 1;
}

// 服务端 -> 被控：立即结束指定会话。
message Revoke {
  string session_id = 1;
  Reason reason = 2;
}

// 服务端 -> 被控：待审批的设备已被批准。
message DeviceApproved {}

// 被控 -> 服务端：本机能否提供桌面。设计 8.7 节。
message AgentStatus {
  bool desktop_available = 1;
  // desktop_available 为 false 时的原因。
  Reason unavailable_reason = 2;
}
```

- [x] **Step 2: 写 `proto/desk/v1/channel.proto`**

```protobuf
syntax = "proto3";

package desk.v1;

import "desk/v1/common.proto";

option go_package = "desk/server/internal/pb/desk/v1;deskv1";

// 通道上每条流的业务类型。设计第 7 节。
enum Service {
  SERVICE_UNSPECIFIED = 0;
  SERVICE_CONTROL = 1;
  SERVICE_VIDEO = 2;
  SERVICE_INPUT = 3;
}

// 每条流的第一条消息。
message StreamHeader {
  Service service = 1;
}

enum VideoCodec {
  VIDEO_CODEC_UNSPECIFIED = 0;
  VIDEO_CODEC_H264 = 1;
  VIDEO_CODEC_VP9 = 2;
}

// 控制流上的消息。
message ControlMessage {
  oneof body {
    Hello hello = 1;
    HelloAck hello_ack = 2;
    RequestKeyframe request_keyframe = 3;
    DesktopState desktop_state = 4;
    Bye bye = 5;
    SessionEnd session_end = 6;
  }
}

// 主控 -> 被控。收到有效的 Hello 是会话进入「已建立」的触发点。
message Hello {
  uint32 protocol_version = 1;
  string client_version = 2;
}

// 被控 -> 主控。
message HelloAck {
  bool ok = 1;
  // ok 为 false 时的原因，例如 REASON_VERSION_MISMATCH。
  Reason reason = 2;
  Permission permission = 3;
  VideoCodec codec = 4;
  uint32 width = 5;
  uint32 height = 6;
  // 初始桌面代次，固定为 1。
  uint32 desktop_epoch = 7;
}

message RequestKeyframe {}

// 被控 -> 主控：桌面可用或暂不可用。设计 8.7 节。
message DesktopState {
  bool available = 1;
  // available 为 false 时的原因。
  Reason reason = 2;
  // available 为 true 时带新的桌面代次。
  uint32 desktop_epoch = 3;
}

// 任意一端主动结束会话。
message Bye {
  Reason reason = 1;
}

// 被控 -> 主控：会话被被控端结束。
message SessionEnd {
  Reason reason = 1;
}

// 视频流上每一帧的帧头，后面紧跟 payload_len 字节的码流。
message FrameHeader {
  uint64 seq = 1;
  uint64 timestamp_us = 2;
  bool keyframe = 3;
  VideoCodec codec = 4;
  uint32 width = 5;
  uint32 height = 6;
  uint32 desktop_epoch = 7;
  uint32 payload_len = 8;
}

enum MouseButtonKind {
  MOUSE_BUTTON_KIND_UNSPECIFIED = 0;
  MOUSE_BUTTON_KIND_LEFT = 1;
  MOUSE_BUTTON_KIND_RIGHT = 2;
  MOUSE_BUTTON_KIND_MIDDLE = 3;
}

// 输入流上的消息。被控端丢弃 desktop_epoch 不等于当前代次的事件。
message InputEvent {
  uint32 desktop_epoch = 1;
  oneof event {
    MouseMove mouse_move = 2;
    MouseButton mouse_button = 3;
    MouseWheel mouse_wheel = 4;
    KeyEvent key = 5;
  }
}

// 坐标是相对于被采集显示器的归一化值，范围 0 到 1。
message MouseMove {
  float x = 1;
  float y = 2;
}

message MouseButton {
  MouseButtonKind button = 1;
  bool down = 2;
}

message MouseWheel {
  float dx = 1;
  float dy = 2;
}

// 物理键位，用 USB HID 用途码表示。
message KeyEvent {
  uint32 usb_hid_usage = 1;
  bool down = 2;
}
```

- [x] **Step 3: 检查协议定义**

Run: `make proto-lint`

Expected: 没有任何输出，退出码 0。

- [x] **Step 4: 在 `server/internal/pb/pb_test.go` 末尾追加失败的测试**

```go
func TestSignalMessageOneof(t *testing.T) {
	in := &deskv1.SignalMessage{
		Body: &deskv1.SignalMessage_SessionVerdict{
			SessionVerdict: &deskv1.SessionVerdict{
				Verdicts: []*deskv1.Verdict{
					{SessionId: "s1", Proceed: true},
					{SessionId: "s2", Proceed: false, Reason: deskv1.Reason_REASON_REVOKED},
				},
			},
		},
	}

	raw, err := proto.Marshal(in)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	var out deskv1.SignalMessage
	if err := proto.Unmarshal(raw, &out); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	verdicts := out.GetSessionVerdict().GetVerdicts()
	if len(verdicts) != 2 {
		t.Fatalf("got %d verdicts, want 2", len(verdicts))
	}
	if verdicts[1].GetReason() != deskv1.Reason_REASON_REVOKED {
		t.Fatalf("got reason %v, want REASON_REVOKED", verdicts[1].GetReason())
	}
}

func TestInputEventCarriesDesktopEpoch(t *testing.T) {
	in := &deskv1.InputEvent{
		DesktopEpoch: 3,
		Event:        &deskv1.InputEvent_Key{Key: &deskv1.KeyEvent{UsbHidUsage: 0x04, Down: true}},
	}

	raw, err := proto.Marshal(in)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	var out deskv1.InputEvent
	if err := proto.Unmarshal(raw, &out); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	if out.GetDesktopEpoch() != 3 || out.GetKey().GetUsbHidUsage() != 0x04 {
		t.Fatalf("unexpected event: %v", &out)
	}
}
```

- [x] **Step 5: 运行测试，确认失败**

Run: `cd server && go test ./internal/pb/`

Expected: FAIL，错误信息包含 `undefined: deskv1.SignalMessage`。

- [x] **Step 6: 重新生成 Go 代码**

Run: `make proto`

Expected: 出现 `server/internal/pb/desk/v1/signal.pb.go` 和 `channel.pb.go`。

- [x] **Step 7: 运行测试，确认通过**

Run: `cd server && go test ./internal/pb/`

Expected: `ok  	desk/server/internal/pb`

- [x] **Step 8: Commit**

```bash
git add proto server
git commit -m "feat(proto): add signal and channel messages"
```

---

### Task 4: Rust workspace 与 `desk-proto`

**Files:**
- Create: `core/Cargo.toml`
- Create: `core/crates/proto/Cargo.toml`
- Create: `core/crates/proto/build.rs`
- Create: `core/crates/proto/src/lib.rs`
- Test: `core/crates/proto/tests/roundtrip.rs`

- [x] **Step 1: 写 `core/Cargo.toml`**

```toml
[workspace]
resolver = "3"
members = ["crates/proto"]

[workspace.package]
version = "0.1.0"
edition = "2024"
publish = false
```

- [x] **Step 2: 写 `core/crates/proto/Cargo.toml`**

```toml
[package]
name = "desk-proto"
version.workspace = true
edition.workspace = true
publish.workspace = true

[dependencies]

[build-dependencies]
```

- [x] **Step 3: 添加依赖**

```bash
cd core/crates/proto && cargo add prost && cargo add --build prost-build protoc-bin-vendored
```

Expected: `Cargo.toml` 的 `[dependencies]` 里出现 `prost`，`[build-dependencies]` 里出现 `prost-build` 和 `protoc-bin-vendored`。`prost` 和 `prost-build` 的主次版本号必须相同（例如都是 0.14）；不同的话，把较新的那个改成与另一个一致。

- [x] **Step 4: 写失败的测试 `core/crates/proto/tests/roundtrip.rs`**

```rust
use desk_proto::prost::Message;
use desk_proto::v1::{
    Permission, Reason, SessionTicket, SessionVerdict, SignalMessage, Verdict, signal_message,
};

#[test]
fn session_ticket_round_trip() {
    let ticket = SessionTicket {
        ticket_id: b"0123456789abcdef".to_vec(),
        key_id: "k1".into(),
        session_id: "s1".into(),
        user_id: "u1".into(),
        username: "alice".into(),
        controller_pubkey: vec![0u8; 32],
        device_id: "d1".into(),
        permission: Permission::Control as i32,
        issued_at_ms: 1_800_000_000_000,
        expires_at_ms: 1_800_000_060_000,
        reconnect_of: "s0".into(),
    };

    let raw = ticket.encode_to_vec();
    let back = SessionTicket::decode(raw.as_slice()).expect("decode");

    assert_eq!(ticket, back);
    assert_eq!(back.permission(), Permission::Control);
}

#[test]
fn signal_message_oneof_round_trip() {
    let message = SignalMessage {
        body: Some(signal_message::Body::SessionVerdict(SessionVerdict {
            verdicts: vec![Verdict {
                session_id: "s2".into(),
                proceed: false,
                reason: Reason::Revoked as i32,
            }],
        })),
    };

    let raw = message.encode_to_vec();
    let back = SignalMessage::decode(raw.as_slice()).expect("decode");

    let Some(signal_message::Body::SessionVerdict(verdict)) = back.body else {
        panic!("expected a SessionVerdict body");
    };
    assert_eq!(verdict.verdicts[0].reason(), Reason::Revoked);
}
```

- [x] **Step 5: 写一个空的 `core/crates/proto/src/lib.rs`，运行测试，确认失败**

`core/crates/proto/src/lib.rs`：

```rust
//! 由 `proto/` 生成的消息类型。
```

Run: `cd core && cargo test -p desk-proto`

Expected: 编译失败，错误信息包含 `unresolved import `desk_proto::prost`` 或 `could not find `v1` in `desk_proto``。

- [x] **Step 6: 写 `core/crates/proto/build.rs`**

```rust
//! 构建时由 `proto/` 生成 Rust 代码。
//! protoc 用 `protoc-bin-vendored` 自带的二进制，不依赖系统里安装的 protoc。

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 本文件在 core/crates/proto/，仓库根目录在上三级。
    let proto_root = "../../../proto";
    let files: Vec<String> = ["common", "ticket", "signal", "channel"]
        .iter()
        .map(|name| format!("{proto_root}/desk/v1/{name}.proto"))
        .collect();

    for file in &files {
        println!("cargo:rerun-if-changed={file}");
    }

    let mut config = prost_build::Config::new();
    config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    config.compile_protos(&files, &[proto_root])?;
    Ok(())
}
```

- [x] **Step 7: 写 `core/crates/proto/src/lib.rs`**

```rust
//! 由 `proto/` 生成的消息类型。
//!
//! 其他 crate 通过 `desk_proto::prost` 使用 prost，不要单独依赖它，
//! 这样整个 workspace 只有一个 prost 版本。

pub use prost;

/// `desk.v1` 包里的全部消息和枚举。
pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/desk.v1.rs"));
}
```

- [x] **Step 8: 运行测试，确认通过**

Run: `cd core && cargo test -p desk-proto`

Expected: `test result: ok. 2 passed`

- [x] **Step 9: Commit**

`Cargo.lock` 要提交，因为这个 workspace 最终产出可执行文件。

```bash
git add core
git commit -m "feat(core): add workspace and desk-proto crate"
```

---

### Task 5: Go 票据签发

**Files:**
- Create: `server/internal/ticket/ticket.go`
- Test: `server/internal/ticket/ticket_test.go`

这个包只负责三件事：管理签名密钥、给票据签名、验签。票据里填什么内容由 1c 的会话模块决定。

- [x] **Step 1: 写失败的测试 `server/internal/ticket/ticket_test.go`**

```go
package ticket

import (
	"bytes"
	"crypto/ed25519"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"google.golang.org/protobuf/proto"

	deskv1 "desk/server/internal/pb/desk/v1"
)

func testSigner(t *testing.T) *Signer {
	t.Helper()
	s, err := NewSignerFromSeed(bytes.Repeat([]byte{1}, ed25519.SeedSize))
	if err != nil {
		t.Fatalf("NewSignerFromSeed: %v", err)
	}
	return s
}

func validTicket() *deskv1.SessionTicket {
	return &deskv1.SessionTicket{
		TicketId:         bytes.Repeat([]byte{7}, 16),
		SessionId:        "sess-1",
		UserId:           "user-1",
		Username:         "alice",
		ControllerPubkey: bytes.Repeat([]byte{9}, 32),
		DeviceId:         "dev-1",
		Permission:       deskv1.Permission_PERMISSION_CONTROL,
		IssuedAtMs:       1_800_000_000_000,
		ExpiresAtMs:      1_800_000_060_000,
	}
}

func TestSignThenVerify(t *testing.T) {
	s := testSigner(t)

	signed, err := s.Sign(validTicket())
	if err != nil {
		t.Fatalf("Sign: %v", err)
	}
	got, err := Verify(s.PublicKey(), signed)
	if err != nil {
		t.Fatalf("Verify: %v", err)
	}

	want := validTicket()
	want.KeyId = s.KeyID()
	if !proto.Equal(got, want) {
		t.Fatalf("verified ticket differs:\n got: %v\nwant: %v", got, want)
	}
}

func TestSignDoesNotModifyInput(t *testing.T) {
	s := testSigner(t)
	in := validTicket()

	if _, err := s.Sign(in); err != nil {
		t.Fatalf("Sign: %v", err)
	}
	if in.GetKeyId() != "" {
		t.Fatalf("Sign wrote key_id %q into the caller's ticket", in.GetKeyId())
	}
}

func TestVerifyRejectsTamperedTicket(t *testing.T) {
	s := testSigner(t)
	signed, err := s.Sign(validTicket())
	if err != nil {
		t.Fatalf("Sign: %v", err)
	}

	signed.Ticket[len(signed.Ticket)-1] ^= 0x01

	if _, err := Verify(s.PublicKey(), signed); err == nil {
		t.Fatal("Verify accepted a tampered ticket")
	}
}

func TestVerifyRejectsOtherKey(t *testing.T) {
	s := testSigner(t)
	other, err := NewSignerFromSeed(bytes.Repeat([]byte{2}, ed25519.SeedSize))
	if err != nil {
		t.Fatalf("NewSignerFromSeed: %v", err)
	}
	signed, err := s.Sign(validTicket())
	if err != nil {
		t.Fatalf("Sign: %v", err)
	}

	if _, err := Verify(other.PublicKey(), signed); err == nil {
		t.Fatal("Verify accepted a ticket signed by another key")
	}
}

func TestSignRejectsIncompleteTicket(t *testing.T) {
	cases := []struct {
		name   string
		mutate func(*deskv1.SessionTicket)
		want   string
	}{
		{"short ticket_id", func(x *deskv1.SessionTicket) { x.TicketId = []byte{1, 2} }, "ticket_id"},
		{"empty session_id", func(x *deskv1.SessionTicket) { x.SessionId = "" }, "session_id"},
		{"empty user_id", func(x *deskv1.SessionTicket) { x.UserId = "" }, "user_id"},
		{"short controller_pubkey", func(x *deskv1.SessionTicket) { x.ControllerPubkey = []byte{1} }, "controller_pubkey"},
		{"empty device_id", func(x *deskv1.SessionTicket) { x.DeviceId = "" }, "device_id"},
		{"unspecified permission", func(x *deskv1.SessionTicket) { x.Permission = deskv1.Permission_PERMISSION_UNSPECIFIED }, "permission"},
		{"expiry not after issue", func(x *deskv1.SessionTicket) { x.ExpiresAtMs = x.IssuedAtMs }, "expires_at_ms"},
	}
	s := testSigner(t)

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			in := validTicket()
			tc.mutate(in)

			_, err := s.Sign(in)
			if err == nil {
				t.Fatal("Sign accepted an incomplete ticket")
			}
			if !strings.Contains(err.Error(), tc.want) {
				t.Fatalf("error %q does not mention %q", err, tc.want)
			}
		})
	}
}

func TestKeyIDIsStableForAKey(t *testing.T) {
	a := testSigner(t)
	b := testSigner(t)

	if a.KeyID() == "" || a.KeyID() != b.KeyID() {
		t.Fatalf("key ids differ for the same seed: %q vs %q", a.KeyID(), b.KeyID())
	}
	if len(a.KeyID()) != 16 {
		t.Fatalf("key id %q is not 16 hex characters", a.KeyID())
	}
}

func TestLoadOrCreateSignerPersistsKey(t *testing.T) {
	path := filepath.Join(t.TempDir(), "keys", "ticket_signing.key")

	first, err := LoadOrCreateSigner(path)
	if err != nil {
		t.Fatalf("first LoadOrCreateSigner: %v", err)
	}
	second, err := LoadOrCreateSigner(path)
	if err != nil {
		t.Fatalf("second LoadOrCreateSigner: %v", err)
	}

	if !first.PublicKey().Equal(second.PublicKey()) {
		t.Fatal("reloading produced a different key")
	}
	if runtime.GOOS != "windows" {
		info, err := os.Stat(path)
		if err != nil {
			t.Fatalf("stat: %v", err)
		}
		if perm := info.Mode().Perm(); perm != 0o600 {
			t.Fatalf("key file mode is %o, want 600", perm)
		}
	}
}

func TestLoadOrCreateSignerRejectsCorruptFile(t *testing.T) {
	path := filepath.Join(t.TempDir(), "ticket_signing.key")
	if err := os.WriteFile(path, []byte("not hex"), 0o600); err != nil {
		t.Fatalf("write: %v", err)
	}

	if _, err := LoadOrCreateSigner(path); err == nil {
		t.Fatal("LoadOrCreateSigner accepted a corrupt key file")
	}
}
```

- [x] **Step 2: 运行测试，确认失败**

Run: `cd server && go test ./internal/ticket/`

Expected: FAIL，错误信息包含 `undefined: NewSignerFromSeed`。

- [x] **Step 3: 写实现 `server/internal/ticket/ticket.go`**

```go
// Package ticket 管理票据签名密钥，并对会话票据签名和验签。
// 票据格式见设计 4.5 节。
package ticket

import (
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"google.golang.org/protobuf/proto"

	deskv1 "desk/server/internal/pb/desk/v1"
)

// SignContext 是签名时拼在票据字节前面的固定前缀，防止签名被挪用到其他用途。
const SignContext = "desk-ticket-v1"

const (
	ticketIDSize = 16
	pubkeySize   = ed25519.PublicKeySize
)

// Signer 持有一把票据签名私钥。
type Signer struct {
	keyID string
	priv  ed25519.PrivateKey
}

// NewSignerFromSeed 由 32 字节种子构造 Signer。
func NewSignerFromSeed(seed []byte) (*Signer, error) {
	if len(seed) != ed25519.SeedSize {
		return nil, fmt.Errorf("ticket: seed must be %d bytes, got %d", ed25519.SeedSize, len(seed))
	}
	priv := ed25519.NewKeyFromSeed(seed)
	return &Signer{keyID: KeyID(priv.Public().(ed25519.PublicKey)), priv: priv}, nil
}

// LoadOrCreateSigner 从 path 读取签名密钥；文件不存在时生成一把新的并写入。
// 文件内容是种子的十六进制，权限 0600。
func LoadOrCreateSigner(path string) (*Signer, error) {
	raw, err := os.ReadFile(path)
	if errors.Is(err, os.ErrNotExist) {
		return createSigner(path)
	}
	if err != nil {
		return nil, fmt.Errorf("ticket: read signing key: %w", err)
	}
	seed, err := hex.DecodeString(strings.TrimSpace(string(raw)))
	if err != nil {
		return nil, fmt.Errorf("ticket: signing key file %s is not hex: %w", path, err)
	}
	return NewSignerFromSeed(seed)
}

func createSigner(path string) (*Signer, error) {
	seed := make([]byte, ed25519.SeedSize)
	if _, err := rand.Read(seed); err != nil {
		return nil, fmt.Errorf("ticket: generate signing key: %w", err)
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return nil, fmt.Errorf("ticket: create key directory: %w", err)
	}
	// O_EXCL：如果另一个进程抢先创建了文件，这里报错而不是覆盖它。
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return nil, fmt.Errorf("ticket: create signing key file: %w", err)
	}
	if _, err := f.WriteString(hex.EncodeToString(seed) + "\n"); err != nil {
		f.Close()
		return nil, fmt.Errorf("ticket: write signing key: %w", err)
	}
	if err := f.Close(); err != nil {
		return nil, fmt.Errorf("ticket: close signing key file: %w", err)
	}
	return NewSignerFromSeed(seed)
}

// KeyID 由公钥算出密钥编号：SHA-256 的前 8 字节，十六进制。
func KeyID(pub ed25519.PublicKey) string {
	sum := sha256.Sum256(pub)
	return hex.EncodeToString(sum[:8])
}

// KeyID 返回这把密钥的编号。
func (s *Signer) KeyID() string { return s.keyID }

// PublicKey 返回公钥。设备入网时拿到它，此后只信任这把公钥签出的票据。
func (s *Signer) PublicKey() ed25519.PublicKey {
	return s.priv.Public().(ed25519.PublicKey)
}

// Sign 检查票据字段，填入 key_id，然后签名。传入的票据不会被修改。
func (s *Signer) Sign(t *deskv1.SessionTicket) (*deskv1.SignedTicket, error) {
	if err := validate(t); err != nil {
		return nil, err
	}
	c := proto.Clone(t).(*deskv1.SessionTicket)
	c.KeyId = s.keyID
	return signRaw(s.priv, c)
}

// signRaw 不做任何检查，直接序列化并签名。测试向量用它构造不合规的票据。
func signRaw(priv ed25519.PrivateKey, t *deskv1.SessionTicket) (*deskv1.SignedTicket, error) {
	raw, err := proto.MarshalOptions{Deterministic: true}.Marshal(t)
	if err != nil {
		return nil, fmt.Errorf("ticket: marshal: %w", err)
	}
	return &deskv1.SignedTicket{
		Ticket:    raw,
		Signature: ed25519.Sign(priv, signingInput(raw)),
	}, nil
}

// Verify 先对票据的原始字节验签，通过之后才解析。
func Verify(pub ed25519.PublicKey, st *deskv1.SignedTicket) (*deskv1.SessionTicket, error) {
	if !ed25519.Verify(pub, signingInput(st.GetTicket()), st.GetSignature()) {
		return nil, errors.New("ticket: bad signature")
	}
	var t deskv1.SessionTicket
	if err := proto.Unmarshal(st.GetTicket(), &t); err != nil {
		return nil, fmt.Errorf("ticket: unmarshal: %w", err)
	}
	return &t, nil
}

func signingInput(raw []byte) []byte {
	out := make([]byte, 0, len(SignContext)+len(raw))
	out = append(out, SignContext...)
	return append(out, raw...)
}

func validate(t *deskv1.SessionTicket) error {
	switch {
	case len(t.GetTicketId()) != ticketIDSize:
		return fmt.Errorf("ticket: ticket_id must be %d bytes", ticketIDSize)
	case t.GetSessionId() == "":
		return errors.New("ticket: session_id is empty")
	case t.GetUserId() == "":
		return errors.New("ticket: user_id is empty")
	case len(t.GetControllerPubkey()) != pubkeySize:
		return fmt.Errorf("ticket: controller_pubkey must be %d bytes", pubkeySize)
	case t.GetDeviceId() == "":
		return errors.New("ticket: device_id is empty")
	case t.GetPermission() != deskv1.Permission_PERMISSION_VIEW &&
		t.GetPermission() != deskv1.Permission_PERMISSION_CONTROL:
		return errors.New("ticket: permission must be VIEW or CONTROL")
	case t.GetExpiresAtMs() <= t.GetIssuedAtMs():
		return errors.New("ticket: expires_at_ms must be after issued_at_ms")
	}
	return nil
}
```

- [x] **Step 4: 运行测试，确认通过**

Run: `cd server && go test ./internal/ticket/`

Expected: `ok  	desk/server/internal/ticket`

- [x] **Step 5: Commit**

```bash
git add server
git commit -m "feat(server): sign and verify session tickets"
```

---

### Task 6: Rust 票据校验（签名、字段、设备、时间窗口）

实现设计 §4.5 的前三条规则。启动基准时间和防重放在 Task 7。

**Files:**
- Modify: `core/Cargo.toml`
- Create: `core/crates/auth/Cargo.toml`
- Create: `core/crates/auth/src/lib.rs`
- Create: `core/crates/auth/src/ticket.rs`

- [x] **Step 1: 把 `desk-auth` 加进 workspace**

`core/Cargo.toml` 的 `members` 改为：

```toml
members = ["crates/proto", "crates/auth"]
```

- [x] **Step 2: 写 `core/crates/auth/Cargo.toml`**

```toml
[package]
name = "desk-auth"
version.workspace = true
edition.workspace = true
publish.workspace = true

[dependencies]
desk-proto = { path = "../proto" }

[dev-dependencies]
```

- [x] **Step 3: 添加依赖**

```bash
cd core/crates/auth \
  && cargo add ed25519-dalek@2 --features rand_core \
  && cargo add rand_core@0.6 --features getrandom \
  && cargo add thiserror hex \
  && cargo add --dev serde --features derive \
  && cargo add --dev serde_json tempfile
```

Expected: 命令成功，`Cargo.toml` 里出现这些依赖。`ed25519-dalek` 必须是 2.x，`rand_core` 必须是 0.6.x，两者要配套。

- [x] **Step 4: 写 `core/crates/auth/src/lib.rs`**

```rust
//! 设备密钥与票据校验。设计 4.1 节和 4.5 节。

mod ticket;

pub use ticket::{
    CLOCK_SKEW_MS, REPLAY_RETENTION_MS, TICKET_SIGN_CONTEXT, TicketError, TicketVerifier,
    TrustedKey,
};
```

- [x] **Step 5: 写带失败测试的 `core/crates/auth/src/ticket.rs`**

先只写常量、类型和测试，`accept` 留空实现，让测试能编译并失败。

```rust
//! 被控端对会话票据的校验。规则见设计 4.5 节。

use std::collections::HashMap;

use desk_proto::prost::Message;
use desk_proto::v1::{Permission, SessionTicket, SignedTicket};
use ed25519_dalek::{Signature, VerifyingKey};

/// 签名时拼在票据字节前面的固定前缀。必须与服务端一致。
pub const TICKET_SIGN_CONTEXT: &[u8] = b"desk-ticket-v1";

/// 校验票据时间时允许的误差。
pub const CLOCK_SKEW_MS: i64 = 30_000;

/// 防重放记录在票据过期后还要保留多久。必须大于 `CLOCK_SKEW_MS`，
/// 这样在票据仍可能被接受的整个时间段里，记录都还在。
pub const REPLAY_RETENTION_MS: i64 = 60_000;

const TICKET_ID_LEN: usize = 16;
const PUBKEY_LEN: usize = 32;

/// 票据被拒绝的原因。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TicketError {
    #[error("signature does not match any trusted key")]
    BadSignature,
    #[error("ticket bytes are not a valid SessionTicket")]
    Malformed,
    #[error("key_id does not match the key that signed the ticket")]
    UnknownKey,
    #[error("ticket field `{0}` is invalid")]
    BadField(&'static str),
    #[error("ticket is for another device")]
    WrongDevice,
    #[error("ticket is not valid yet")]
    NotYetValid,
    #[error("ticket is past its latest acceptance time")]
    Expired,
    #[error("boot baseline is not set")]
    NoBootBaseline,
    #[error("ticket was issued before this process started")]
    IssuedBeforeBoot,
    #[error("ticket was already used")]
    Replayed,
}

/// 设备入网时保存下来的票据签名公钥。
#[derive(Debug, Clone)]
pub struct TrustedKey {
    pub key_id: String,
    pub key: VerifyingKey,
}

impl TrustedKey {
    pub fn from_bytes(
        key_id: impl Into<String>,
        bytes: &[u8; 32],
    ) -> Result<Self, ed25519_dalek::SignatureError> {
        Ok(Self { key_id: key_id.into(), key: VerifyingKey::from_bytes(bytes)? })
    }
}

/// 校验票据并记住已经用过的票据。一台设备一个实例。
#[derive(Debug)]
pub struct TicketVerifier {
    device_id: String,
    keys: Vec<TrustedKey>,
    boot_baseline_ms: Option<i64>,
    /// ticket_id -> 这条记录可以清理的时间。
    seen: HashMap<[u8; TICKET_ID_LEN], i64>,
}

impl TicketVerifier {
    pub fn new(device_id: impl Into<String>, keys: Vec<TrustedKey>) -> Self {
        Self { device_id: device_id.into(), keys, boot_baseline_ms: None, seen: HashMap::new() }
    }

    /// 校验票据。`now_ms` 是按服务端时间校正过的当前时间。
    pub fn accept(
        &mut self,
        signed: &SignedTicket,
        now_ms: i64,
    ) -> Result<SessionTicket, TicketError> {
        let _ = (signed, now_ms);
        Err(TicketError::Malformed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    /// 测试里的「票据签发时间」。
    const T0: i64 = 1_800_000_000_000;
    const EXPIRES: i64 = T0 + 60_000;

    fn signing_key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn base_ticket() -> SessionTicket {
        SessionTicket {
            ticket_id: vec![7u8; 16],
            key_id: "test-key".into(),
            session_id: "sess-1".into(),
            user_id: "user-1".into(),
            username: "alice".into(),
            controller_pubkey: vec![9u8; 32],
            device_id: "dev-1".into(),
            permission: Permission::Control as i32,
            issued_at_ms: T0,
            expires_at_ms: EXPIRES,
            reconnect_of: String::new(),
        }
    }

    fn sign(key: &SigningKey, ticket: &SessionTicket) -> SignedTicket {
        let raw = ticket.encode_to_vec();
        let mut message = TICKET_SIGN_CONTEXT.to_vec();
        message.extend_from_slice(&raw);
        SignedTicket { ticket: raw, signature: key.sign(&message).to_bytes().to_vec() }
    }

    fn verifier() -> TicketVerifier {
        let trusted =
            TrustedKey { key_id: "test-key".into(), key: signing_key(1).verifying_key() };
        TicketVerifier::new("dev-1", vec![trusted])
    }

    fn accept_with(mutate: impl FnOnce(&mut SessionTicket), now_ms: i64) -> Result<SessionTicket, TicketError> {
        let mut ticket = base_ticket();
        mutate(&mut ticket);
        verifier().accept(&sign(&signing_key(1), &ticket), now_ms)
    }

    #[test]
    fn accepts_a_valid_ticket() {
        let ticket = accept_with(|_| {}, T0 + 1_000).expect("valid ticket");
        assert_eq!(ticket.session_id, "sess-1");
        assert_eq!(ticket.permission(), Permission::Control);
    }

    #[test]
    fn rejects_a_tampered_payload() {
        let mut signed = sign(&signing_key(1), &base_ticket());
        let last = signed.ticket.len() - 1;
        signed.ticket[last] ^= 0x01;

        assert_eq!(verifier().accept(&signed, T0 + 1_000), Err(TicketError::BadSignature));
    }

    #[test]
    fn rejects_a_ticket_signed_by_an_untrusted_key() {
        let signed = sign(&signing_key(2), &base_ticket());

        assert_eq!(verifier().accept(&signed, T0 + 1_000), Err(TicketError::BadSignature));
    }

    #[test]
    fn rejects_a_signature_of_the_wrong_length() {
        let mut signed = sign(&signing_key(1), &base_ticket());
        signed.signature.truncate(10);

        assert_eq!(verifier().accept(&signed, T0 + 1_000), Err(TicketError::BadSignature));
    }

    #[test]
    fn rejects_a_signature_made_without_the_context_prefix() {
        let raw = base_ticket().encode_to_vec();
        let signed = SignedTicket {
            signature: signing_key(1).sign(&raw).to_bytes().to_vec(),
            ticket: raw,
        };

        assert_eq!(verifier().accept(&signed, T0 + 1_000), Err(TicketError::BadSignature));
    }

    #[test]
    fn rejects_a_key_id_that_differs_from_the_signing_key() {
        let result = accept_with(|t| t.key_id = "other-key".into(), T0 + 1_000);
        assert_eq!(result, Err(TicketError::UnknownKey));
    }

    #[test]
    fn rejects_bad_fields() {
        let cases: Vec<(&'static str, Box<dyn FnOnce(&mut SessionTicket)>)> = vec![
            ("ticket_id", Box::new(|t: &mut SessionTicket| t.ticket_id = vec![1, 2, 3])),
            ("controller_pubkey", Box::new(|t: &mut SessionTicket| t.controller_pubkey = vec![1])),
            ("permission", Box::new(|t: &mut SessionTicket| t.permission = Permission::Unspecified as i32)),
            ("permission", Box::new(|t: &mut SessionTicket| t.permission = 99)),
            ("session_id", Box::new(|t: &mut SessionTicket| t.session_id.clear())),
            ("user_id", Box::new(|t: &mut SessionTicket| t.user_id.clear())),
            ("expires_at_ms", Box::new(|t: &mut SessionTicket| t.expires_at_ms = t.issued_at_ms)),
        ];

        for (field, mutate) in cases {
            assert_eq!(
                accept_with(mutate, T0 + 1_000),
                Err(TicketError::BadField(field)),
                "field {field}"
            );
        }
    }

    #[test]
    fn rejects_a_ticket_for_another_device() {
        let result = accept_with(|t| t.device_id = "dev-other".into(), T0 + 1_000);
        assert_eq!(result, Err(TicketError::WrongDevice));
    }

    #[test]
    fn accepts_up_to_the_skew_before_issue() {
        assert!(accept_with(|_| {}, T0 - CLOCK_SKEW_MS).is_ok());
        assert_eq!(accept_with(|_| {}, T0 - CLOCK_SKEW_MS - 1), Err(TicketError::NotYetValid));
    }

    #[test]
    fn accepts_up_to_the_skew_after_expiry() {
        assert!(accept_with(|_| {}, EXPIRES + CLOCK_SKEW_MS).is_ok());
        assert_eq!(accept_with(|_| {}, EXPIRES + CLOCK_SKEW_MS + 1), Err(TicketError::Expired));
    }
}
```

- [x] **Step 6: 运行测试，确认失败**

Run: `cd core && cargo test -p desk-auth`

Expected: 编译通过，多数测试 FAIL。例如 `accepts_a_valid_ticket` 报 `valid ticket: Malformed`。

- [x] **Step 7: 实现 `accept`**

把 `core/crates/auth/src/ticket.rs` 里 `impl TicketVerifier` 中的 `accept` 整个方法替换为下面两个方法：

```rust
    /// 校验票据。`now_ms` 是按服务端时间校正过的当前时间。
    pub fn accept(
        &mut self,
        signed: &SignedTicket,
        now_ms: i64,
    ) -> Result<SessionTicket, TicketError> {
        self.check(signed, now_ms)
    }

    /// 不改变任何状态的检查：签名、字段、目标设备、时间窗口。
    fn check(&self, signed: &SignedTicket, now_ms: i64) -> Result<SessionTicket, TicketError> {
        // 规则 1：先对原始字节验签，通过之后才解析。
        let signature =
            Signature::from_slice(&signed.signature).map_err(|_| TicketError::BadSignature)?;
        let mut message = Vec::with_capacity(TICKET_SIGN_CONTEXT.len() + signed.ticket.len());
        message.extend_from_slice(TICKET_SIGN_CONTEXT);
        message.extend_from_slice(&signed.ticket);
        let signer = self
            .keys
            .iter()
            .find(|trusted| trusted.key.verify_strict(&message, &signature).is_ok())
            .ok_or(TicketError::BadSignature)?;

        let ticket =
            SessionTicket::decode(signed.ticket.as_slice()).map_err(|_| TicketError::Malformed)?;
        if ticket.key_id != signer.key_id {
            return Err(TicketError::UnknownKey);
        }

        if ticket.ticket_id.len() != TICKET_ID_LEN {
            return Err(TicketError::BadField("ticket_id"));
        }
        if ticket.controller_pubkey.len() != PUBKEY_LEN {
            return Err(TicketError::BadField("controller_pubkey"));
        }
        match Permission::try_from(ticket.permission) {
            Ok(Permission::View) | Ok(Permission::Control) => {}
            _ => return Err(TicketError::BadField("permission")),
        }
        if ticket.session_id.is_empty() {
            return Err(TicketError::BadField("session_id"));
        }
        if ticket.user_id.is_empty() {
            return Err(TicketError::BadField("user_id"));
        }
        if ticket.expires_at_ms <= ticket.issued_at_ms {
            return Err(TicketError::BadField("expires_at_ms"));
        }

        // 规则 2：目标设备是本机。
        if ticket.device_id != self.device_id {
            return Err(TicketError::WrongDevice);
        }

        // 规则 3：时间窗口，两端各允许 CLOCK_SKEW_MS 的误差。
        if now_ms < ticket.issued_at_ms - CLOCK_SKEW_MS {
            return Err(TicketError::NotYetValid);
        }
        if now_ms > ticket.expires_at_ms + CLOCK_SKEW_MS {
            return Err(TicketError::Expired);
        }

        Ok(ticket)
    }
```

- [x] **Step 8: 运行测试，确认通过**

Run: `cd core && cargo test -p desk-auth`

Expected: `test result: ok. 10 passed`。可能有 `boot_baseline_ms`、`seen`、`REPLAY_RETENTION_MS` 未使用的警告，Task 7 会用到它们。

- [x] **Step 9: Commit**

```bash
git add core
git commit -m "feat(core): verify ticket signature, fields, device and time window"
```

---

### Task 7: Rust 票据校验（启动基准时间与防重放）

实现设计 §4.5 的第 4、5 条规则，以及防重放记录的清理。

**Files:**
- Modify: `core/crates/auth/src/ticket.rs`

- [x] **Step 1: 让已有测试使用启动基准时间**

规则 4 生效后，没有设置启动基准时间的校验器会拒绝所有票据，所以先改测试辅助函数。把 `tests` 模块里的 `verifier` 函数替换为：

```rust
    /// 启动基准时间比 T0 早 5 秒的校验器。
    const BOOT: i64 = T0 - 5_000;

    fn verifier() -> TicketVerifier {
        let trusted =
            TrustedKey { key_id: "test-key".into(), key: signing_key(1).verifying_key() };
        let mut v = TicketVerifier::new("dev-1", vec![trusted]);
        v.set_boot_baseline_once(BOOT);
        v
    }
```

- [x] **Step 2: 在 `tests` 模块末尾追加失败的测试**

```rust
    fn ticket_with_id(id: u8) -> SessionTicket {
        let mut ticket = base_ticket();
        ticket.ticket_id = vec![id; 16];
        ticket
    }

    #[test]
    fn rejects_everything_until_the_boot_baseline_is_set() {
        let trusted =
            TrustedKey { key_id: "test-key".into(), key: signing_key(1).verifying_key() };
        let mut v = TicketVerifier::new("dev-1", vec![trusted]);

        let result = v.accept(&sign(&signing_key(1), &base_ticket()), T0 + 1_000);

        assert_eq!(result, Err(TicketError::NoBootBaseline));
    }

    #[test]
    fn boot_baseline_is_only_set_once() {
        let mut v = verifier();
        v.set_boot_baseline_once(BOOT + 999_999);

        assert_eq!(v.boot_baseline_ms(), Some(BOOT));
    }

    #[test]
    fn accepts_a_ticket_issued_exactly_at_the_boot_baseline() {
        let result = accept_with(
            |t| {
                t.issued_at_ms = BOOT;
                t.expires_at_ms = BOOT + 60_000;
            },
            BOOT + 1_000,
        );
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn rejects_a_ticket_issued_one_millisecond_before_the_boot_baseline() {
        let result = accept_with(
            |t| {
                t.issued_at_ms = BOOT - 1;
                t.expires_at_ms = BOOT - 1 + 60_000;
            },
            BOOT + 1_000,
        );
        assert_eq!(result, Err(TicketError::IssuedBeforeBoot));
    }

    #[test]
    fn rejects_a_replayed_ticket() {
        let mut v = verifier();
        let signed = sign(&signing_key(1), &base_ticket());

        assert!(v.accept(&signed, T0 + 1_000).is_ok());
        assert_eq!(v.accept(&signed, T0 + 2_000), Err(TicketError::Replayed));
    }

    #[test]
    fn still_rejects_a_replay_at_the_latest_acceptance_time() {
        // 过期后 30 秒内票据仍可能被接受，这段时间里防重放记录必须还在。
        let mut v = verifier();
        let signed = sign(&signing_key(1), &base_ticket());

        assert!(v.accept(&signed, T0 + 1_000).is_ok());
        assert_eq!(v.accept(&signed, EXPIRES + CLOCK_SKEW_MS), Err(TicketError::Replayed));
    }

    #[test]
    fn a_rejected_ticket_is_not_recorded_as_used() {
        let mut v = verifier();
        let signed = sign(&signing_key(1), &base_ticket());

        assert_eq!(v.accept(&signed, T0 - CLOCK_SKEW_MS - 1), Err(TicketError::NotYetValid));
        assert!(v.accept(&signed, T0 + 1_000).is_ok());
    }

    #[test]
    fn different_tickets_do_not_collide() {
        let mut v = verifier();

        assert!(v.accept(&sign(&signing_key(1), &ticket_with_id(1)), T0 + 1_000).is_ok());
        assert!(v.accept(&sign(&signing_key(1), &ticket_with_id(2)), T0 + 1_000).is_ok());
    }

    #[test]
    fn purge_keeps_records_until_the_retention_time_and_drops_them_after() {
        let mut v = verifier();
        assert!(v.accept(&sign(&signing_key(1), &base_ticket()), T0 + 1_000).is_ok());

        v.purge(EXPIRES + REPLAY_RETENTION_MS);
        assert_eq!(v.seen_len(), 1);

        v.purge(EXPIRES + REPLAY_RETENTION_MS + 1);
        assert_eq!(v.seen_len(), 0);
    }
```

- [x] **Step 3: 运行测试，确认失败**

Run: `cd core && cargo test -p desk-auth`

Expected: 编译失败，错误信息包含 `no method named `set_boot_baseline_once``。

- [x] **Step 4: 实现启动基准时间和防重放**

在 `impl TicketVerifier` 中，把 Task 6 写的 `accept` 方法替换为下面这一组方法（`check` 方法保持不变，下一步再改）：

```rust
    /// 记下启动基准时间：进程启动后第一次信令认证成功时，服务端在 `AuthOk` 里给出的时间。
    /// 只有第一次调用生效，之后的信令重连不会改变它。
    pub fn set_boot_baseline_once(&mut self, server_time_ms: i64) {
        if self.boot_baseline_ms.is_none() {
            self.boot_baseline_ms = Some(server_time_ms);
        }
    }

    pub fn boot_baseline_ms(&self) -> Option<i64> {
        self.boot_baseline_ms
    }

    /// 校验票据，通过后把它记为已使用。`now_ms` 是按服务端时间校正过的当前时间。
    ///
    /// 一张票据只能通过一次：通过即消耗，无论之后会话是否建立成功。
    pub fn accept(
        &mut self,
        signed: &SignedTicket,
        now_ms: i64,
    ) -> Result<SessionTicket, TicketError> {
        let ticket = self.check(signed, now_ms)?;
        let id: [u8; TICKET_ID_LEN] =
            ticket.ticket_id.as_slice().try_into().expect("length checked in check()");

        // 规则 5：票据没有用过。
        self.purge(now_ms);
        if self.seen.contains_key(&id) {
            return Err(TicketError::Replayed);
        }
        self.seen.insert(id, ticket.expires_at_ms + REPLAY_RETENTION_MS);
        Ok(ticket)
    }

    /// 清理已经不可能再被接受的票据的防重放记录。
    pub fn purge(&mut self, now_ms: i64) {
        self.seen.retain(|_, purge_at_ms| *purge_at_ms >= now_ms);
    }

    #[cfg(test)]
    fn seen_len(&self) -> usize {
        self.seen.len()
    }
```

- [x] **Step 5: 在 `check` 里加入规则 4**

在 `check` 方法末尾，把最后一行 `Ok(ticket)` 替换为：

```rust
        // 规则 4：票据不早于启动基准时间，相等时接受。
        // 防重放记录只在内存里，进程重启后会丢失，这条规则保证重启前签发的票据不会被重放。
        let baseline = self.boot_baseline_ms.ok_or(TicketError::NoBootBaseline)?;
        if ticket.issued_at_ms < baseline {
            return Err(TicketError::IssuedBeforeBoot);
        }

        Ok(ticket)
```

- [x] **Step 6: 运行测试，确认通过**

Run: `cd core && cargo test -p desk-auth`

Expected: `test result: ok. 19 passed`，没有未使用的警告。

- [x] **Step 7: Commit**

```bash
git add core
git commit -m "feat(core): enforce boot baseline and replay protection for tickets"
```

---

### Task 8: 跨语言测试向量

Go 用固定的种子生成一组签名票据，写进 `proto/testdata/tickets.json`。Go 和 Rust 的测试都读这个文件：Go 保证文件与当前签发行为一致，Rust 保证校验结果与预期一致。

**Files:**
- Create: `server/internal/ticket/vectors_test.go`
- Create: `proto/testdata/tickets.json`（由测试生成）
- Test: `core/crates/auth/tests/vectors.rs`

- [x] **Step 1: 写失败的 Rust 测试 `core/crates/auth/tests/vectors.rs`**

```rust
//! 读取 Go 生成的跨语言测试向量，确认 Rust 的校验结果与预期一致。

use desk_auth::{TicketError, TicketVerifier, TrustedKey};
use desk_proto::v1::{SessionTicket, SignedTicket};
use serde::Deserialize;

const VECTORS_PATH: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../../proto/testdata/tickets.json");

#[derive(Deserialize)]
struct VectorFile {
    key_id: String,
    public_key_hex: String,
    device_id: String,
    boot_baseline_ms: i64,
    vectors: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    name: String,
    ticket_hex: String,
    signature_hex: String,
    now_ms: i64,
    expect: String,
}

fn label(result: &Result<SessionTicket, TicketError>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(TicketError::BadSignature) => "bad_signature",
        Err(TicketError::Malformed) => "malformed",
        Err(TicketError::UnknownKey) => "unknown_key",
        Err(TicketError::BadField(_)) => "bad_field",
        Err(TicketError::WrongDevice) => "wrong_device",
        Err(TicketError::NotYetValid) => "not_yet_valid",
        Err(TicketError::Expired) => "expired",
        Err(TicketError::NoBootBaseline) => "no_boot_baseline",
        Err(TicketError::IssuedBeforeBoot) => "issued_before_boot",
        Err(TicketError::Replayed) => "replayed",
    }
}

#[test]
fn rust_agrees_with_the_go_generated_vectors() {
    let text = std::fs::read_to_string(VECTORS_PATH)
        .unwrap_or_else(|e| panic!("read {VECTORS_PATH}: {e}"));
    let file: VectorFile = serde_json::from_str(&text).expect("parse vectors");

    let public_key: [u8; 32] = hex::decode(&file.public_key_hex)
        .expect("public key hex")
        .try_into()
        .expect("public key is 32 bytes");
    assert!(file.vectors.len() >= 10, "expected at least 10 vectors");

    for vector in &file.vectors {
        // 每个向量用一个新的校验器，互不影响。
        let trusted = TrustedKey::from_bytes(file.key_id.clone(), &public_key).expect("key");
        let mut verifier = TicketVerifier::new(file.device_id.clone(), vec![trusted]);
        verifier.set_boot_baseline_once(file.boot_baseline_ms);

        let signed = SignedTicket {
            ticket: hex::decode(&vector.ticket_hex).expect("ticket hex"),
            signature: hex::decode(&vector.signature_hex).expect("signature hex"),
        };
        let result = verifier.accept(&signed, vector.now_ms);

        assert_eq!(label(&result), vector.expect, "vector `{}`: {result:?}", vector.name);
    }
}
```

- [x] **Step 2: 运行测试，确认失败**

Run: `cd core && cargo test -p desk-auth --test vectors`

Expected: FAIL，错误信息包含 `read` 和 `No such file or directory`。

- [x] **Step 3: 写 Go 的向量生成与核对测试 `server/internal/ticket/vectors_test.go`**

```go
package ticket

import (
	"bytes"
	"crypto/ed25519"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"testing"

	"google.golang.org/protobuf/proto"

	deskv1 "desk/server/internal/pb/desk/v1"
)

// 测试向量文件相对于本包目录的位置。
const vectorsPath = "../../../proto/testdata/tickets.json"

type vectorFile struct {
	Comment        string   `json:"comment"`
	SeedHex        string   `json:"signing_key_seed_hex"`
	KeyID          string   `json:"key_id"`
	PublicKeyHex   string   `json:"public_key_hex"`
	DeviceID       string   `json:"device_id"`
	BootBaselineMs int64    `json:"boot_baseline_ms"`
	Vectors        []vector `json:"vectors"`
}

type vector struct {
	Name         string `json:"name"`
	TicketHex    string `json:"ticket_hex"`
	SignatureHex string `json:"signature_hex"`
	NowMs        int64  `json:"now_ms"`
	// Expect 是 Rust 校验器应该给出的结果。取值见 core/crates/auth/tests/vectors.rs 的 label 函数。
	Expect string `json:"expect"`
}

const (
	vecIssued   int64 = 1_800_000_000_000
	vecExpires        = vecIssued + 60_000
	vecBoot           = vecIssued - 5_000
	vecSkew     int64 = 30_000
	vecDeviceID       = "dev-1"
)

func vectorTicket(id byte) *deskv1.SessionTicket {
	return &deskv1.SessionTicket{
		TicketId:         bytes.Repeat([]byte{id}, 16),
		SessionId:        "sess-1",
		UserId:           "user-1",
		Username:         "alice",
		ControllerPubkey: bytes.Repeat([]byte{9}, 32),
		DeviceId:         vecDeviceID,
		Permission:       deskv1.Permission_PERMISSION_CONTROL,
		IssuedAtMs:       vecIssued,
		ExpiresAtMs:      vecExpires,
	}
}

func buildVectors(t *testing.T) vectorFile {
	t.Helper()
	seed := bytes.Repeat([]byte{1}, ed25519.SeedSize)
	signer, err := NewSignerFromSeed(seed)
	if err != nil {
		t.Fatalf("NewSignerFromSeed: %v", err)
	}
	otherPriv := ed25519.NewKeyFromSeed(bytes.Repeat([]byte{2}, ed25519.SeedSize))

	file := vectorFile{
		Comment:        "Generated by server/internal/ticket/vectors_test.go. Do not edit by hand.",
		SeedHex:        hex.EncodeToString(seed),
		KeyID:          signer.KeyID(),
		PublicKeyHex:   hex.EncodeToString(signer.PublicKey()),
		DeviceID:       vecDeviceID,
		BootBaselineMs: vecBoot,
	}
	add := func(name string, st *deskv1.SignedTicket, nowMs int64, expect string) {
		file.Vectors = append(file.Vectors, vector{
			Name:         name,
			TicketHex:    hex.EncodeToString(st.GetTicket()),
			SignatureHex: hex.EncodeToString(st.GetSignature()),
			NowMs:        nowMs,
			Expect:       expect,
		})
	}
	// sign 走正常的签发路径；raw 跳过字段检查，用来构造不合规的票据。
	sign := func(mutate func(*deskv1.SessionTicket)) *deskv1.SignedTicket {
		tk := vectorTicket(1)
		if mutate != nil {
			mutate(tk)
		}
		st, err := signer.Sign(tk)
		if err != nil {
			t.Fatalf("Sign: %v", err)
		}
		return st
	}
	raw := func(priv ed25519.PrivateKey, mutate func(*deskv1.SessionTicket)) *deskv1.SignedTicket {
		tk := vectorTicket(1)
		tk.KeyId = signer.KeyID()
		if mutate != nil {
			mutate(tk)
		}
		st, err := signRaw(priv, tk)
		if err != nil {
			t.Fatalf("signRaw: %v", err)
		}
		return st
	}

	add("valid", sign(nil), vecIssued+1_000, "ok")
	add("valid_view_permission", sign(func(x *deskv1.SessionTicket) {
		x.Permission = deskv1.Permission_PERMISSION_VIEW
	}), vecIssued+1_000, "ok")
	add("valid_with_reconnect_of", sign(func(x *deskv1.SessionTicket) {
		x.ReconnectOf = "sess-0"
	}), vecIssued+1_000, "ok")

	add("at_earliest_acceptance_time", sign(nil), vecIssued-vecSkew, "ok")
	add("before_earliest_acceptance_time", sign(nil), vecIssued-vecSkew-1, "not_yet_valid")
	add("at_latest_acceptance_time", sign(nil), vecExpires+vecSkew, "ok")
	add("past_latest_acceptance_time", sign(nil), vecExpires+vecSkew+1, "expired")

	add("issued_exactly_at_boot_baseline", sign(func(x *deskv1.SessionTicket) {
		x.IssuedAtMs = vecBoot
		x.ExpiresAtMs = vecBoot + 60_000
	}), vecBoot+1_000, "ok")
	add("issued_before_boot_baseline", sign(func(x *deskv1.SessionTicket) {
		x.IssuedAtMs = vecBoot - 1
		x.ExpiresAtMs = vecBoot - 1 + 60_000
	}), vecBoot+1_000, "issued_before_boot")

	add("wrong_device", sign(func(x *deskv1.SessionTicket) {
		x.DeviceId = "dev-other"
	}), vecIssued+1_000, "wrong_device")

	tampered := sign(nil)
	tampered.Ticket[len(tampered.Ticket)-1] ^= 0x01
	add("tampered_payload", tampered, vecIssued+1_000, "bad_signature")

	add("signed_by_untrusted_key", raw(otherPriv, nil), vecIssued+1_000, "bad_signature")
	add("key_id_mismatch", raw(signer.priv, func(x *deskv1.SessionTicket) {
		x.KeyId = "0000000000000000"
	}), vecIssued+1_000, "unknown_key")
	add("short_ticket_id", raw(signer.priv, func(x *deskv1.SessionTicket) {
		x.TicketId = []byte{1, 2, 3}
	}), vecIssued+1_000, "bad_field")
	add("unspecified_permission", raw(signer.priv, func(x *deskv1.SessionTicket) {
		x.Permission = deskv1.Permission_PERMISSION_UNSPECIFIED
	}), vecIssued+1_000, "bad_field")

	return file
}

// TestVectorsFile 保证仓库里的测试向量与当前的签发行为一致。
// 修改票据格式后，用 UPDATE_VECTORS=1 重新生成文件。
func TestVectorsFile(t *testing.T) {
	built := buildVectors(t)

	if os.Getenv("UPDATE_VECTORS") == "1" {
		out, err := json.MarshalIndent(built, "", "  ")
		if err != nil {
			t.Fatalf("marshal vectors: %v", err)
		}
		if err := os.MkdirAll(filepath.Dir(vectorsPath), 0o755); err != nil {
			t.Fatalf("mkdir: %v", err)
		}
		if err := os.WriteFile(vectorsPath, append(out, '\n'), 0o644); err != nil {
			t.Fatalf("write vectors: %v", err)
		}
	}

	stored, err := os.ReadFile(vectorsPath)
	if err != nil {
		t.Fatalf("read vectors (run with UPDATE_VECTORS=1 to create the file): %v", err)
	}
	var got vectorFile
	if err := json.Unmarshal(stored, &got); err != nil {
		t.Fatalf("parse vectors: %v", err)
	}
	if !reflect.DeepEqual(got, built) {
		t.Fatal("proto/testdata/tickets.json is out of date; regenerate it with UPDATE_VECTORS=1")
	}
}

// TestVectorsMatchGoVerify 核对 Go 一侧的 Verify 与向量里的签名相关预期一致。
func TestVectorsMatchGoVerify(t *testing.T) {
	built := buildVectors(t)
	pub, err := hex.DecodeString(built.PublicKeyHex)
	if err != nil {
		t.Fatalf("public key hex: %v", err)
	}

	for _, v := range built.Vectors {
		tk, _ := hex.DecodeString(v.TicketHex)
		sig, _ := hex.DecodeString(v.SignatureHex)
		got, err := Verify(ed25519.PublicKey(pub), &deskv1.SignedTicket{Ticket: tk, Signature: sig})

		if v.Expect == "bad_signature" {
			if err == nil {
				t.Errorf("vector %q: Go Verify accepted a bad signature", v.Name)
			}
			continue
		}
		if err != nil {
			t.Errorf("vector %q: Go Verify failed: %v", v.Name, err)
			continue
		}
		var reparsed deskv1.SessionTicket
		if err := proto.Unmarshal(tk, &reparsed); err != nil || !proto.Equal(got, &reparsed) {
			t.Errorf("vector %q: Verify returned a ticket that differs from the signed bytes", v.Name)
		}
	}
}
```

- [x] **Step 4: 运行 Go 测试，确认因为文件不存在而失败**

Run: `cd server && go test ./internal/ticket/ -run TestVectors`

Expected: FAIL，`TestVectorsFile` 报 `read vectors (run with UPDATE_VECTORS=1 to create the file)`；`TestVectorsMatchGoVerify` PASS。

- [x] **Step 5: 生成测试向量文件**

Run: `cd server && UPDATE_VECTORS=1 go test ./internal/ticket/ -run TestVectorsFile`

Expected: `ok  	desk/server/internal/ticket`，并且出现 `proto/testdata/tickets.json`，里面有 15 个向量。

- [x] **Step 6: 不带环境变量再跑一遍 Go 测试，确认通过**

Run: `cd server && go test ./internal/ticket/`

Expected: `ok  	desk/server/internal/ticket`

- [x] **Step 7: 运行 Rust 测试，确认通过**

Run: `cd core && cargo test -p desk-auth --test vectors`

Expected: `test result: ok. 1 passed`

如果某个向量的结果与预期不符，说明 Go 的签发和 Rust 的校验对格式的理解不一致。先确认两边的 `SignContext` / `TICKET_SIGN_CONTEXT` 相同，再对照 `ticket.proto` 的字段编号，不要修改预期值来让测试通过。

- [x] **Step 8: Commit**

```bash
git add proto/testdata server core
git commit -m "test: add cross-language ticket vectors"
```

---

### Task 9: Rust 设备密钥

实现设计 §4.1 的设备密钥：生成、保存、读取，以及对信令挑战签名。Windows 上的 DPAPI 加密属于子项目 4（那时才有系统服务），这里只做文件权限。

**Files:**
- Create: `core/crates/auth/src/device_key.rs`
- Modify: `core/crates/auth/src/lib.rs`

- [x] **Step 1: 写带失败测试的 `core/crates/auth/src/device_key.rs`**

这一步只实现密钥的生成和公钥导出。签名、保存、读取三个方法先不写，测试会因为找不到它们而编译失败。

```rust
//! 设备密钥：一台设备一对 Ed25519 密钥，入网时生成。设计 4.1 节。

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use ed25519_dalek::{Signer, SigningKey};
use rand_core::OsRng;

/// 设备向信令服务器证明身份时，签名内容是这个前缀加上服务端给的随机数。
pub const SIGNAL_AUTH_CONTEXT: &[u8] = b"desk-signal-v1";

/// 设备私钥。
pub struct DeviceKey {
    signing: SigningKey,
}

impl DeviceKey {
    /// 生成一把新的设备密钥。
    pub fn generate() -> Self {
        Self { signing: SigningKey::generate(&mut OsRng) }
    }

    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self { signing: SigningKey::from_bytes(&seed) }
    }

    /// 公钥。入网时上报给服务端，作为设备身份。
    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, VerifyingKey};

    #[test]
    fn generated_keys_are_different() {
        assert_ne!(DeviceKey::generate().public_key_bytes(), DeviceKey::generate().public_key_bytes());
    }

    #[test]
    fn signal_challenge_signature_covers_context_and_nonce() {
        let key = DeviceKey::from_seed([5u8; 32]);
        let nonce = b"server-nonce";

        let signature = Signature::from_bytes(&key.sign_signal_challenge(nonce));

        let verifying = VerifyingKey::from_bytes(&key.public_key_bytes()).unwrap();
        let mut message = SIGNAL_AUTH_CONTEXT.to_vec();
        message.extend_from_slice(nonce);
        assert!(verifying.verify_strict(&message, &signature).is_ok());
        // 不带前缀的随机数不能通过验签。
        assert!(verifying.verify_strict(nonce, &signature).is_err());
    }

    #[test]
    fn save_then_load_returns_the_same_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("device.key");
        let key = DeviceKey::generate();

        key.save(&path).unwrap();
        let loaded = DeviceKey::load(&path).unwrap();

        assert_eq!(key.public_key_bytes(), loaded.public_key_bytes());
    }

    #[cfg(unix)]
    #[test]
    fn saved_key_file_is_readable_by_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.key");

        DeviceKey::generate().save(&path).unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn save_refuses_to_overwrite_an_existing_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.key");
        DeviceKey::generate().save(&path).unwrap();

        let error = DeviceKey::generate().save(&path).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn load_reports_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();

        let error = DeviceKey::load(&dir.path().join("missing.key")).err().unwrap();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn load_rejects_a_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.key");
        fs::write(&path, "not hex").unwrap();

        let error = DeviceKey::load(&path).err().unwrap();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
```

- [x] **Step 2: 在 `core/crates/auth/src/lib.rs` 里导出**

把 `lib.rs` 的内容替换为：

```rust
//! 设备密钥与票据校验。设计 4.1 节和 4.5 节。

mod device_key;
mod ticket;

pub use device_key::{DeviceKey, SIGNAL_AUTH_CONTEXT};
pub use ticket::{
    CLOCK_SKEW_MS, REPLAY_RETENTION_MS, TICKET_SIGN_CONTEXT, TicketError, TicketVerifier,
    TrustedKey,
};
```

- [x] **Step 3: 运行测试，确认失败**

Run: `cd core && cargo test -p desk-auth device_key`

Expected: 编译失败，错误信息包含 ``no method named `sign_signal_challenge` found`` 和 ``no function or associated item named `load` found``。

- [x] **Step 4: 实现三个方法**

在 `device_key.rs` 的 `impl DeviceKey` 里，`public_key_bytes` 方法之后加入：

```rust
    /// 对信令认证挑战签名：Ed25519("desk-signal-v1" || nonce)。
    pub fn sign_signal_challenge(&self, nonce: &[u8]) -> [u8; 64] {
        let mut message = Vec::with_capacity(SIGNAL_AUTH_CONTEXT.len() + nonce.len());
        message.extend_from_slice(SIGNAL_AUTH_CONTEXT);
        message.extend_from_slice(nonce);
        self.signing.sign(&message).to_bytes()
    }

    /// 把私钥写到 `path`。文件已存在时报错，不覆盖。
    ///
    /// 文件内容是种子的十六进制。Unix 上权限为 0600。
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        file.write_all(hex::encode(self.signing.to_bytes()).as_bytes())?;
        file.write_all(b"\n")
    }

    /// 从 `path` 读取私钥。
    pub fn load(path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        let bytes = hex::decode(text.trim())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let seed: [u8; 32] = bytes.try_into().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "device key must be 32 bytes")
        })?;
        Ok(Self::from_seed(seed))
    }
```

- [x] **Step 5: 运行测试，确认通过**

Run: `cd core && cargo test -p desk-auth`

Expected: 全部通过。单元测试 26 个（Windows 上 25 个），`vectors` 测试 1 个。

- [x] **Step 6: Commit**

```bash
git add core
git commit -m "feat(core): add device key generation, storage and challenge signing"
```

---

### Task 10: 命令行票据校验工具

1c 的端到端验收需要「Go 服务端签出的票据，由 Rust 校验通过」。这个工具就是那一步用的。

**Files:**
- Create: `core/crates/auth/src/bin/desk-ticket-verify.rs`
- Test: `core/crates/auth/tests/cli.rs`

- [x] **Step 1: 写失败的测试 `core/crates/auth/tests/cli.rs`**

```rust
//! 用测试向量驱动命令行工具 `desk-ticket-verify`。

use std::process::{Command, Output};

use serde::Deserialize;

const VECTORS_PATH: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../../proto/testdata/tickets.json");

#[derive(Deserialize)]
struct VectorFile {
    key_id: String,
    public_key_hex: String,
    device_id: String,
    boot_baseline_ms: i64,
    vectors: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    name: String,
    ticket_hex: String,
    signature_hex: String,
    now_ms: i64,
}

fn run_for(vector_name: &str) -> Output {
    let text = std::fs::read_to_string(VECTORS_PATH).expect("read vectors");
    let file: VectorFile = serde_json::from_str(&text).expect("parse vectors");
    let vector = file
        .vectors
        .iter()
        .find(|v| v.name == vector_name)
        .unwrap_or_else(|| panic!("no vector named {vector_name}"));

    Command::new(env!("CARGO_BIN_EXE_desk-ticket-verify"))
        .args(["--public-key", &file.public_key_hex])
        .args(["--key-id", &file.key_id])
        .args(["--device-id", &file.device_id])
        .args(["--boot-ms", &file.boot_baseline_ms.to_string()])
        .args(["--now-ms", &vector.now_ms.to_string()])
        .args(["--ticket", &vector.ticket_hex])
        .args(["--signature", &vector.signature_hex])
        .output()
        .expect("run desk-ticket-verify")
}

#[test]
fn prints_the_ticket_and_exits_zero_for_a_valid_ticket() {
    let output = run_for("valid");
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert!(stdout.contains("session_id=sess-1\n"), "stdout: {stdout}");
    assert!(stdout.contains("username=alice\n"), "stdout: {stdout}");
    assert!(stdout.contains("permission=control\n"), "stdout: {stdout}");
}

#[test]
fn exits_non_zero_and_names_the_reason_for_a_rejected_ticket() {
    let output = run_for("wrong_device");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(1));
    assert!(stderr.contains("another device"), "stderr: {stderr}");
    assert!(output.stdout.is_empty());
}

#[test]
fn reports_a_missing_argument() {
    let output = Command::new(env!("CARGO_BIN_EXE_desk-ticket-verify"))
        .args(["--device-id", "dev-1"])
        .output()
        .expect("run desk-ticket-verify");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(1));
    assert!(stderr.contains("missing --public-key"), "stderr: {stderr}");
}
```

- [x] **Step 2: 运行测试，确认失败**

Run: `cd core && cargo test -p desk-auth --test cli`

Expected: 编译失败，错误信息包含 `environment variable `CARGO_BIN_EXE_desk-ticket-verify` not defined`。

- [x] **Step 3: 写实现 `core/crates/auth/src/bin/desk-ticket-verify.rs`**

```rust
//! 校验一张签名票据，把票据内容打印出来。
//!
//! 用法：
//!   desk-ticket-verify --public-key <hex> --key-id <id> --device-id <id> \
//!       --boot-ms <毫秒> --now-ms <毫秒> --ticket <hex> --signature <hex>
//!
//! 校验通过时退出码为 0，标准输出是 `字段=值` 的若干行；否则退出码为 1，原因在标准错误里。

use std::collections::HashMap;
use std::process::ExitCode;

use desk_auth::{TicketVerifier, TrustedKey};
use desk_proto::v1::{Permission, SignedTicket};

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(output) => {
            print!("{output}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<String, String> {
    let options = parse_options(args)?;
    let get = |name: &str| options.get(name).cloned().ok_or_else(|| format!("missing --{name}"));

    let public_key: [u8; 32] = decode_hex("public-key", &get("public-key")?)?
        .try_into()
        .map_err(|_| "--public-key must be 32 bytes".to_string())?;
    let trusted = TrustedKey::from_bytes(get("key-id")?, &public_key)
        .map_err(|e| format!("--public-key is not a valid Ed25519 key: {e}"))?;
    let device_id = get("device-id")?;
    let boot_ms = parse_ms("boot-ms", &get("boot-ms")?)?;
    let now_ms = parse_ms("now-ms", &get("now-ms")?)?;
    let signed = SignedTicket {
        ticket: decode_hex("ticket", &get("ticket")?)?,
        signature: decode_hex("signature", &get("signature")?)?,
    };

    let mut verifier = TicketVerifier::new(device_id, vec![trusted]);
    verifier.set_boot_baseline_once(boot_ms);
    let ticket = verifier.accept(&signed, now_ms).map_err(|e| e.to_string())?;

    let permission = match ticket.permission() {
        Permission::View => "view",
        Permission::Control => "control",
        Permission::Unspecified => "unspecified",
    };
    Ok(format!(
        "session_id={}\nuser_id={}\nusername={}\ndevice_id={}\npermission={}\n\
         issued_at_ms={}\nexpires_at_ms={}\nreconnect_of={}\n",
        ticket.session_id,
        ticket.user_id,
        ticket.username,
        ticket.device_id,
        permission,
        ticket.issued_at_ms,
        ticket.expires_at_ms,
        ticket.reconnect_of,
    ))
}

/// 把 `--name value --name value ...` 解析成表。
fn parse_options(args: Vec<String>) -> Result<HashMap<String, String>, String> {
    let mut options = HashMap::new();
    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        let name = flag
            .strip_prefix("--")
            .ok_or_else(|| format!("unexpected argument `{flag}`"))?
            .to_string();
        let value = iter.next().ok_or_else(|| format!("missing value for --{name}"))?;
        options.insert(name, value);
    }
    Ok(options)
}

fn decode_hex(name: &str, value: &str) -> Result<Vec<u8>, String> {
    hex::decode(value).map_err(|e| format!("--{name} is not hex: {e}"))
}

fn parse_ms(name: &str, value: &str) -> Result<i64, String> {
    value.parse().map_err(|e| format!("--{name} is not an integer: {e}"))
}
```

- [x] **Step 4: 运行测试，确认通过**

Run: `cd core && cargo test -p desk-auth --test cli`

Expected: `test result: ok. 3 passed`

- [x] **Step 5: Commit**

```bash
git add core
git commit -m "feat(core): add desk-ticket-verify command line tool"
```

---

### Task 11: 整体检查

**Files:** 无新增。

- [x] **Step 1: 跑全部检查**

Run: `make test`

Expected: 三段都成功：

```
cd proto && buf lint
cd server && go test -count=1 ./...
ok  	desk/server/internal/pb	...
ok  	desk/server/internal/ticket	...
cd core && cargo test --locked --workspace
...
test result: ok. ...
```

- [x] **Step 2: 检查代码格式和静态检查**

Run: `cd server && gofmt -l . && go vet ./...`

Expected: `gofmt -l` 没有输出（生成的 `.pb.go` 文件本身就是格式化过的），`go vet` 没有输出。

Run: `cd core && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`

Expected: 都没有报错。`cargo fmt --check` 报出差异时，执行 `cargo fmt --all` 后重新检查。

- [x] **Step 3: 确认生成的 Go 代码与协议定义一致**

Run: `make proto && git status --short server/internal/pb`

Expected: 没有输出，说明提交进仓库的生成代码是最新的。

- [x] **Step 4: 如果前两步改动了文件，提交**（检查没有产生改动，跳过提交）

```bash
git add -A server core
git commit -m "chore: apply formatting"
```

没有改动就跳过这一步。

---

## 本计划覆盖的设计条目

| 设计条目 | 对应任务 |
|---|---|
| §3.1 仓库结构（`proto/`、`server/`、`core/`） | Task 1、2、4 |
| §4.1 设备密钥生成与保存（Unix 文件权限） | Task 9 |
| §4.5 票据字段、签名方式 | Task 2、5 |
| §4.5 校验规则 1–3 | Task 6 |
| §4.5 校验规则 4–5、三个时间点、重启后的处理 | Task 7 |
| §5.4 信令消息、§7 通道消息、§11 原因码的定义 | Task 2、3 |
| §12 跨语言测试向量 | Task 8 |
| §12「`issued_at` 等于启动基准时间的票据被接受，早 1 毫秒的被拒绝」 | Task 7、8 |
| §14 子项目 1 完成标准中的「Rust 一侧校验通过」所需工具 | Task 10 |

不在本计划内、留给 1b 和 1c 的：数据库、认证、管理接口、操作日志、设备入网、授权判定、票据签发接口、会话状态与超时收尾、撤销、设备信令。Windows 上设备私钥的 DPAPI 加密和 §4.6 的自签证书属于子项目 3、4。
