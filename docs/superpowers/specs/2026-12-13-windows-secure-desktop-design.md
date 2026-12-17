# Windows 安全桌面远控设计

- 日期：2026-12-13
- 状态：已评审，第 10 节三项决策均采用推荐方案（2026-12-13）
- 修订：2026-12-15 撤销决策 2。安全桌面访问只由服务端策略决定，被控端的本机开关已移除，受影响的各节以 4.2 节的修订说明为准
- 基线：main@5a0af24
- 关联：[总体设计](2026-12-13-remote-desktop-design.md) 1.2 节「Windows 锁屏和 UAC 画面、无人登录时的远控」，8.1 节进程模型，8.7 节本地图形会话生命周期

## 1. 目标

不依赖 RDP，让独立安装的 Windows 服务在以下画面上提供画面和键鼠：

| 场景 | 现状 | 目标 |
|---|---|---|
| 物理控制台无人登录，停在登录界面 | 不可见，`identify()` 过滤掉无用户会话 | 可连接，可在登录界面输入账号密码 |
| 已登录用户锁屏 | 暂停，等待本机解锁 | 远端可在锁屏界面解锁 |
| 同一会话中弹出 UAC 安全桌面 | 暂停，退出后恢复 | 远端可在 UAC 提示上操作 |
| RDP 断开后控制台回到登录界面 | 原会话结束，无法继续 | 可重新连接控制台登录界面 |
| 远端在登录界面登录后进入新桌面 | 不适用 | 同一次远控无缝切到新用户桌面 |

做法是业界通用的做法：会话 0 的服务以 LocalSystem 令牌在控制台会话里启动一个进程，挂到 `winsta0\Winlogon` 桌面上采集和注入。这是 Windows 允许的服务能力，不修改系统策略，不读取、保存或代填 Windows 凭据。远端在登录界面输入密码，效果等同于在机器前用键盘输入。

### 1.1 不做

- 桌面客户端模式（进程内伴侣）。它以普通用户运行，注销即退出，无法覆盖登录界面。只有管理员用 `desk-agent enroll` 入网的独立服务支持本功能。
- RDP、ICA 会话的锁屏画面。这些会话的锁屏仍然暂停。RDP 会话断开后可连接控制台登录界面，见第 1 节表格。
- 自动登录、凭据代填、修改 `SoftwareSASGeneration` 等本机策略。
- 在用户 `Default` 桌面上以 SYSTEM 身份操作管理员权限窗口（UIPI）。保持现有普通用户 worker，另行评估。
- 隐私模式（被控端黑屏）。

## 2. 术语

| 术语 | 含义 |
|---|---|
| 用户 worker | 现有 worker。以登录用户身份运行在 `winsta0\default`，管道 `DeskAgent.Worker` |
| 安全 worker | 本设计新增。以 LocalSystem 运行在控制台会话，只操作非 `Default` 的输入桌面 |
| 安全桌面 | 输入桌面不是 `Default` 的状态。包括登录界面、锁屏、UAC 提示和 Ctrl+Alt+Delete 选项页，Windows 上它们都位于 `Winlogon` 桌面 |
| 控制台目标 | 当前物理控制台会话（`WTSGetActiveConsoleSessionId`），不论是否有用户登录 |
| 安全桌面访问 | 本设计新增的设备级许可，由服务端策略开启，见第 4 节（2026-12-15 前还需本机管理员开启） |

## 3. 进程模型

### 3.1 两种 worker 并存，按输入桌面分工

控制台目标同时可以有一个用户 worker 和一个安全 worker：

```
            服务进程 (session 0, LocalSystem)
            ├── 管道 DeskAgent.Worker  ── 用户 worker (session N, 用户令牌, winsta0\default)
            └── 管道 DeskAgent.Secure  ── 安全 worker (session N, SYSTEM 令牌, 跟随输入桌面)
```

- 输入桌面是 `Default` 时只有用户 worker 可用，安全 worker 报告「不可用」并释放采集和输入句柄。
- 输入桌面不是 `Default` 时只有安全 worker 可用，用户 worker 按现有逻辑报告锁定并暂停。
- Hub 选当前报告可用的那个 worker。切换时沿用现有的暂停握手和 `desktop_epoch` 递增，不新增恢复路径。

