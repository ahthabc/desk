# 子项目 1b 控制面、设备入网与授权 Implementation Plan

> **执行记录（2026-12-13）**　1b 的 10 项任务已完成。后续开发请从[启动说明](../../../README.md)、[服务端代码](../../../server/internal/control/)和文末的 1c 交接表开始。以下补丁保留计划时的参考实现，基于 `29f9b65` 可重放，已交付的分支无需再次应用。
>
> 各任务在隔离副本先验证预期失败，再合入实现。集成人按顺序装配路由。实现补充了 HTTPS 源规范化、毫秒级令牌到期判断、事务回调的回滚验证、设备分页和跨库文本校验。启动时通过 `ticket.LoadSigner` 只读打开票据密钥，缺失时停止启动。命令行参数解析失败时不会回显误传的密码。首次初始化只接受 12–128 字节的 UTF-8 密码。命令行通过 `InitAdminWithTOTP` 在创建超级管理员的同一事务中写入当次配置的 `require_totp`。直接调用 `InitAdmin` 会沿用已有的数据库设置。
>
> 在 macOS arm64 上验证了 Go 1.24.13 和 1.27.1，运行 SQLite、PostgreSQL 16、MySQL 8.0 测试、Go 竞态检测和根目录 `make test`。以真实进程验证回环代理后端与 HTTPS 启动、TOTP 首次绑定、刷新、退出、重启和拒绝重复初始化。另在 PostgreSQL、MySQL 实例上逐一移走三把密钥，确认每次启动都报错且不重新生成密钥。Linux 和 Windows amd64 仅做了禁用 CGO 的交叉构建。

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 启动单实例 `desk-server`，通过 HTTPS 管理账号、设备和授权，完成两种入网流程，并让桌面用户只看见当前获权的设备。

**Architecture:** `server/internal/control` 按业务拆分文件。Go 标准库处理 HTTP，GORM 负责事务。管理写入、审计和授权重判共用一个事务，Cookie 和通知只在提交成功后发出。沿用 1a 的 `ticket.Signer` 与 `deskv1`，不在 1b 签发会话票据。

**Tech Stack:** Go 1.24.0 以上、GORM v1.31.2、modernc.org/sqlite v1.46.1、PostgreSQL、MySQL、go.yaml.in/yaml/v3、x/crypto、jwt/v5、pquerna/otp。全部模块版本与校验和见[依赖补丁](2026-12-13-sp1b-samples/00-deps.patch)。

**Spec:** [设计第 3 版](../specs/2026-12-13-remote-desktop-design.md) §4.1–4.4、§4.7、§5.1–5.3、§10–12、§14。[1a 执行记录](2026-12-13-sp1a-protocol-and-ticket.md)与提交 `f4490b3` 是本计划的起点。

## Global Constraints

- 第一阶段只有一个 `control` 进程。YAML 默认 TCP 443 与 UDP 443。1b 只启动 HTTP 服务，预留 UDP 与中继配置。单独选择 `relay` 或混合角色时报告暂不支持。
- TLS 默认为开启。若由本机反向代理终止 TLS，后端只监听回环地址，Web 的外部地址仍是 HTTPS。数据目录只有服务账户可写，Unix 目录权限 0700、密钥文件 0600，支持同目录硬链接。不可把测试种子、数据库连接串或真实凭据写入仓库。
- 数据库默认 SQLite，开启 WAL 与 5,000 毫秒忙等待。迁移用 GORM，业务查询不写特定数据库的 SQL。涉及数据库的业务测试在 SQLite、PostgreSQL、MySQL 上各跑一次。
- 访问令牌有效期 15 分钟，刷新令牌有效期 30 天，每次刷新都轮换。连续失败 5 次锁定 15 分钟。默认 `require_totp=true`。每次带令牌请求检查账号状态。禁止日志和响应泄露口令、哈希、密钥、挑战密文和刷新凭据。首次绑定和令牌签发只在指定响应中返回必要的凭据。
- 仅 `active` 设备可以被连接。账号禁用一律拒绝。后台角色不授予远控权限。取所有匹配策略的最高权限，`control` 包含 `view`，没有匹配即拒绝。
- 每次成功的 `/api/admin` 写操作记录操作人、时间、来源 IP、操作类型、操作对象和变更前后摘要。操作日志只读。管理员可以经策略为自己授权，不能管理其他后台账号。
- JSON 成功响应为 `{"code":0,"data":...,"message":""}`，失败响应的 `code` 等于 HTTP 错误状态。分页用 `page` 和 `pageSize`，返回 `{items,total}`。所有绝对时间用 Unix 毫秒。
- 1c 实现会话表、签发接口、会话管理与强制断开、超时收尾、信令、在线表、重判与推送。1b 不提供这些接口的虚假成功响应。Web 界面、客户端和中继实现各自按设计 §14 交付。

## Review Focus

1. 同一验证码或刷新令牌并发提交时只有一个请求成功。错误验证码算一次失败，锁定到期前 1 毫秒仍然拒绝。见 Task 4。
2. 业务写入成功后审计缺失或重判报错，业务和审计都不能留下记录，也不能向外通知。见 Task 4、7。
3. 管理员不能通过重置密码、重置 TOTP 或改角色接管后台账号。最后一个启用的超级管理员不能被禁用、降级或删除。见 Task 5。
4. 两台设备争用最后一次入网名额只能成功一台。重复公钥和默认组写入后的失败都必须归还配额。见 Task 7。
5. 同一设备匹配多条策略时只返回一项。移出组后，用原访问令牌查询应立即失权。见 Task 8、10。

---

## 工程师从哪里开始

本计划和[分步补丁](2026-12-13-sp1b-samples/)一起交付。补丁是计划编写时的完整参考代码，下面的步骤供从原始基线复现。每个任务的 `NN-test.patch` 包含完整测试，`NN-code.patch` 包含实现及所需的路由改动。先审阅、后应用，各执行一次。下文提供命令及要核对的断言，实际测试中包含相应分支和错误处理。

