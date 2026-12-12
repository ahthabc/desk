# 子项目 1c 实现计划及验收

目标是在 [1b 控制面](2026-12-13-sp1b-control-plane.md) 的基础上完成[设计第 3 版](../specs/2026-12-13-remote-desktop-design.md) §14 的子项目 1。起点为 `e598a32`。从仓库根目录执行以下命令。分工按文件隔离，各模块先写行为测试，再实现，并在同一分支集成。

## 接口约定

- 设备连接使用 `GET /signal/device` 升级 WebSocket，二进制消息见 [signal.proto](../../../proto/desk/v1/signal.proto)。设备以 Ed25519 完成挑战，只有 `active` 的已认证连接计入在线表。待审批连接可接收批准通知。新连接替换旧连接。心跳与业务事务分开处理。
- 桌面端向 `POST /api/client/sessions` 提交 `deviceId`、`permission`（`view` 或 `control`）、`controllerPubkey`（临时公钥的 64 位小写十六进制文本）。自动重连另传 `reconnectOf`。成功响应的 `data` 包含 `sessionId`、`devicePublicKey`、`relayAddr` 和 `ticket`。其中 `ticket.ticket` 为签名覆盖的原始字节，`ticket.signature` 为签名，均用小写十六进制传输。客户端不能重新序列化票据。按配置轮选中继，未配置时地址为空，仅供本阶段联调。中继共享密钥绝不回传。
- 后台使用 `GET /api/admin/sessions` 按 `userId`、`deviceId`、`fromMs`、`toMs` 筛选签发记录，时间范围包含端点，沿用 1b 分页。管理员通过 `POST /api/admin/sessions/{id}/terminate` 无条件撤销非终态会话。审计员只读。
- 数据库会话状态为 `issued`、`reserved`、`established`、`ended`、`failed`，原因使用 [common.proto](../../../proto/desk/v1/common.proto) 中去掉 `REASON_` 前缀的名称。快照保留原始身份。撤销时间与实际结束时间分离，估计结束时间单独标记。

## 并行任务

1. [x] 在 `server/internal/control` 增加会话表和迁移。测试拒绝无权、离线、非法密钥、错误重连、数据库失败等请求。签发、身份快照与会话写入使用同一事务，轮选下标只为成功提交的会话前进。授权变更与重判结果在同一事务落库，提交后推送。另测强制断开、审计与回滚。
2. [x] 在 `session_state.go` 处理设备事件、补报、确认与超时。事件按会话与类型去重。超时边界为 120、180、150 秒，30 秒扫描一次。用可控时钟测试重启、迟到事件、撤销后的报告与跨设备隔离。
3. [x] 实现设备 WebSocket 认证、在线表、状态与心跳。覆盖签名失败、重连替换、待审批转正、下线与撤销。验证设备确认只发生在事务成功后，信令恢复不会使终态反转。
4. [x] 用 `server/cmd/desk-smoke` 和 `server/scripts/test-control.sh` 在隔离目录启动真实服务，执行登录、入网、鉴权、签发和 Rust 验票。测试设备只模拟协议事件。真实图形会话、离线 120 秒断开和输入隔离由后续客户端完成。
5. [x] 集成后用三种数据库执行相同业务测试，执行竞态检测、根目录测试和真实进程验收。验证从 1b 数据库升级，核对账号、密钥与授权。检查运行手册与交接范围。

## 验证命令

```sh
make test
(cd server && go mod tidy -diff && go vet ./... && go test -race -count=1 ./...)
(cd server && sh scripts/test-db.sh sqlite && sh scripts/test-db.sh postgres && sh scripts/test-db.sh mysql)
make test-control
```

验收以每个命令成功退出为准。数据库测试使用独立临时库。设备用入网时获得的签名公钥和认证时刻验证新票据，拒绝时不得输出可用的签名票据。第 3 个子项目再接入主控信令、`ConnectRequest` 转发时的重新判定、回显、打洞与中继。

## 执行记录（2026-12-13）

### 后续实现需要遵守的约定

- 概览中的活动会话数只统计 `established`。在一次管理变更事务内，同一账号和设备组合只查一次有效权限。强制断开直接写入终态。管理写入按顺序完成提交和推送，避免紧随其后的设备禁用先关闭连接。
- 禁用或删除设备时立即下线。原连接最多保留 2 秒，仅用于发送已排队的撤销通知和确认相关会话的审计事件。范围包括本批撤销以及同一设备近 5 秒内已撤销、尚缺实际结束事件的会话。没有收到补报时保留空的实际结束时间。补报不会恢复授权。
- 按发生时间核对事件，建立与预留的间隔不得超过 30 秒。重连时服务端按设计 §6.1 检查原会话归属和已知终态。原记录仍未收尾时，收到新票据的设备仍须核对本地中断原因、图形会话和 worker。
- 设备上报积压时，读取协程等待接收队列腾出空间。同一批次对同一设备的多条撤销合并入队，先发送已建立和已预留的会话。口令登录请求在进入数据库事务前排队，避免多次口令校验拖延管理操作。

### 验收结果

- `make test` 通过，含协议检查、91 个 Go 顶层测试和 55 个 Rust 测试。Go 1.24.13 无 CGO 构建与测试、三库测试（SQLite、PostgreSQL 16、MySQL 8.0）、`go vet` 和竞态检测均通过。Linux 和 Windows 的 amd64 目标做了无 CGO 交叉编译。
- 以 `e598a32` 的服务端初始化 SQLite，写入账号、设备、授权和操作记录。用 1c 升级并再次重启后，原管理员和用户的访问令牌仍可用，三份密钥、TOTP 设置、授权和操作记录保留。新建的会话表为空，向离线设备申请票据被拒绝。
- `make test-control` 启动真实服务进程，以 HTTPS 和 WSS 完成 TOTP 登录、入网、签名认证、无权拒绝、授权签票、Rust 验票、事件确认、授权报告、撤销和审计查询。成功标记为 `desk-smoke OK`。
- `TestBatchRevocationPrioritizesEstablished` 验证同一设备的 70 条撤销中，已建立的会话先收到通知。`TestSessionRevocationDuringLogins` 在 8 个账号并发登录时测得本机强制断开请求发起至设备收到 WSS 撤销通知耗时 16.5 至 17.9 毫秒（SQLite，四次，未开启竞态检测）。该指标仅覆盖通知送达。测试客户端模拟设备事件，桌面实际停止时间及离线 120 秒上限留待子项目 4 验证。