不选择「SYSTEM worker 接管所有桌面」（RustDesk 做法）的原因：

1. 最小权限。SYSTEM 进程不接触用户的 `Default` 桌面，用户桌面上的采集和注入仍在用户身份下完成，审计边界清晰。
2. 复用已验证的用户 worker 和本机确认流程，不改变已上线模式的行为。
3. 代价是锁屏、解锁时多一次 worker 切换，预计 200–500 ms 的停顿。现有锁屏流程本来就有暂停和恢复，用户感知变化不大。

### 3.2 安全 worker 的启动

服务在满足以下全部条件时启动安全 worker，任一条件失效即结束它：

1. 设备的服务端策略已打开（第 4 节；本机开关已于 2026-12-15 移除）。
2. 设备已启用并在线。
3. 存在控制台会话，编号不是 0 也不是 `u32::MAX`。
4. 有一个已预留或进行中的会话，其票据带安全桌面许可（第 5.2 节）。没有会话时不常驻，避免空闲期间的 SYSTEM 进程。

启动步骤（`core/crates/agent/src/windows/secure.rs`，新增）：

1. `OpenProcessToken(GetCurrentProcess)`，`DuplicateTokenEx` 得到主令牌。
2. `SetTokenInformation(TokenSessionId, console)` 把令牌移到控制台会话。服务以 LocalSystem 运行，具备 `SeTcbPrivilege`。
3. 用 `AdjustTokenPrivileges` 删除子进程不需要的特权，只保留 `SeChangeNotifyPrivilege`。访问 `Winlogon` 桌面靠 SYSTEM 身份和桌面 ACL，不需要额外特权。
4. `CreateProcessAsUserW`，`lpDesktop = winsta0\Winlogon`，命令行 `desk-agent secure-worker`，环境块用 `CreateEnvironmentBlock(token=NULL)` 生成的系统环境。
5. 进程收尾不用作业对象。微软文档规定作业内的进程须与作业处于同一会话，会话 0 的服务无法把控制台会话里的 worker 放进作业（第 3 步实现时发现，第 7 步实机确认）。改为两层：服务正常收尾时先关管道，等待 worker 在 3 秒宽限内自行退出，逾时 `TerminateProcess`；服务崩溃时管道断开，worker 读管道失败后自行退出。用户 worker 已按此实现（`supervise::retire`），自行退出保证断开锁屏仍能执行。

2026-12-16 修订：第 2 步或第 4 步被 Windows 拒绝（拒绝访问）时，改用控制台会话里 `winlogon.exe` 的令牌，即 `OpenProcessToken` 后 `DuplicateTokenEx`。它是同一个账户，本来就在那个会话，不需要挪动；之后同样执行第 3 步起的各步，特权照样删到只剩 `SeChangeNotifyPrivilege`。为此服务在 `SeTcbPrivilege` 之外还启用 `SeDebugPrivilege`。两条路都被拒时，服务的记录写明各自卡在哪一步。令牌副本的模拟级别改为 `SecurityImpersonation`，服务自己从不模拟它。

### 3.3 管道和身份校验

- 新管道 `\\.\pipe\DeskAgent.Secure`，SDDL 为 `D:P(A;;GA;;;SY)`，只允许 SYSTEM 连接，并 `reject_remote_clients`。
- 服务端校验：客户端 PID 等于自己创建的进程，客户端会话号等于控制台会话号，客户端令牌是 LocalSystem（`GetNamedPipeClientProcessId` 后 `OpenProcessToken`，`IsWellKnownSid(WinLocalSystemSid)`）。
- worker 端校验：`GetNamedPipeServerSessionId == 0`，与现有 `worker_main` 相同。
- IPC 报文沿用 `ipc::Packet`，不新增消息种类。`Activate` 带上控制台会话号；对安全 worker 而言，会话身份不再是 `Login.stamp()`（无用户时不存在），改为第 3.5 节的控制台身份。