在包含 1a 和本计划的干净工作树根目录执行。保留现有 `server/go.mod` 的模块名 `desk/server`。先确认基线。任务 2 和 10 的数据库验收另需 Docker、OpenSSL、PostgreSQL 16 和 MySQL 8.0 镜像，进程冒烟示例使用 Python 3。

```sh
git status --short
git merge-base --is-ancestor f4490b3 HEAD
go version
make test
```

预期工作树为空，祖先检查返回 0，Buf、Go、Rust 都通过。以下命令用 POSIX shell。将两个函数定义在当前 shell 中，重开终端后重新定义。

```sh
apply_sp1b_sample() {
  sample="docs/superpowers/plans/2026-12-13-sp1b-samples/$1.patch"
  git apply --check "$sample" && git apply "$sample"
}
test_sp1b_server() {
  (cd server && CGO_ENABLED=0 go test -count=1 ./...)
}
```

`git apply --check` 失败时先检查基线和前置任务。若已有独立改动，按下面的接口和对应补丁逐项合入，保留现有工作。不要将补丁冲突当作测试先失败的证据。补丁里的根路径按仓库根目录解释，在子目录执行 `git apply` 可能跳过文件。

**并行安排。** 集成人先完成依赖变更。1、2、3 可分开准备，4 依赖 2、3。5、7、8 在 4 后可并行开发，6 使用 5 的 `allowRole`。9 依赖 1–4。10 最后集成。补丁按 01–10 顺序预演了串行落地，只有集成人依次合入 04–08 的 `routes.go`，避免不同代理覆盖同一份路由表。并行测试在各自工作树执行，每次数据库测试用独立实例。各任务引用的两段 shell 函数和前置条件在本节，单独派发任务时保留本节。

### 文件分工

以下文件相对 `server/`。除模块清单和逐步追加的路由表，其余为新增文件。

| 路径 | 职责 | 任务 |
|---|---|---|
| `go.mod`、`go.sum` | 固定完整依赖图 | 1 |
| `internal/control/config.go` | 校验 YAML、TLS、监听地址与角色 | 1 |
| `internal/control/models.go`、`store.go`、`scripts/test-db.sh` | 表、索引、迁移和临时三库环境 | 2 |
| `internal/control/credentials.go` | 密码、TOTP 加密和验证码验证 | 3 |
| `internal/control/server.go`、`auth.go`、`routes.go` | 请求事务、角色门禁、审计、认证与路由装配 | 4–8 |
| `internal/control/admin.go`、`groups.go` | 账号、设置、操作日志、概览、两类组 | 5、6 |
| `internal/control/devices.go`、`access.go` | 令牌与设备生命周期、授权与设备列表 | 7、8 |
| `internal/control/bootstrap.go`、`cmd/desk-server/main.go` | 密钥、初始管理员和 HTTPS 进程 | 9、10 |
| 同目录的 `*_test.go`、`internal/control/flow_test.go` | 单元、事务、HTTP 和命令行验收 | 1–10 |

### HTTP 与数据约定

下文省略前缀的接口路径统一加 `/api`。字段名使用小驼峰。ID 由服务端生成，为 16 字节随机数的小写十六进制。挑战、刷新和入网令牌由 32 字节随机数做无填充 Base64URL 编码，落库仅存 SHA-256 十六进制摘要。设备和票据签名公钥是 32 字节的小写十六进制。`now >= expiresAtMs` 表示已过期。JWT 的时间声明使用标准 NumericDate。

| 调用方 | 访问凭据 | 能力 |
|---|---|---|
| 公开接口 | 无 Bearer，按接口校验密码、挑战、刷新令牌或入网令牌 | 登录、绑定、刷新、退出、设备入网 |
| `login` | 任何有效 Bearer | 信息、权限码、授权设备列表 |
| `staff` | Web 登录的 `auditor`、`admin`、`super_admin` | 管理只读接口，设置除外 |
| `manage` | Web 登录的 `admin`、`super_admin` | 管理写操作，进一步检查目标角色 |
| `super` | Web 登录的 `super_admin` | 其他后台账号和系统设置 |

按 §5.3、§10 的具体约束，审计员不能看系统设置。普通用户请求 Web 登录返回 403。所有角色都可使用桌面登录，桌面签发的凭据不能进入后台。无效凭据返回 401，权限不足返回 403，找不到资源返回 404，重复资源、状态或引用冲突返回 409，参数错误返回 400，请求体超过 64 KiB 返回 413，内部失败返回 500 且隐藏底层错误。默认每页 20 条，页码从 1 开始，最大页码 1,000,000，每页 1–100 条。列表稳定按 ID 排序。

### 额外决定及其影响

- YAML 的 `require_totp` 在首次成功建号时确定，重启不覆盖管理员修改。由关闭切到开启后，未绑定账号不能刷新，已签发的访问令牌最长剩余 15 分钟。绑定成功后旧凭据立即失效。
- Web 客户端的认证写请求要求 `Origin` 与外部 HTTPS 源完全一致。审计默认取 TCP 对端 IP，只有显式配置单个受信任的回环代理 IP 后才读取它覆盖写入的单值 `X-Real-IP`。代理必须丢弃客户端自带的同名头。若不能保证，保留对端 IP。
- 1b 的单实例用进程内互斥锁串行处理请求事务。读取有限大小的请求体、发送响应和提交后的通知都在锁外执行。密码哈希也会占用锁，突发登录可能使其他请求排队。1c 接入信令时应测并发登录下的 5 秒撤销指标，信令心跳不得等待密码校验。
- 入网已提交但响应丢失时，重试可能得到 403 或 409。管理员先核对原设备公钥与登记状态，确认是本次遗留且未投入使用的记录，撤销旧令牌、清理相关引用与记录，重新发令牌入网。禁止仅凭公钥重复就返回已登记设备的身份。

