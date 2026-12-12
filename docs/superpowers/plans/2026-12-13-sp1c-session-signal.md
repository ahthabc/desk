# 子项目 1c 实现计划及验收

目标是在 [1b 控制面](2026-12-13-sp1b-control-plane.md) 的基础上完成[设计第 3 版](../specs/2026-12-13-remote-desktop-design.md) §14 的子项目 1。起点为 `e598a32`。从仓库根目录执行以下命令。分工按文件隔离，各模块先写行为测试，再实现，并在同一分支集成。

## 接口约定

- 设备连接使用 `GET /signal/device` 升级 WebSocket，二进制消息见 [signal.proto](../../../proto/desk/v1/signal.proto)。设备以 Ed25519 完成挑战，只有 `active` 的已认证连接计入在线表。待审批连接可接收批准通知。新连接替换旧连接。心跳与业务事务分开处理。
- 桌面端向 `POST /api/client/sessions` 提交 `deviceId`、`permission`（`view` 或 `control`）、`controllerPubkey`（临时公钥的 64 位小写十六进制文本）。自动重连另传 `reconnectOf`。成功响应的 `data` 包含 `sessionId`、`devicePublicKey`、`relayAddr` 和 `ticket`。其中 `ticket.ticket` 为签名覆盖的原始字节，`ticket.signature` 为签名，均用小写十六进制传输。客户端不能重新序列化票据。按配置轮选中继，未配置时地址为空，仅供本阶段联调。中继共享密钥绝不回传。
- 后台使用 `GET /api/admin/sessions` 按 `userId`、`deviceId`、`fromMs`、`toMs` 筛选签发记录，时间范围包含端点，沿用 1b 分页。管理员通过 `POST /api/admin/sessions/{id}/terminate` 无条件撤销非终态会话。审计员只读。
- 数据库会话状态为 `issued`、`reserved`、`established`、`ended`、`failed`，原因使用 [common.proto](../../../proto/desk/v1/common.proto) 中去掉 `REASON_` 前缀的名称。快照保留原始身份。撤销时间与实际结束时间分离，估计结束时间单独标记。

## 并行任务

1. [ ] 在 `server/internal/control` 增加会话表和迁移。测试拒绝无权、离线、非法密钥、错误重连、数据库失败等请求。签发、身份快照与会话写入使用同一事务，轮选下标只为成功提交的会话前进。授权变更与重判结果在同一事务落库，提交后推送。另测强制断开、审计与回滚。
2. [ ] 在 `session_state.go` 处理设备事件、补报、确认与超时。事件按会话与类型去重。超时边界为 120、180、150 秒，30 秒扫描一次。用可控时钟测试重启、迟到事件、撤销后的报告与跨设备隔离。
3. [ ] 实现设备 WebSocket 认证、在线表、状态与心跳。覆盖签名失败、重连替换、待审批转正、下线与撤销。验证设备确认只发生在事务成功后，信令恢复不会使终态反转。
4. [ ] 用 `server/cmd/desk-smoke` 和 `server/scripts/test-control.sh` 在隔离目录启动真实服务，执行登录、入网、鉴权、签发和 Rust 验票。测试设备只模拟协议事件。真实图形会话、离线 120 秒断开和输入隔离由后续客户端完成。
5. [ ] 集成后用三种数据库执行相同业务测试，执行竞态检测、根目录测试和真实进程验收。验证从 1b 数据库升级，核对账号、密钥与授权。检查运行手册与交接范围。

## 验证命令

```sh
make test
(cd server && go mod tidy -diff && go vet ./... && go test -race -count=1 ./...)
(cd server && sh scripts/test-db.sh sqlite && sh scripts/test-db.sh postgres && sh scripts/test-db.sh mysql)
sh server/scripts/test-control.sh
```

验收以每个命令成功退出为准。数据库测试使用独立临时库。设备用入网时获得的签名公钥和认证时刻验证新票据，拒绝时不得输出可用的签名票据。第 3 个子项目再接入主控信令、`ConnectRequest` 转发时的重新判定、回显、打洞与中继。