### 3.4 跟随输入桌面

安全 worker 把所有原生调用放在一个专用 OS 线程上。这个线程不创建窗口、不安装钩子，满足 `SetThreadDesktop` 的前提。每个心跳（250 ms）和每次采集前：

1. `OpenInputDesktop(0, FALSE, DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS | DESKTOP_SWITCHDESKTOP | DESKTOP_JOURNALPLAYBACK)`，读 `UOI_NAME`。
2. 名称是 `Default`：报告不可用（`REASON_DESKTOP_UNAVAILABLE`），释放 `Capture` 和 `Input`。安全 worker 永远不在 `Default` 上采集或注入，这一条要有单元测试。
3. 名称与当前线程桌面不同：释放 `Capture` 和 `Input`，`SetThreadDesktop(新句柄)`，走 `reset_output` 和暂停握手，等待新 epoch。
4. 名称相同：继续。

采集：DXGI Desktop Duplication 需要在挂到目标桌面的线程上重新 `DuplicateOutput`。桌面切换后旧对象返回 `DXGI_ERROR_ACCESS_LOST`，走现有 `output_changed` 分支。若 `DuplicateOutput` 在安全桌面上返回 `E_ACCESSDENIED`，回退现有的 GDI 采集。这一点需要实机确认，见第 9 节风险 1。

输入：`SendInput` 只作用于调用线程所在的桌面，安全 worker 的线程已挂到输入桌面，复用 `desk-input` 的 Windows 后端，不改键位映射。

### 3.5 控制台目标与会话身份

现有 `Login` 要求有用户名和登录时间，无用户的控制台不出现在目标列表里。新增控制台目标：

```rust
pub struct Console {
    pub number: u32,       // 控制台会话号
    pub connected: i64,    // WTSINFOEX ConnectTime，会话附着到控制台的时间
    pub user: Option<Login>,
}
```

- 安全 worker 的身份戳是 `hash(number, connected)`。会话号被复用、控制台在会话间切换（快速用户切换、RDP 断开回到控制台）时戳会变化，旧票据失效，与现有 `Login.stamp()` 语义一致。
- 用户在登录界面登录后，控制台会话号不变或切到新会话。安全 worker 发现输入桌面变为 `Default` 后报告不可用，服务按现有流程为新用户会话启动用户 worker，见第 6.2 节。

## 4. 授权：安全桌面访问

登录界面上没有本机用户，现有「独立服务每次本机确认」无法执行。需要一个比普通授权更强的开关。原设计由两把钥匙共同打开；2026-12-15 修订为只由 4.1 节的服务端策略决定，见 4.2 节。

### 4.1 服务端：设备策略

- `devices` 表新增 `secure_desktop_access BOOLEAN NOT NULL DEFAULT FALSE`。
- 只有后台超级管理员和设备管理员可以修改，修改写入审计（谁、何时、旧值、新值）。
- Web 后台设备详情页增加开关，开启时提示：「授权用户可在 Windows 登录界面、锁屏和 UAC 提示上远程操作，无需本机确认」。
- 仅对独立服务入网的 Windows 设备显示。`AgentStatus` 新增 `supports_secure_desktop`（第 5.1 节），旧设备不显示开关。

### 4.2 本机开关（2026-12-15 移除）

原设计要求本机管理员执行 `desk-agent config secure-desktop on` 作为第二把钥匙，理由是只开服务端时，服务端被攻破即可远程登录所有设备的登录界面。该决策已撤销，因为每台设备都要有人执行一次命令，实际部署走不通。新的做法：

- 被控端不再有本机开关。`desk-agent config secure-desktop` 命令、`ProgramData\Desk\secure-desktop` 文件和本机 `audit.log` 已删除。升级前留下的文件不再读取，可以手动删除；执行旧命令会提示本机开关已移除。
- 独立服务入网的 Windows 设备始终上报 `supports_secure_desktop = true`，始终跟随控制台并列出登录界面。是否有权访问只由 4.1 节的设备策略决定：策略关闭时，服务端把登录界面从桌面列表里隐藏，锁屏照旧只能暂停。
- 撤销只走服务端。管理员关闭策略后，带许可的会话立即被断开（现有撤销流程，6.2 节）；本机无法再单独禁止。
- 接受的风险：服务端被攻破即可打开所有已启用策略的设备的登录界面，与采用固定密码的同类产品相当。策略默认关闭，升级不会改变任何设备的策略；但此前已在后台打开策略、只差本机开关的设备，被控端升级后即生效。不需要这样的设备，请在升级被控端前先在后台关闭它的策略。