---

### Task 1: 严格解析服务配置

**Files:**
- Create: `server/internal/control/config.go`
- Modify: `server/go.mod`、`server/go.sum`
- Test: `server/internal/control/config_test.go`

**Interfaces:**
- Consumes: 无。先应用固定依赖图，延后到 Task 10 做最终 tidy。
- Produces: `LoadConfig(path string) (Config, error)`。`Config` 公开 `Listen, UDPListen, Origin, TrustedProxy, DataDir string`、`Database.{Driver,DSN}`、`TLS.{Enabled,Cert,Key}`、`Roles []string`、`Relays`、`RequireTOTP bool`。

- [x] **准备依赖。** 执行 `apply_sp1b_sample 00-deps`，再运行 `(cd server && go mod download && go mod verify)`。预期为 `all modules verified`。各步共用该依赖图，最后一步再对全部源码执行 `go mod tidy -diff`。

- [x] **加入[完整测试](2026-12-13-sp1b-samples/01-test.patch)。** 执行 `apply_sp1b_sample 01-test`。`TestConfig` 要求两处端口默认 `:443`，`TLS.Enabled` 和 `RequireTOTP` 为真。拒绝未知字段、第二个 YAML 文档、缺少证书、非法角色、明文监听非回环地址。错误不能回显 DSN。

- [x] **确认失败。** 运行 `test_sp1b_server`，预期出现 `undefined: Config` 或 `undefined: LoadConfig`。

- [x] **加入[完整实现](2026-12-13-sp1b-samples/01-code.patch)。** 执行 `apply_sp1b_sample 01-code`。使用 `yaml.Decoder.KnownFields(true)`，读完首份配置再确认 EOF。`origin` 必须是无路径的 HTTPS 源，`data_dir` 必须是绝对路径。SQLite 的 `dsn` 为文件路径，省略时取 `<data_dir>/desk.db`。MySQL 和 PostgreSQL 必须显式给连接串。`relays` 每项包含 `address` 与 `secret`，1b 只校验配置。

- [x] **确认通过。** 重跑 `test_sp1b_server`。`TestConfig` 通过。

- [x] **提交本任务。**

```sh
git add -- server/go.mod server/go.sum server/internal/control/config.go server/internal/control/config_test.go
git diff --cached --check
git commit -m "feat(server): parse control configuration and validate listener settings"
```

---

### Task 2: 迁移业务表并准备三库测试

**Files:**
- Create: `server/internal/control/store.go`、`server/internal/control/models.go`、`server/scripts/test-db.sh`
- Test: `server/internal/control/store_test.go`

**Interfaces:**
- Consumes: Task 1 的 `Config.Database.Driver`、`Config.Database.DSN` 与 `Config.RequireTOTP`。
- Produces: `OpenDatabase(driver, dsn string, initialTOTP bool) (*gorm.DB, error)`、`requireTOTP(db *gorm.DB) (bool, error)`、`testDB(t *testing.T) *gorm.DB`。

- [x] **加入[完整测试](2026-12-13-sp1b-samples/02-test.patch)。** 执行 `apply_sp1b_sample 02-test`。`TestStore` 连续迁移两次，显式保存的 `false` 不能被初始化值 `true` 覆盖。SQLite 断言 `journal_mode == "wal"` 且 `busy_timeout == 5000`。`TestStoreURI` 要求 Windows 盘符、空格、`#` 和 `?` 都留在路径里。

- [x] **确认失败。** 运行 `test_sp1b_server`，预期出现 `undefined: OpenDatabase`。

- [x] **加入[完整实现](2026-12-13-sp1b-samples/02-code.patch)。** 执行 `apply_sp1b_sample 02-code`。按 §5.2 建立账号与刷新凭据、用户组与成员、设备与组成员、入网令牌、策略、审计、设置共 11 张表。另建 `challenges` 存一次性挑战，不建 1c 的 `sessions`。复合主键防止重复入组。挑战和刷新摘要、用户名和设备公钥各自唯一。用 `FirstOrCreate` 初始化 `require_totp`。

