# Desk

Desk 是面向企业内网的跨平台远程桌面项目。子项目 1 包括 [1a 协议与票据](docs/superpowers/plans/2026-12-13-sp1a-protocol-and-ticket.md)、[1b 账号与设备管理](docs/superpowers/plans/2026-12-13-sp1b-control-plane.md) 和 [1c 会话与信令](docs/superpowers/plans/2026-12-13-sp1c-session-signal.md)。[子项目 2](docs/superpowers/plans/2026-12-13-sp2-web-admin.md) 的 [Web 管理后台](web/README.md) 已嵌入服务端，可在浏览器中完成账号、设备、授权、会话和审计管理。[子项目 3](docs/superpowers/plans/2026-12-13-sp3-network.md) 提供经过双向认证的 QUIC 通道、UDP 回显和中继。[子项目 4](docs/superpowers/plans/2026-12-13-sp4-desktop.md) 实现桌面采集、VP9、键鼠输入、会话管理和设备端服务。三平台实机验证进度见[桌面验收](docs/desktop-acceptance.md)。[子项目 5](docs/superpowers/plans/2026-12-13-sp5-client.md) 提供 [Flutter 主控客户端](app/README.md)及[各平台打包脚本](packaging/README.md)。

## 下载与发布

从 [GitHub Releases](https://github.com/ahthabc/desk/releases) 下载对应系统和架构的安装包或服务端压缩包，并用同一版本的 `SHA256SUMS` 核对文件。服务端已内嵌管理后台。桌面安装包包含主控和设备端服务，安装会注册系统服务。带 `-dev` 的 Windows 和 macOS 包仅用于隔离环境测试，详见[签名和安装说明](packaging/README.md)。

发布新版本时，先更新 `app/pubspec.yaml` 中的版本号并提交。在 [GitHub Actions](https://github.com/ahthabc/desk/actions/workflows/release.yml) 的“编译并发布 Desk”中选择 `main` 手动运行，也可推送与版本号一致的轻量标签（如 `v0.1.0`）。手动运行时，所有构建和校验通过后才会创建对应标签并发布。已发布版本不会自动覆盖。

## 开发环境

需要 Go 1.24 及以上、Rust 1.85 及以上（包含桌面客户端或运行全仓测试时需 1.94 及以上）、buf 1.40 及以上，以及 Make 和兼容 POSIX 的 shell。Rust 构建使用 `protoc-bin-vendored`，无需在系统中安装 `protoc`。首次构建需要下载依赖或准备好缓存。

编译 Rust 工作区还需要 C 编译器、pkg-config 与 libvpx 开发文件。macOS 使用 Xcode 命令行工具，安装 libvpx 和 pkg-config。Debian 系可安装 `build-essential pkg-config libvpx-dev libsystemd0`。使用单独的目标平台 SDK 时，设置 `VPX_DIR` 指向包含 `include/vpx` 与 `lib` 的目录，库名默认为 `vpx`，可用 `VPX_LIB_NAME` 指定。Windows 使用与 Rust 目标架构和工具链匹配的 C 编译器及 libvpx 库。单独编译控制面或 `desk-net` 不需要 libvpx。

从仓库根目录运行 `make test`，依次检查协议并运行 Go 和 Rust 的测试。

| 命令 | 用途 |
|---|---|
| `make tools` | 将固定版本的 Go 生成插件安装到本仓库的 `server/bin/` |
| `make proto` | 自动准备插件并重新生成 Go 绑定 |
| `make proto-lint` | 用 buf 检查协议定义 |
| `make test-go`、`make test-rust` | 单独测试 Go 或 Rust |
| `make test-control` | 使用临时证书和 SQLite 运行本地 HTTPS、WSS 及 Rust 验票联调 |
| `make test-net` | 本机启动控制面、两个 Rust 进程，验证直连、无回显局域网和中继 |
| `make test-nat` | 在 Docker 内搭建双 NAT，验证打洞直连、阻断后回落和两端防火墙命中 |
| `make test-desktop` | 临时账号、合成桌面、真实 VP9 与 QUIC，覆盖 12 个端到端场景 |
| `make test-desktop-timeout` | 真实阻断设备信令，保留直连，等待授权到期并核对补报 |
| `make test-desktop-linux` | Docker 内运行 Linux 工作区与隔离的 Xvfb 采集和输入测试 |
| `make build-client` | 编译本机 Flutter 主控、Rust 动态库与设备端 |
| `make package-client` | 构建并检查本机开发安装包，输出到 `app/build/installers/` |
| `make test-client` | 测试构建与打包工具、Flutter 界面及 Dart 到 Rust 的直连、中继和仅查看会话 |
| `make test-client-widget` | Flutter 从登录到真实授权会话，使用临时服务及合成桌面 |
| `make test-client-motion` | FFmpeg 生成 1080p30 片源，在直连上连续测量 60 秒 |
| `make test-deb DEB=/path/to/desk.deb` | 只在一次性 Debian 容器内安装本地构建的开发包、入网、退网和卸载 |
| `make test-phase1` | 顺序运行[第 1 期自动验收](docs/desktop-acceptance.md)，含三库、浏览器、双 NAT、离线长测与客户端联调 |
| `make build-server` | 构建 Web 管理后台并嵌入服务端二进制 |
| `make test-web` | 检查前端类型及行为测试 |
| `make test-web-e2e` | 用浏览器和真实 HTTPS 服务验证三种后台角色与普通用户限制 |
| `make dev-web` | 按 [Web 手册](web/README.md) 启动本机开发代理 |
| `make vectors` | 使用固定测试密钥重新生成跨语言向量 |

## 在本机验收控制面

在仓库根目录运行 `make test-control`。脚本构建 `desk-server`、测试客户端 `desk-smoke` 和 Rust 的 `desk-ticket-verify`。它使用临时目录、随机凭据和回环端口，校验本次生成的 TLS 证书。无需准备服务配置或登录账号。

验收覆盖首次 TOTP 绑定、令牌入网、设备签名认证、授权前拒绝、授权后签票与 Rust 验票、事件确认、授权报告、强制断开和审计查询。成功时终端打印 `desk-smoke OK`。测试客户端模拟设备上报预留、建立和结束事件，未连接实际桌面。

## 启动控制面

在仓库根目录执行。含 Web 后台的构建需要 Node.js 22.18+（22.x）或 24.x，以及 Corepack。仓库锁定 pnpm 10.33.4。Go 构建无需 CGO。服务只运行一个 `control` 实例。

```sh
make build-server
```

将下面的配置保存到仓库外的 `desk.yaml`，示例命令使用 `/etc/desk/desk.yaml`。替换域名和绝对路径，确保 TLS 证书覆盖该域名。配置文件只允许服务账户读取。主密钥、JWT 密钥、票据签名密钥和默认 SQLite 数据库放在 `data_dir`。Unix 下使用权限为 `0700` 的私有数据目录，目录所在文件系统须支持硬链接。

```yaml
listen: ":443"
origin: https://desk.example.org
tls:
  enabled: true
  cert: /etc/desk/tls.crt
  key: /etc/desk/tls.key
data_dir: /var/lib/desk
database:
  driver: sqlite
roles: [control]
require_totp: true
```

`origin` 填浏览器访问服务的 HTTPS 源，不含路径或末尾斜杠。国际化域名请填写 ASCII 形式。使用本机反向代理终止 TLS 时，可配置 `tls: {enabled: false}`，并改用 `listen: 127.0.0.1:8080`。审计默认记录 TCP 对端地址。仅当代理会覆盖客户端传入的 `X-Real-IP`，且后端只对可信代理开放时，才把 `trusted_proxy` 设为该代理的回环 IP。

使用同一服务账户执行以下命令。首次部署时由一个进程运行 `admin init` 创建超级管理员。终端会隐藏输入，密码须为 12–128 字节的 UTF-8 文本。初始化成功后只需运行 `serve`。

备份和恢复时请一起保留数据库和三把密钥。密钥文件须为普通文件，Unix 权限设为 `0600`。启动时缺少密钥会报错，请恢复原文件。`master.key` 和 `jwt.key` 各保存 64 个十六进制字符，读取时忽略首尾空白（包括换行），每个文件总大小上限为 4 KiB。

```sh
server/bin/desk-server admin init -config /etc/desk/desk.yaml -username admin
server/bin/desk-server serve -config /etc/desk/desk.yaml
```

浏览器访问配置的 HTTPS 地址，使用刚创建的超级管理员登录。首次绑定时用身份验证器扫描二维码，或手动输入密钥并提交动态验证码。建议先建立用户和设备组、审批设备或签发入网令牌，再配置授权策略。后台角色与远控权限分开管理。

初始配置默认要求 TOTP。Web 认证请求须带匹配的 `Origin`。第一次调用 `POST /api/auth/login` 发送 `username`、`password` 和 `client`（`web` 或 `desktop`）。收到 `step=setup` 后，把 `challengeToken` 交给 `POST /api/auth/totp/setup`，用验证器添加返回的 `uri`。再把新挑战和验证码 `code` 发到 `POST /api/auth/totp/activate`。以后收到 `step=totp` 时用 `POST /api/auth/login/totp`。管理接口使用 `Authorization: Bearer <accessToken>`。`require_totp` 采用首次成功创建超级管理员时的配置。以后以数据库中的设置为准，修改 YAML 后重启不会覆盖它。

数据库驱动也可以选择 `postgres` 或 `mysql`，并在 `database.dsn` 配置连接串。以下命令在临时环境运行同一组 Go 测试。后两条需要 Docker 和 OpenSSL，脚本会新建并清理各自的数据库容器。

```sh
(cd server && sh scripts/test-db.sh sqlite)
(cd server && sh scripts/test-db.sh postgres)
(cd server && sh scripts/test-db.sh mysql)
```

## 会话与设备信令

从 1b 升级时，先备份数据库和密钥，再用原配置执行 `serve`，服务自动创建 `sessions` 表。使用反向代理时，请允许 `/signal/device` 和 `/signal/controller` 升级 WebSocket，并保留双向心跳。设备认证使用 [Protobuf 二进制消息](proto/desk/v1/signal.proto)。每 20 秒发起心跳，60 秒无回应视为离线。只有已批准且在线的设备能获得新会话。

桌面端用访问令牌调用 `POST /api/client/sessions`，传入目标设备、权限和每次会话新生成的临时公钥。后台可查询 `GET /api/admin/sessions`，有管理权限的账号还可调用 `POST /api/admin/sessions/{id}/terminate`。字段、编码和筛选条件见 [1c 接口约定](docs/superpowers/plans/2026-12-13-sp1c-session-signal.md)。

会话的授权撤销时间 `revokedAtMs` 和实际结束时间 `endedAtMs` 独立记录。后者缺失时，服务尚未得到终止时间。若 `endEstimated` 为真，时间为服务端估计值，设备补报后可修正。授权已撤销的会话不会通过重连恢复。

Windows 设备在线时，为什么主控仍显示「等待 Windows 桌面」？参见 [RustDesk 与 Desk 的锁屏远控体验对照](docs/rustdesk-windows-remote-access.md)，了解连接授权、Windows 登录状态和桌面选择如何影响主控画面。

## 部署 UDP 回显与中继

仅需局域网直连可保留上面的控制面配置。要在同一进程提供中继，替换 `roles` 并增加以下配置。用客户端可达的 UDP 地址替换域名，用 `openssl rand -hex 32` 的随机输出替换占位值。配置文件须保密。

```yaml
roles: [control, relay]
udp_listen: ":443"
relays:
  - address: "relay.example.org:443"
    secret: "<替换为随机共享密钥>"
```

单独部署时，控制面使用 `roles: [control]`，在 `relays` 中列出所有中继。控制面为每个新会话轮流选择一台。每个中继使用 `roles: [relay]`，只需要 `udp_listen` 和属于它的那一条 `relays`，执行同一个 `desk-server serve -config FILE`。单独的中继无需 `admin init`、数据库、TLS 证书或控制面私钥。凡启用本机 `relay` 角色的配置都只填写一条中继地址。

两处 `secret` 必须逐字节相同，每台中继使用独立密钥，确保控制面和中继的系统时钟同步。防火墙需单独放行 UDP 监听端口。TCP 反向代理只承载 HTTP 和信令。每个中继地址应指向同一台有状态的 UDP 实例，两端须访问同一实例。

## 验收组网

`make test-net` 用临时证书、账号和设备运行 [desk-smoke](server/cmd/desk-smoke/network.go) 及两个 [Rust 测试进程](core/crates/net/examples/peer.rs)。测试用例依次验证正常直连、回显不可达时仍能直连、被控端不公布候选地址时走中继。每次都检查两端实际路径、Hello 授权、双向数据报和可靠流匹配。测试不访问真实桌面。

`make test-nat` 需要可运行 Linux 容器的 Docker，首次构建需要获取镜像和依赖。测试使用临时目录和断网容器。实验容器使用 `NET_ADMIN` 和 `SYS_ADMIN` 创建网络命名空间，挂载的测试程序和脚本为只读。两个私网分别经过 SNAT 网关，共用一个模拟公网。先用正常候选地址打洞，再阻断网关间 UDP，保留控制面和中继。两轮分别应打印 `desk-smoke OK: network direct` 和 `desk-smoke OK: network relay`，且阻断规则都应收到数据包。该拓扑覆盖端口保持型 NAT，未覆盖所有商用路由器。

[desk-net](core/crates/net/src/lib.rs) 以 `Network::bind` 创建长驻的设备端口或一次性的主控端口。双栈平台可绑定 `[::]:0`。主控用本次签票的临时密钥和返回的 `Offer` 调用 `Network::connect`。设备保留同一 `Device` 实例，在每次信令认证后通过 `Wire::recv` 读取消息，收到连接请求时调用 `Device::accept`。桌面回调在预留和收到 Hello 时各调用一次。连接建立后，上层保留控制流、处理后续信令并在终止时调用 `Device::end`，传入真实原因。设备服务通过 `desk_session::run_device` 接入持续授权确认、断线重连调度和审计事件重发。

## 客户端设备和系统服务

桌面账号登录成功后，客户端自动登记本机（本机的系统服务已入网时不再登记），后台按设备签名认证后的信令连接显示在线状态。设备在线、审批通过和允许远控是三个独立状态。客户端开关默认关闭，使用方法见[本机设备](app/README.md#本机设备)。系统服务有独立的设备身份：Windows 上在客户端登录页的「连接设置」里入网和退网，每次都经管理员确认；其他平台用 `desk-agent enroll` 命令。服务器使用私有 CA 时，客户端在同一个「连接设置」里选择 CA 证书，不需要 `certutil` 或命令行。

## 构建设备端

在 `core/` 运行 `cargo build --locked -p desk-agent`。用 `target/debug/desk-agent --help` 查看命令。构建不会注册系统服务或触发桌面权限提示。

| 命令 | 运行身份与效果 |
|---|---|
| `desk-agent desktop` | 客户端以普通用户启动，通过父子进程管道接收登记回执和开关指令，退出时停止。无需手工启动 |
| `desk-agent enroll --server https://HOST [--ca FILE.pem] [--token TOKEN] [--gui]` | 管理员入网。无令牌时按服务端设置等待审批。私有 CA 使用 PEM 格式。Windows 的 `--gui` 由客户端「连接设置」调用：先经 Windows 管理员确认，再在弹出的窗口里列出服务器和 CA 证书的 SHA-256，按 `Y` 才执行；不接受 `--token`。只有本机 Administrators 组的账户能发起，Windows 11 的「管理员保护」同样适用。命令行参数可能留在 shell 历史中，避免在共享环境传入令牌 |
| `desk-agent status [--gui]` | 管理员读取本机身份、信令、worker 状态，以及被控端是否支持安全桌面访问。Windows 的 `--gui` 把状态显示在弹出的管理员窗口里 |
| `desk-agent unenroll [--gui]` | 管理员删除本机入网记录，保留服务端历史审计。Windows 的 `--gui` 同样经管理员确认后执行 |
| `desk-agent service-status` | 任何账户都能运行，不触发管理员确认。输出一行 `installed=0|1 running=0|1 enrolled=0|1`，客户端据此在「连接设置」里显示设备服务，并在系统服务已入网时不再登记客户端自己的本机设备 |
| `desk-agent account` | Windows，任何账户都能运行，不触发管理员确认。输出一行 `elevated=0|1 linked=0|1 listed=0|1 standing=elevated\|administrator\|standard`：当前进程是否已是管理员令牌、是否有 UAC 关联的提升令牌、账户是否在 Administrators 组，以及因此能否发起管理员确认 |
| `desk-agent log` | 管理员运行。显示系统服务最近记下的 80 行，时间为 UTC，精确到毫秒：每个会话的预留用时、与主控建立通道的路径（直连或中继）和用时、结束原因；每次申请桌面失败的原因（票据没有安全桌面权限；等了 4 秒也没有桌面时，票据的权限、控制台连接、是否该启动安全 worker、两个 worker 最后上报的状态）、每次启动安全 worker 的耗时和结果、登录 worker 启动失败的原因、worker 自己的报错，以及服务循环异常结束的原因。连接登录界面或锁屏失败、主控显示「远端桌面暂不可用」时先看这里。被控机在线时，同一份日志的最近 200 行也可以从管理后台的设备详情或主控 App 的设备列表调阅，服务端不保存内容 |
| `desk-agent service` | Windows 由服务管理器调用，Unix 以 root 运行。持有设备身份，管理信令、授权和 QUIC |
| `desk-agent worker` | 运行在活动用户的图形会话中。Windows 由服务创建，Unix 由用户会话启动。与服务使用同一可执行文件 |

远程协助和独立服务要求被控端用户逐次同意，拒绝或 30 秒内未确认时不提供画面和输入。桌面客户端可在本机明确选择[无人值守和登录启动](app/README.md#本机设备)，无人值守对后台现在及以后授权的账号免逐次确认。macOS 14 及以上还需屏幕录制与辅助功能权限。Linux 仅接受 logind 管理的 GNOME 或 KDE Plasma 的 X11 会话，需有 XShm、XFixes、XRandR、XTest 和 `zenity` 或 `kdialog`。锁屏暂停期间继续确认授权，恢复时丢弃旧代次输入和画面。切换用户或更换 worker 会结束会话。

主控集成从 `desk_session::Controller::new` 开始，持续调用 `next` 获取最新 BGRA 画面和桌面状态，失焦时调用 `focus_lost`。只有收到 `ChannelLost` 后才可调用一次 `reconnect`，签票回调必须提交收到的原会话编号和新公钥。完整交互见[桌面联调示例](core/crates/session/examples/desktop.rs)。

## 修改协议

1. 编辑 `proto/desk/v1/` 下的 Protobuf 文件。两种语言共用这一份定义。
2. 执行 `make proto`，核对并提交 `server/internal/pb/desk/v1/` 的变化。Rust 的 `core/crates/proto/` 会在构建时自动生成绑定。
3. 如果票据的预期行为有变化，更新 `server/internal/ticket/vectors_test.go` 及 Rust 端的断言，执行 `make vectors` 并核对 `proto/testdata/tickets.json`。该文件里的种子仅供测试。
4. 执行 `make test` 和以下静态检查。

```sh
(cd server && gofmt -l . && go vet ./...)
(cd core && cargo fmt --all --check && cargo clippy --locked --workspace --all-targets -- -D warnings)
```

## 接入签发与验票

- 首次初始化用 `ticket.LoadOrCreateSigner` 加载或创建签名密钥，正常启动用 `ticket.LoadSigner` 只读加载。`Signer.Sign` 签发的票据有效期固定为 60,000 毫秒。`ticket.Verify` 只核实签名并解码，设备端还要检查目标、时间窗口和使用状态。
- 密钥放在仅服务账户能写入的目录。服务端首次创建签名密钥需要文件系统支持硬链接。Unix 下设备端以 `0700` 创建缺失的密钥目录，已有目录的权限由部署者管理。两种私钥均以 `0600` 创建，发布后还会同步所在目录。若目录同步报错，密钥文件可能已经写入，重试前应先检查已有文件。Windows 设备密钥的目录 ACL 与 DPAPI 加密留到系统服务阶段实现。
- 被控端在同一进程内为每台设备保留一个 `TicketVerifier`。首次通过信令认证后，用 `AuthOk.server_time_ms` 调用 `set_boot_baseline_once`。信令重连时保留原实例与基准时间。
- 只读检查用 `check`。预留会话用 `accept_if`，在回调内根据验签后的票据检查桌面、重连条件与名额，并完成预留。回调成功才消耗票据。校正时间回拨时，过期判断仍以历次清理时间的最大值为下限。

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

每次命令都新建一个校验器，无法跨进程检测重放。成功时输出八行 `字段=值`，文本中的反斜线与控制字符会被转义。失败时错误写到标准错误，退出码为 1。