### 4.3 授权判定

以下条件全部满足，票据才带安全桌面许可：

1. 现有判定得出 `control` 权限。`view` 永不获得安全桌面许可，仅查看用户连接时安全桌面仍暂停。
2. 设备 `secure_desktop_access = true`，且最近一次状态上报 `supports_secure_desktop = true`。后者只表示设备具备能力，即独立服务入网的 Windows 新版本，与本机设置无关（2026-12-15 修订）。
3. 所选桌面是控制台目标，或是控制台上的用户会话（锁屏和 UAC 场景）。RDP、ICA 目标不带许可。

### 4.4 本机确认

开启安全桌面访问的设备，在控制台目标上视为无人值守：

- 安全 worker 不弹确认框（安全桌面上普通进程无法显示窗口，也没有可确认的人）。
- 在同一次远控里，远端从登录界面登录后进入的新用户桌面，用户 worker 沿用本次远控的授权，不再弹确认框。否则确认框出现在远端看不到的 `Default` 桌面上，形成死锁。判定条件：该用户会话的 `LogonTime` 晚于本次远控开始时间，且本次远控持有安全桌面许可。
- 远控开始时已有用户登录的会话，仍按现有规则处理：远程协助模式弹确认，无人值守模式免确认。

已按第 10 节决策 1 采用。

## 5. 协议变更

全部为新增字段，旧版本忽略即可。

### 5.1 signal.proto

```proto
message WindowsDesktop {
  // 现有 1–5
  // 控制台会话无用户登录，停在登录界面。此时 transport 为 console，session_number 为控制台会话号。
  bool logon_screen = 6;
}

message AgentStatus {
  // 现有 1–6
  // 独立服务能启动安全 worker。是否有权使用由服务端的设备策略决定，本机没有开关（2026-12-15 修订）。
  bool supports_secure_desktop = 7;
}
```

`can_request_sas` 放宽为「控制台目标，且票据带安全桌面许可」。登录界面和锁屏上都可以请求 Ctrl+Alt+Delete。

### 5.2 ticket.proto

```proto
message SessionTicket {
  // 现有 1–12
  // 服务端按 4.3 节判定后签入。设备端仅在此为 true 时启动或切换到安全 worker。
  bool secure_desktop = 13;
}
```

票据已签名，设备端无需再次询问服务端。重连换票时按当时的策略重新判定，策略在会话中被关闭时，服务端走现有撤销流程断开会话。

### 5.3 channel.proto

`DesktopState` 新增 `bool secure = 4`。主控端据此显示「Windows 安全桌面」标签，并在登录界面上默认展开 Ctrl+Alt+Delete 按钮。

## 6. 会话生命周期

### 6.1 状态迁移

```
                 输入桌面变为非 Default
   用户 worker ───────────────────────────▶ 安全 worker
   (Default)   ◀───────────────────────────  (Winlogon)
                 输入桌面回到 Default
                 且用户会话可用
```

每次迁移：

1. 原 worker 报告不可用，Hub 走暂停握手。
2. Hub 选另一个 worker，若尚未启动则启动（第 3.2 节），等待其 `Ready` 且可用。
3. 递增 `desktop_epoch`，下发 `Start`，主控端收到新的 `DesktopState`。
4. 任一步超时 10 秒，会话保持暂停，主控端显示「等待 Windows 桌面」，与现有行为相同。

票据不带安全桌面许可时，第 2 步不选安全 worker，行为与现在完全一致。

### 6.2 登录、注销与切换用户