用 `sqlite.New(sqlite.Config{DriverName:"sqlite", DSN:...})` 显式选用注册的 `modernc.org/sqlite`。`go.mod` 仍可能出现间接依赖 `go-sqlite3`。以下无 CGO 构建及实际打开数据库是验收依据。用 [modernc 的 `_pragma` 参数](https://pkg.go.dev/modernc.org/sqlite) 设置 WAL、超时，连接池上限为 1。Windows 盘符转成 `file:///C:/...`，遵循 [SQLite URI 文件名规则](https://www.sqlite.org/uri.html)。业务代码不拼接 SQL。

- [x] **确认通过。** 重跑 `test_sp1b_server`。`TestStore`、`TestStoreURI` 通过。执行 `(cd server && sh scripts/test-db.sh postgres && sh scripts/test-db.sh mysql)`，两次都应看到 `ok`。

- [x] **提交本任务。**

```sh
git add -- server/internal/control/store.go server/internal/control/models.go server/scripts/test-db.sh server/internal/control/store_test.go
git diff --cached --check
git commit -m "feat(server): migrate control tables and verify all three database drivers"
```

---

### Task 3: 密码与 TOTP 原语

**Files:**
- Create: `server/internal/control/credentials.go`
- Test: `server/internal/control/credentials_test.go`

**Interfaces:**
- Consumes: 固定依赖 `golang.org/x/crypto/argon2`、`crypto/cipher` 和 `github.com/pquerna/otp/totp`。
- Produces: `hashPassword(password string) (string, error)`、`verifyPassword(encoded, password string) bool`、`sealTOTP(key [32]byte, userID, secret string) (string, error)`、`openTOTP(key [32]byte, userID, encrypted string) (string, error)`、`totpStep(secret, code string, nowMS, last int64) (int64, bool)`。

- [x] **加入[完整测试](2026-12-13-sp1b-samples/03-test.patch)。** 执行 `apply_sp1b_sample 03-test`。`TestPasswordFormat` 对 11、12、128、129 字节逐一断言，只有中间两项合法。同密码两次哈希不同。`TestEncryptedTOTP` 断言不同用户不能解同一密文，并用 `totpStep(secret,"287082",59000,0)` 得到 `(1,true)`，`last=1` 时失败。

- [x] **确认失败。** 运行 `test_sp1b_server`，预期出现 `undefined: hashPassword`。

- [x] **加入[完整实现](2026-12-13-sp1b-samples/03-code.patch)。** 执行 `apply_sp1b_sample 03-code`。密码使用 Argon2id，设内存 19 MiB、迭代 2 次、并行度 1、16 字节盐和 32 字节输出，参数参照 [OWASP 密码存储指南](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html)。校验前检查参数格式和长度，再做恒定时间比较。

主密钥与 AES-256-GCM 配合，随机 nonce，附加认证数据为 `desk-totp-v1:` 加用户 ID。TOTP 为 SHA-1、6 位、30 秒，允许前后各一步，只接受大于 `last` 的时间步。参照 [RFC 6238 §5.2 与附录 B](https://www.rfc-editor.org/rfc/rfc6238.html#section-5.2)。

- [x] **确认通过。** 重跑 `test_sp1b_server`。`TestPasswordFormat`、`TestEncryptedTOTP` 通过。

- [x] **提交本任务。**

```sh
git add -- server/internal/control/credentials.go server/internal/control/credentials_test.go
git diff --cached --check
git commit -m "feat(server): protect passwords and bind encrypted TOTP secrets to users"
```

---

### Task 4: HTTP 事务、登录、令牌和审计

**Files:**
- Create: `server/internal/control/server.go`、`server/internal/control/auth.go`、`server/internal/control/routes.go`
- Test: `server/internal/control/server_test.go`、`server/internal/control/auth_test.go`

**Interfaces:**
- Consumes: Task 2 的 `*gorm.DB` 与模型，Task 3 的密码、TOTP 函数，1a 的 `*ticket.Signer`。
- Produces: `NewServer(db *gorm.DB, signer *ticket.Signer, master, jwt [32]byte, origin string) *Server`、`(*Server).Handler() http.Handler`、`(*Server).authenticate(db *gorm.DB, bearer string, now int64) (User, string, error)`。注册与审计接口见下表。

- [x] **加入[完整测试](2026-12-13-sp1b-samples/04-test.patch)。** 执行 `apply_sp1b_sample 04-test`。`TestWriteRollback` 让测试写操作漏写审计、再让 `Recheck` 报错，分别断言 HTTP 500、业务行和日志行均为 0、回调未执行。`TestAuditProxy` 断言未信任来源不能覆盖审计 IP。`TestAuthBinding`、`TestAuthLockAndChallengeExpiry`、`TestAuthTokenLifetime`、`TestAuthRefreshAndLogout`、`TestAuthWebCookie`、`TestAuthCodes` 断言绑定、失败计数、边界、轮换和角色。

- [x] **确认失败。** 运行 `test_sp1b_server`，预期出现 `undefined: Server` 或 `undefined: NewServer`。

- [x] **加入[完整实现](2026-12-13-sp1b-samples/04-code.patch)。** 执行 `apply_sp1b_sample 04-code`。先装配 `server.go` 的请求事务，再在 `auth.go` 实现下节流程。`routes.go` 此时只挂 `s.authRoutes(r)` 与 JSON 404。认证适配器 `type credentialVerifier func(c *Call, username, password string) (User, error)` 由 `loginWith` 注入，本期实现 `localAccount`。对照 [RFC 8725 §3](https://www.rfc-editor.org/rfc/rfc8725.html#section-3) 固定 JWT 验签算法与受众。

#### 处理器共用接口

| 接口 | 契约 |
|---|---|
| `(*Server).route(m *http.ServeMux, pattern, scope string, handle func(*Call) (any,error))` | 每个请求在事务内校验 Bearer 和角色。处理器用 `c.DB`，不得在事务里改用 `s.DB`。 |
| `(*Call).Audit(action, object string, before, after any)` | 只传白名单字段。管理写操作必须恰好调用一次。摘要序列化或写日志失败时回滚。 |
| `(*Call).Changed()` | 标记账号、设备、组或策略变化。事务提交前调用 `Server.Recheck(tx,nowMS)`。 |
| `(*Call).After(f func())` | 仅在事务成功提交且未被拒绝后调用，不能提前写响应。 |
| `decode(c *Call, dst any) error`、`fail(status int,msg string) error` | 只接受单个 JSON 值且拒绝未知字段。普通错误回滚。登录失败需要保存计数和消费挑战时限定使用 `commitError(fail(401,...))`。 |
| `list[T any](c *Call,q *gorm.DB) (any,error)`、`paginate[T any](c *Call,rows []T) (any,error)` | 数据库查询先计数再分页，切片由调用方先排序再分页。 |

#### 认证分支

| 请求 | 输入与结果 |
|---|---|
| `POST /auth/login` | `{username,password,client}`，客户端取 `web` 或 `desktop`。已绑定时返回 `{step:"totp",challengeToken}`，未绑定且要求绑定时返回 `{step:"setup",challengeToken}`，其他情况直接完成登录。 |
| `POST /auth/totp/setup` | 输入 `{challengeToken}`，返回 `{secret,uri,challengeToken}`。生成新挑战替代旧值，原来的到期时间不变。仅持久化加密后的待绑定密钥。 |
| `POST /auth/totp/activate`、`POST /auth/login/totp` | 输入 `{challengeToken,code}`。两种用途不通用。验证码错误后回到密码步骤。激活成功递增凭据版本。 |
| `POST /auth/refresh`、`POST /auth/logout` | Web 传 `{client:"web"}`，仅接收 Cookie。桌面端传 `{client:"desktop",refreshToken}`，拒绝混用 Cookie。轮换时要求原记录之前未撤销，更新条数恰好为 1。退出撤销原记录并清理 Cookie。 |
| `GET /user/info`、`GET /auth/codes` | 前者返回 `id,username,role,disabled`。后者为字符串数组。Web 账号有 `admin:read`，管理员另有 `admin:manage`，超级管理员再加 `admin:settings` 和 `admin:staff`。桌面返回空数组。 |

所有挑战有效 5 分钟，绑定用户、客户端、凭据版本和用途。只有完整登录成功才清空连续失败次数。四次密码失败后，即使第五次密码正确，接着输错验证码仍锁定 15 分钟。

登录完成和刷新成功都返回 `accessToken`。JWT 固定 HS256、`iss=desk`、`aud=desk-api`，`sub` 为用户 ID，`jti` 指向该次签发的刷新记录。校验 `exp`、签名、签发时间、刷新记录和当前用户。刷新或退出使旧访问令牌立即失效。Web 只通过 `desk_refresh` Cookie 返回刷新凭据，设置 `HttpOnly`、`Secure`、`SameSite=Strict`、`Path=/api/auth`。桌面端在响应 JSON 中取得 `refreshToken`。

- [x] **确认通过。** 重跑 `test_sp1b_server`。并发争用同一时间步或同一刷新令牌的两次响应各为一个 200、一个 401。首次绑定解密失败后还原主密钥，同一挑战仍可成功。

- [x] **提交本任务。**

```sh
git add -- server/internal/control/server.go server/internal/control/auth.go server/internal/control/routes.go server/internal/control/server_test.go server/internal/control/auth_test.go
git diff --cached --check
git commit -m "feat(server): authenticate web and desktop sessions with transactional audit hooks"
```

---

### Task 5: 账号、设置、审计查询与概览

**Files:**
- Create: `server/internal/control/admin.go`
- Modify: `server/internal/control/routes.go`
- Test: `server/internal/control/admin_test.go`

**Interfaces:**
- Consumes: Task 4 的 `(*Server).route`、`(*Call).Audit`、`(*Call).Changed`、`normalizeUsername(raw string) (string,error)` 与 Task 3 的 `hashPassword`。
- Produces: `(*Server).adminRoutes(r *http.ServeMux)`、`allowRole(actor User, role string) error`。

- [x] **加入[完整测试](2026-12-13-sp1b-samples/05-test.patch)。** 执行 `apply_sp1b_sample 05-test`。`TestAdminUserLifecycle` 断言停用再启用不恢复旧 JWT，重置凭据递增代次，审计与响应无哈希、口令和密钥。`TestAdminRoleBoundaries` 断言不能越权或移除最后一位超级管理员。`TestAdminSettingsAuditOverview` 检查设置、时间筛选和概览。

- [x] **确认失败。** 运行 `test_sp1b_server`，预期出现 `TestAdminUserLifecycle` 的 `POST /api/admin/users` 得到 404。

- [x] **加入[完整实现](2026-12-13-sp1b-samples/05-code.patch)。** 执行 `apply_sp1b_sample 05-code`。`/admin/users` 支持 GET、POST，`/{id}` 支持 GET、PATCH、DELETE，另提供 POST `/{id}/reset-password` 与 `/{id}/reset-totp`。创建传 `{username,password,role}`。PATCH 只认 `username,role,disabled`。用户名去除两端空白并转小写，限定 `[a-z0-9_.-]{3,64}`。检查原角色和目标角色，`admin` 只可管理 `user`。修改时清除挑战和刷新记录，递增版本。删除有直接策略引用的账号返回 409，否则清除成员关系。

`GET/PUT /admin/settings` 只处理 `requireTotp`，HEAD 不得写入。`GET /admin/audit-logs` 支持 `actorId,action,fromMs,toMs`，时间区间两端包含。`GET /admin/overview` 返回 `onlineDevices,activeSessions,pendingDevices`，前两项待 1c 注入运行状态。

- [x] **确认通过。** 重跑 `test_sp1b_server`。三个 `TestAdmin...` 通过。只有超级管理员能读写设置，审计员只能读允许的列表与详情。

- [x] **提交本任务。**

```sh
git add -- server/internal/control/routes.go server/internal/control/admin.go server/internal/control/admin_test.go
git diff --cached --check
git commit -m "feat(server): manage users, system settings and read-only audit logs"
```

---

### Task 6: 用户组与设备组

**Files:**
- Create: `server/internal/control/groups.go`
- Modify: `server/internal/control/routes.go`
- Test: `server/internal/control/groups_test.go`

**Interfaces:**
- Consumes: Task 5 的 `allowRole(actor User, role string) error`、Task 4 的路由与事务，Task 2 的四张组表。
- Produces: `(*Server).groupRoutes(r *http.ServeMux)`、`registerGroup[T UserGroup | DeviceGroup](s *Server, r *http.ServeMux, path, kind string)`。

- [x] **加入[完整测试](2026-12-13-sp1b-samples/06-test.patch)。** 执行 `apply_sp1b_sample 06-test`。`TestGroupLifecycle` 对两类组分别执行增删改查、加成员、重复加入和移除。`TestGroupReferencesAndRoles` 检查后台账号成员的操作权限，以及策略和令牌引用。

- [x] **确认失败。** 运行 `test_sp1b_server`，预期出现 `TestGroupLifecycle` 的 `POST /api/admin/user-groups` 得到 404。

- [x] **加入[完整实现](2026-12-13-sp1b-samples/06-code.patch)。** 执行 `apply_sp1b_sample 06-code`。`/admin/user-groups`、`/admin/device-groups` 都支持 GET 和 POST，`/{id}` 支持 GET、PATCH、DELETE。组名去空白后 1–128 个字符，同类组不可重名。GET `/{id}/members` 分页，PUT 或 DELETE `/{id}/members/{memberId}` 变更成员。组内仍有成员、策略引用或未撤销且尚有配额的有效令牌时拒绝删除，返回 409。只有失效令牌引用时清除其 `group_id` 再删组。同一事务审计并调用 `Changed()`。

- [x] **确认通过。** 重跑 `test_sp1b_server`。两类组行为一致，正常增删返回 200，重复加入 409，移除不存在的成员 404。

- [x] **提交本任务。**

```sh
git add -- server/internal/control/routes.go server/internal/control/groups.go server/internal/control/groups_test.go
git diff --cached --check
git commit -m "feat(server): manage groups and validate membership changes"
```

---

### Task 7: 入网令牌与设备生命周期

**Files:**
- Create: `server/internal/control/devices.go`
- Modify: `server/internal/control/routes.go`
- Test: `server/internal/control/devices_test.go`

**Interfaces:**
- Consumes: Task 4 的 `Server.Signer`、`Online`、`AgentStatus`、`Call`，Task 2 的设备、设备组和令牌模型。
- Produces: `(*Server).deviceRoutes(r *http.ServeMux)`、`enrollDevice(c *Call) (any,error)`。入网响应 `{deviceId,state,keyId,ticketPublicKey}`。

- [x] **加入[完整测试](2026-12-13-sp1b-samples/07-test.patch)。** 执行 `apply_sp1b_sample 07-test`。`TestPendingDeviceLifecycle` 检查同一公钥大小写不同仍视为重复、审批不可绕过、两项 macOS 权限独立。`TestEnrollmentTokenQuotaAndRollback` 覆盖并发仅成功一次和重判失败回滚。`TestEnrollmentTokenExpirationAndRevocation` 要求到期及撤销一律拒绝。

- [x] **确认失败。** 运行 `test_sp1b_server`，预期出现 `TestPendingDeviceLifecycle` 的 `POST /api/device/enroll` 得到 404。

- [x] **加入[完整实现](2026-12-13-sp1b-samples/07-code.patch)。** 执行 `apply_sp1b_sample 07-code`。POST `/admin/enrollment-tokens` 收 `{groupId?,maxUses,expiresAtMs}`，次数至少为 1，过期时间严格大于当前时间。只在创建时返回 `{id,token}`。GET 列表和 POST `/{id}/revoke` 不返回摘要或原文。

公开 POST `/device/enroll` 接受 `{publicKey,hostname,os,osVersion,clientVersion,token?}`。公钥解码后必须是 32 字节，再用小写十六进制存储。无令牌时登记 `pending`。带令牌时用一次有条件的 GORM 更新，要求摘要匹配、未撤销、未过期、`uses < max_uses`，仅当 `RowsAffected == 1` 才继续。将 `active` 设备、默认组成员和扣次放在同一事务。重复公钥返回 409。

`GET /admin/devices` 与 `GET /admin/devices/{id}` 返回 `online` 及 `macosScreenRecording,macosAccessibility`。PATCH `/{id}` 仅改名，DELETE 有直接策略引用时返回 409，其余清除成员再删除。POST `/{id}/approve` 仅 `pending → active`，`disable` 仅 `active → disabled`，`enable` 仅 `disabled → active`。

- [x] **确认通过。** 重跑 `test_sp1b_server`。并发的两个入网请求返回 200 与 403，重判报错时设备、组成员、使用次数全部回滚。返回的 `keyId`、`ticketPublicKey` 等于 1a 签名器的实际值。

- [x] **提交本任务。**

```sh
git add -- server/internal/control/routes.go server/internal/control/devices.go server/internal/control/devices_test.go
git diff --cached --check
git commit -m "feat(server): enroll devices and consume enrollment quotas atomically"
```

---

### Task 8: 策略与设备授权判定

**Files:**
- Create: `server/internal/control/access.go`
- Modify: `server/internal/control/routes.go`
- Test: `server/internal/control/access_test.go`

**Interfaces:**
- Consumes: Task 2 的策略、主体、目标和成员表，Task 4 的 `Call`，1a 的 `deskv1.Permission`。
- Produces: `Authorize(db *gorm.DB, userID, deviceID string) (deskv1.Permission,error)`、`(*Server).accessRoutes(r *http.ServeMux)`、`deviceGrants(db *gorm.DB,userID,deviceID string) ([]deviceGrant,error)`。

- [x] **加入[完整测试](2026-12-13-sp1b-samples/08-test.patch)。** 执行 `apply_sp1b_sample 08-test`。`TestAuthorizeCombinations` 穷举四种主体与目标组合，覆盖禁用、待审批、成员变化和无授权。`TestPolicyLifecycleAndVisibility` 验证权限更新、列表去重、角色不隐含远控授权。

- [x] **确认失败。** 运行 `test_sp1b_server`，预期出现 `undefined: Authorize`。

- [x] **加入[完整实现](2026-12-13-sp1b-samples/08-code.patch)。** 执行 `apply_sp1b_sample 08-code`。`/admin/policies` 支持 GET、POST，`/{id}` 支持 GET、PUT、DELETE。写入体 `{name,subjectType,subjectId,targetType,targetId,permission}`。只接受 `user|user_group`、`device|device_group`、`view|control`，必须验证引用并保留原创建人。每次变更都要审计和重判。

`GET /client/devices` 返回 `{id,name,online,permission}` 列表。先核对账号启用，再按 `view`、`control` 的顺序批量查直授或经组授予的 `active` 设备，按 ID 覆盖去重，排序后分页。`Authorize` 要求两端 ID 非空。无权时返回 `PERMISSION_UNSPECIFIED,nil`，数据库故障时返回错误并拒绝，不能继续签发。

- [x] **确认通过。** 重跑 `test_sp1b_server`。控制权限覆盖查看权限，撤销较高授权后仍保留其余来源的查看权限。无授权的管理员也看不到任何设备。

- [x] **提交本任务。**

```sh
git add -- server/internal/control/routes.go server/internal/control/access.go server/internal/control/access_test.go
git diff --cached --check
git commit -m "feat(server): evaluate direct and group grants for active devices"
```

---

### Task 9: 首次建钥、初始化与重启

**Files:**
- Create: `server/internal/control/bootstrap.go`
- Test: `server/internal/control/bootstrap_test.go`

**Interfaces:**
- Consumes: Task 1 的 `Config`、Task 2 的 `OpenDatabase`、Task 3 的 `hashPassword`、Task 4 的 `NewServer` 和 1a 的 `ticket.LoadOrCreateSigner(path string) (*ticket.Signer,error)`。
- Produces: `InitAdmin(db *gorm.DB, username,password string) error`、`OpenServer(c Config, init bool) (*Server,error)`。

- [x] **加入[完整测试](2026-12-13-sp1b-samples/09-test.patch)。** 执行 `apply_sp1b_sample 09-test`。`TestInitAdmin` 连续建两次只能有一位超级管理员。`TestKeyRecovery` 重启后比较三把密钥，逐个移走文件时均要求启动失败且不能重新生成。

- [x] **确认失败。** 运行 `test_sp1b_server`，预期出现 `undefined: InitAdmin` 或 `undefined: OpenServer`。

- [x] **加入[完整实现](2026-12-13-sp1b-samples/09-code.patch)。** 执行 `apply_sp1b_sample 09-code`。仅首次初始化可建立密钥。主密钥 `master.key` 和 JWT 密钥 `jwt.key` 分别随机生成 32 字节，用十六进制保存。`ticket.key` 沿用 1a 的格式与权限检查。临时文件与最终路径同目录，完整同步后无覆盖发布。已有账号时不再执行初始化，初始化事务用唯一的 `admin_initialized` 设置项防并发重复创建。数据库不能恢复密钥，备份与还原必须同时覆盖密钥目录。

- [x] **确认通过。** 重跑 `test_sp1b_server`。首次管理员角色 `super_admin`，后续初始化报错。已存在的库丢失密钥时启动报错。

- [x] **提交本任务。**

```sh
git add -- server/internal/control/bootstrap.go server/internal/control/bootstrap_test.go
git diff --cached --check
git commit -m "feat(server): initialize control secrets and the first super administrator"
```

---

### Task 10: 启动命令与全流程验收

**Files:**
- Create: `server/cmd/desk-server/main.go`
- Test: `server/cmd/desk-server/main_test.go`、`server/internal/control/flow_test.go`

**Interfaces:**
- Consumes: Task 9 的 `OpenServer` 和 `InitAdmin`、Task 4 的 `(*Server).Handler()`、Task 5–8 注册的业务接口。
- Produces: `cmd/desk-server/main.go` 中 `run(args []string, in *os.File) error`，命令 `desk-server admin init` 与 `desk-server serve`。

- [x] **加入[完整测试](2026-12-13-sp1b-samples/10-test.patch)。** 执行 `apply_sp1b_sample 10-test`。`TestAdminCommand` 从标准输入读取测试密码，重复执行返回错误。`TestHTTPControlFlow` 除初始化外只走 HTTP，依次绑定两名用户、建组、入网、授权、移除成员、查询审计。

- [x] **确认失败。** 运行 `test_sp1b_server`，预期出现 `cmd/desk-server/main_test.go` 报 `undefined: run`。

- [x] **加入[完整实现](2026-12-13-sp1b-samples/10-code.patch)。** 执行 `apply_sp1b_sample 10-code`。两个命令都用 `-config` 指定 YAML，默认 `desk.yaml`。`admin init` 接受 `-username`，默认 `admin`。终端使用 `term.ReadPassword` 隐藏输入，管道读取一行，命令行不接受密码参数。`serve` 按配置启动 TLS 或本机代理后端。HTTP 读头、读请求、写响应、空闲超时分别为 5、15、30、60 秒。

- [x] **确认通过。** 重跑 `test_sp1b_server`。命令行包和控制包都通过。`TestHTTPControlFlow` 中第一次设备列表仅一项且权限 `control`，移出用户组后原令牌看到 0 项。管理员的 8 条写日志均可查询，且无密码、TOTP 密钥、令牌明文。

- [x] **完成下文的集成验收和进程冒烟。** 三库、竞态检测、跨平台构建、根目录测试与命令行登录都成功后再提交。

- [x] **提交本任务。**

```sh
git add -- server/cmd/desk-server/main.go server/cmd/desk-server/main_test.go server/internal/control/flow_test.go
git diff --cached --check
git commit -m "feat(server): start desk-server and verify the complete control-plane flow"
```

---

## 计划预演记录

2026-12-13 在 macOS arm64 和 Go 1.27.1 上从 `f4490b3` 导出干净的 `server/` 和 `proto/`。按顺序应用 1 份依赖补丁、10 份测试补丁、10 份实现补丁。每轮测试补丁产生对应任务列出的预期失败，随后实现补丁使测试通过。复原文件与预演源文件逐字节一致。执行计划时仍需在目标分支复验，预演不代替正式提交。

| 检查 | 预演结果 |
|---|---|
| `CGO_ENABLED=0` 下三库运行 `go test -count=1 ./...` | SQLite 文件、PostgreSQL 16、MySQL 8.0 全部通过。Go 顶层测试共 50 项，含控制包 26 项、命令行 1 项、1a 原有 23 项 |
| 进程验证 | 通过本机 TLS 验证证书和初次登录。另用回环配置检查启动、重启和拒绝重复初始化 |
| 静态和并发检查 | `gofmt`、`go vet`、`go mod tidy -diff`、`go mod verify` 和本机 `go test -race` 均通过 |
| 跨平台 | Windows 与 Linux 的 amd64 无 CGO 交叉构建通过，未在这些平台原生运行服务。三库测试使用本机和临时容器 |

## 集成验收

从仓库根目录执行。进入三库验收前确认 Docker 守护进程可用，准备 `postgres:16-alpine`、`mysql:8.0` 镜像和 OpenSSL。外部数据库测试脚本使用随机库名、随机凭据和回环地址上的临时端口。测试之间清空该临时库的业务表，退出时按容器 ID 清理本次容器与匿名卷。不要用共享库或已有业务库。不要在同一数据库实例内对用例调用 `t.Parallel()`。

```sh
(
  set -e
  cd server
  test -z "$(gofmt -l cmd internal)"
  go mod tidy -diff
  go mod verify
  go vet ./...
  go test -count=1 -race ./...
  sh scripts/test-db.sh sqlite
  sh scripts/test-db.sh postgres
  sh scripts/test-db.sh mysql
  CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build ./...
  CGO_ENABLED=0 GOOS=windows GOARCH=amd64 go build ./...
  CGO_ENABLED=0 go build -o bin/desk-server ./cmd/desk-server
)
make test
git diff --check
```

预期三次都有 `ok`，其中包括 `desk/server/internal/control`、`desk/server/cmd/desk-server`、1a 的 `internal/pb` 与 `internal/ticket`。数据库容器未就绪或测试失败都要返回非零状态。SQLite 文件恢复和命令行默认配置测试固定使用临时 SQLite 文件，其余数据库业务用例通过 `testDB` 连接各轮指定的数据库。Go 竞态检测在本机启用 CGO 的工具链下另跑。通过三库测试后，根目录 `make test` 仍须通过 Buf、Go 和 Rust 检查。

### 进程冒烟

在一个新的测试目录里准备 `desk.yaml`。下面采用本机回环反向代理配置，适合只检查初始挑战。将 `data_dir` 换成新建的私有绝对目录。实际 Web 登录要用 HTTPS 源，直连时将 `tls` 换成 `{enabled: true, cert: /absolute/server.crt, key: /absolute/server.key}`，并把 `origin` 改为证书覆盖的同源地址。

```yaml
listen: 127.0.0.1:18443
udp_listen: ":443"
origin: https://desk.test
tls: {enabled: false}
data_dir: /absolute/private/desk-data
database: {driver: sqlite}
roles: [control]
relays: []
require_totp: true
```

从仓库根目录运行，`DESK_CONFIG` 为上述文件的绝对路径，初始化时在终端输入 12–128 字节的 UTF-8 测试密码。初始化只执行一次。

```sh
server/bin/desk-server admin init -config "$DESK_CONFIG" -username root
server/bin/desk-server serve -config "$DESK_CONFIG"
```

另一终端运行以下命令。密码由 Python 的隐藏输入读取，不放进进程参数或 shell 历史。脚本只打印下一步名称。

```sh
python3 - <<'PY'
import getpass, json, urllib.request
body = dict(username="root", password=getpass.getpass(), client="web")
r = urllib.request.Request(
    "http://127.0.0.1:18443/api/auth/login",
    data=json.dumps(body).encode(),
    headers={"Content-Type": "application/json", "Origin": "https://desk.test"},
)
with urllib.request.urlopen(r, timeout=5) as response:
    envelope = json.load(response)
data = envelope["data"]
assert envelope["code"] == 0 and data["step"] == "setup"
assert data["challengeToken"] and "accessToken" not in data
print(data["step"])
PY
```

预期打印 `setup`。停止进程后再次执行 `serve` 应继续识别原有密钥与账号。重复执行 `admin init` 必须失败。完整绑定、轮换、入网与授权用例分别见 `TestAuthBinding`、`TestAuthRefreshAndLogout`、`TestHTTPControlFlow`。

## 1c 的交接边界

| 1b 已交付的接口 | 1c 必须完成的工作 |
|---|---|
| `Authorize(db *gorm.DB,userID,deviceID string) (deskv1.Permission,error)` | 在签发和转发前使用同一数据库快照核对用户、设备状态及所需权限。无权、离线、数据库出错均不签发。 |
| `Server.Recheck func(*gorm.DB,int64) (func(),error)` | 代替当前空回调，事务内重判全部非终态会话并持久化撤销，返回提交后推送的函数。强制断开独立无条件撤销。不得把网络 I/O 放入事务或依赖回调一定送达。 |
| `Server.Online func(string) bool`、`AgentStatus func(string) *deskv1.AgentStatus`、`ActiveSessions func() int` | 当前分别返回 false、nil、0。1c 接入内存在线表和真实会话统计，设备只在上线和下线时更新最后在线时间。对已批准的待审批设备推送 `DeviceApproved`。 |
| `Server.Signer`、`(*Server).authenticate`、1a 的 `SessionEventAck` | 实现 `POST /api/client/sessions`、会话列表与强制断开、设备信令、授权确认与超时收尾。事件持久化或确认幂等后才发送 Ack。信令重连不恢复终态授权。 |
| 1b 的设备删除、用户删除与操作日志 | 引入会话表时保存历史身份快照，删除不能抹掉审计记录。核对账号和设备变化、失联补报及撤销时限，补上命令行入网至 Rust 验票全流程。 |

1b 验收止于当前授权设备列表与审计查询。到 1c 验收时才判断子项目 1 是否满足设计 §14 的全部完成标准。