| 事件 | 处理 |
|---|---|
| 远端在登录界面登录 | 控制台进入新用户会话。安全 worker 看到 `Default` 后让出，服务为新会话启动用户 worker，按 4.4 节免确认 |
| 远端解锁锁屏 | 同一会话回到 `Default`，用户 worker 恢复。会话戳不变，沿用原授权 |
| 本机用户注销 | 控制台回到登录界面，安全 worker 接管。用户 worker 退出 |
| 快速用户切换 | 原会话断开，控制台切到新会话的登录界面。控制台身份戳变化，现有远控结束，需重新连接 |
| RDP 连入控制台用户 | 控制台会话离开控制台，戳变化，远控结束 |

快速用户切换和 RDP 抢占时结束远控，而不是自动跟随，是为了不把访问者带到另一个用户的会话，与现有「不自动切换到另一位用户」的规则一致。

### 6.3 断开锁屏

- 现有 `LockOnEnd` 不变：用户 worker 上的完全控制会话结束时锁屏。
- 远控在安全 worker 上结束时不需要锁屏，桌面本来就处于登录、锁屏或 UAC 状态。
- 远端在登录界面登录后结束远控：新用户 worker 已 arm 了 `LockOnEnd`，会话结束时锁屏。这样远端登录后断开，不会把已登录的桌面留在无人看管的屏幕上。

### 6.4 已锁定但输入仍在 `Default`（2026-12-17 增补）

实机记录（无显示器的控制台）显示，Windows 会把控制台会话标记为锁定，而输入桌面仍是 `Default`：一次出现在空闲约 20 分钟后，一次出现在 `LockOnEnd` 锁屏约 11 分钟后。这时用户 worker 因会话已锁定不提供桌面，安全 worker 因输入桌面不是安全桌面不提供桌面（3.4 节第 2 条），进行中的会话暂停到超时，新连接在 4 秒后以 `REASON_DESKTOP_UNAVAILABLE` 失败。Windows 为何处于这个状态尚未查明。

处理：由服务向 Windows 请求一次安全注意界面（`SendSAS`，与 Ctrl+Alt+Delete 按钮是同一个调用），让锁屏的登录界面取得输入，随后安全 worker 按 3.4 节照常跟随。全部条件：

1. 会话带安全桌面许可，票据所指的控制台附着仍是当前控制台（即 3.2 节启动安全 worker 的条件）。
2. 所选目标是该控制台上已登录用户的桌面，服务自己读到它已锁定。登录界面不在此列。
3. 安全 worker 已在该控制台上，报告不可用，且它最近一次上报的输入桌面是 `Default`。
4. 会话正在等待：预留尚未拿到桌面，或者已暂停满 1 秒。正常锁屏在 1 秒内就有登录界面，不会触发。
5. 每次等待只请求一次。会话在新代次开始后，下一次暂停可以再请求。

3.4 节的规则不变：安全 worker 仍然不在 `Default` 上采集或注入，服务也不向 `Default` 发送任何输入。Windows 是否响应由本机策略 `SoftwareSASGeneration` 决定，服务不修改策略。服务日志记一行 `stage=lock_screen_requested session=<控制台会话号> wait=reservation|pause`。Windows 在这个状态下是否响应需要实机确认；若锁定标记其实是过期的（屏幕已是用户桌面），这次请求只会调出安全选项页。

## 7. 审计

沿用现有会话审计，新增事件类型：

- `secure_desktop_entered`、`secure_desktop_left`：带时间和桌面名称（`Winlogon` 或其他）。
- `logon_during_session`：远控期间控制台出现新登录，记录新会话的用户名和登录时间。用户名来自 WTS，不记录凭据。
- 后台修改 `secure_desktop_access`：写入管理审计。

## 8. 实现拆分

| 步骤 | 内容 | 可在 macOS 上测试 |
|---|---|---|
| 1 | 协议字段、Go 绑定、服务端策略列、Web 开关、票据判定和审计 | 是，Go 单测和 Web e2e |
| 2 | `capture`：`Console` 目标、身份戳、`logon_screen` 上报 | 部分，纯逻辑部分 `cfg(test)` |
| 3 | `agent`：管道身份校验（含 SYSTEM 身份）、管道 ACL、worker 收尾宽限。原计划的本机开关与本机审计已于 2026-12-15 移除 | 是，纯逻辑；Windows 部分做类型检查 |
| 4 | 安全 worker：`DeskAgent.Secure` 管道、SYSTEM 令牌启动、专用线程、跟随输入桌面、不碰 `Default` 的守卫 | 守卫逻辑单测 |
| 5 | Hub：双 worker 槽位、按可用性选择、迁移时的 epoch 处理、4.4 节免确认 | 是，沿用 `bridge.rs` 的合成测试 |
| 6 | 主控端：桌面列表显示登录界面目标、安全桌面标签、SAS 按钮 | 是，Flutter 测试 |
| 7 | Windows 实机验收（第 9.2 节）、`docs/desktop-acceptance.md` 补充步骤 | 否 |

步骤 1 和 2–5 可以并行。步骤 5 是改动最集中的地方，`Hub` 的 `worker: Option<Worker>` 需要改为按目标的两个槽位。

## 9. 风险与验证

### 9.1 风险

1. **DXGI 在安全桌面上的行为**。微软文档说明非 SYSTEM 进程在安全桌面上 `DuplicateOutput` 会失败，SYSTEM 进程挂到该桌面后的行为需要实机确认。GDI 回退已存在，但帧率和 CPU 占用要实测。
2. **虚拟显示器和无显示器场景**。登录界面只显示在主显示器上，与现有「采集主显示器」一致，但需要用虚拟显示器验证无显示器时登录界面是否可采集。
3. **SYSTEM 进程的攻击面**。安全 worker 只解析服务发来的 `ipc::Packet`，不处理网络数据，不加载用户配置。管道 ACL 仅 SYSTEM。需要在评审中确认它不链接任何不必要的依赖，例如不加载 Flutter 或 Dart。
4. **安全软件误报**。SYSTEM 进程注入 `Winlogon` 桌面的输入是远控软件的常见行为，部分 EDR 会告警。正式发布需要代码签名，见第 1 期后续的签名任务。
5. **Windows 版本差异**。Windows 10 和 11 的锁屏、Windows Hello、UAC 提示在桌面名称上一致，但仍需逐版本验收。

### 9.2 实机验收清单

在 Windows 10 22H2 和 Windows 11 24H2，各用物理显示器和虚拟显示器跑一遍：

1. 开机后无人登录，远端连接，看到登录界面，输入密码登录，进入桌面后继续操作。
2. 已登录用户 Win+L 锁屏，远端解锁。
3. 远端在用户桌面运行需要提权的程序，在 UAC 提示上点「是」，回到桌面继续操作。
4. 远端在登录界面点 Ctrl+Alt+Delete 按钮，Windows 按本机策略响应。
5. 远端登录后断开，被控端锁屏。
6. 仅查看权限连接，锁屏和 UAC 时仍暂停。
7. 服务端的设备策略关闭，第 1–3 项全部退回暂停行为；会话进行中关闭，会话被断开。被控端升级后如果留有旧的本机开关文件，不影响结果。
8. 本机用户注销，远控停留在登录界面；快速用户切换，远控结束。
9. 停止服务，安全 worker 随之退出（任务管理器中无残留进程）。

## 10. 已定决策

2026-12-13 评审确定，三项均采用推荐方案。决策 2 已于 2026-12-15 撤销。

1. **登录后免确认（4.4 节）**。安全桌面访问开启即视为控制台无人值守，远端登录后进入的会话免确认。未采用的备选：由安全 worker 在 `Winlogon` 桌面上显示确认框。实现成本更高，且确认人就是远端本人，安全收益有限。
2. **两把钥匙（4.2 节）**。保留本机管理员开关，服务端策略和本机开关都开启才生效。**2026-12-15 撤销**：改为只由服务端策略决定，本机开关移除，原因见 4.2 节。
3. **安全 worker 按需启动（3.2 节）**。仅在有带许可的会话时启动，首次进入安全桌面多 200–500 ms。若实机验收发现停顿明显，再改为会话期间常驻。
