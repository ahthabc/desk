# Windows 安全桌面阶段性实机验收（第 1–3、6 步）

- 被测版本：分支 `feat/secure-desktop-step1@ef3e1c7`。设备端和主控必须由该提交构建。服务端和 Web 后台代码自 `a178786` 起未变，`a178786` 的服务端包仍可使用。对照的旧版本为 `main@5a0af24`（已推送的 `origin/main`）。
- 设计：[Windows 安全桌面远控设计](superpowers/specs/2026-12-13-windows-secure-desktop-design.md)。
- 本轮不验收第 4、5 步。当前版本**不会**在登录界面、锁屏或 UAC 安全桌面上采集画面或注入输入。本机和后台开关只保存、审计和联动撤销，设备端始终上报 `supports_secure_desktop = false`。任何步骤若看到登录界面画面或能在 UAC 提示上操作，按严重缺陷记录并停止测试。

## 1. 测试包

| 产物 | 位置 | SHA-256 | 说明 |
|---|---|---|---|
| Mac 主控 | `app/build/installers/desk-0.1.0-dev-macos-arm64.pkg` | `093fd78f…e131f` | 由 `ef3e1c7` 构建的开发包，pkg 未签名，应用为 ad-hoc 签名。同目录 12-13 的 deb/rpm 是旧提交构建的，不要使用 |
| 服务端 | `server/bin/test-a178786/desk-server-0.1.0-test.a178786-<平台>.{tar.gz,zip}` | 见同目录 `SHA256SUMS` | linux-amd64、linux-arm64、darwin-arm64、windows-amd64，内嵌本版 Web 后台 |
| 源码 | Git 分支 `feat/secure-desktop-step1` | 记录 `git rev-parse HEAD` | 离线包 `.tmp/desk-secure-desktop.bundle` 对应 `66e70fd`，不含后续验收文档修订 |
| Windows x64 MSI | 需在 Windows 构建机生成 | — | 见第 2 节 |

完整哈希以生成时的终端输出和 `SHA256SUMS` 为准，拷贝到测试机后先核对。

## 2. 在 Windows 构建机生成 MSI

Flutter 的 Windows 桌面端和 WiX 只能在原生 Windows 上构建。构建机需要：

- Visual Studio 2022 的「使用 C++ 的桌面开发」、Windows SDK，在「x64 Native Tools Command Prompt」或同等的开发者 PowerShell 中执行。
- Rust MSVC 工具链（`x86_64-pc-windows-msvc`，1.94 及以上）、Flutter 3.50.1、Python 3.9+、Git。
- 静态 libvpx：执行 `vcpkg install libvpx:x64-windows-static-md`。在构建终端设置 `VPX_DIR` 为 vcpkg 安装目录下的 `installed\x64-windows-static-md` 完整路径，`VPX_LIB_NAME` 取其 `lib\*vpx*.lib` 的文件名，去掉扩展名。见[发布流水线](../.github/workflows/release.yml)。
- WiX 5.0.2 及同版本 Util 扩展：`dotnet tool install --global wix --version 5.0.2`，`wix extension add -g WixToolset.Util.wixext/5.0.2`。

在空目录中用 PowerShell 拉取功能分支。离线构建时将仓库 URL 换成本地 `desk-secure-desktop.bundle` 的路径。

```powershell
git clone -b feat/secure-desktop-step1 https://github.com/ahthabc/desk.git desk
if ($LASTEXITCODE -ne 0) { throw "源码拉取失败" }
Set-Location desk
git rev-parse HEAD
python -B app/tool/build.py --package development
if ($LASTEXITCODE -ne 0) { throw "MSI 构建失败" }
Get-FileHash -Algorithm SHA256 -LiteralPath .\app\build\installers\desk-0.1.0-dev-windows-x64.msi | Format-List Path, Hash
```

输出 `app\build\installers\desk-0.1.0-dev-windows-x64.msi`，开发包未签名。记录其 SHA-256。对照用的旧版 MSI 在 `5a0af24` 上用同样命令构建。

## 3. 测试环境

| 角色 | 配置 |
|---|---|
| 被控 A | Windows 11 24H2 x64，物理显示器，本地账号 + 测试域账号各一，已启用 RDP（仅用于 RDP 断开场景） |
| 被控 B | Windows 10 22H2 x64，可拔除显示器或无头虚拟机，用于无显示器场景 |
| 主控 | macOS 14+ 安装本版 Mac 主控；另备一台旧版主控（`5a0af24`） |
| 服务端 | 本版测试服务端和旧版服务端各一套，隔离部署，测试账号只授予测试设备 |

被控端用 MSI 安装后，在管理员 PowerShell 中执行 `& "$env:ProgramFiles\Desk\desk-agent.exe" enroll --server https://HOST`，将 HOST 替换为测试服务端地址，在后台审批。下文的 `desk-agent` 均指该路径，除普通用户权限测试外使用管理员终端。

每一项记录：日期、被测机、Windows 版本与内部版本号、显示器模式、服务端和主控版本、连接路径（直连或中继）、预期、实际、截图（不得含凭据或他人桌面内容）。日志中不要保存令牌、私钥、密码和画面。

## 4. 验收项目

### 4.1 Windows 服务

1. 安装并入网后执行 `sc.exe qc DeskAgent`，启动类型应为自动。`desk-agent status` 显示已入网和 `secure_desktop=off`。
2. 重启 Windows，不登录任何用户。后台设备应在 1 分钟内在线。
3. 在任务管理器中结束 `desk-agent.exe`（服务进程）。服务应按故障恢复策略自动重启，后台恢复在线。
4. 在已有远控会话时结束服务进程。主控应收到会话结束，用户会话中的 worker 进程应在数秒内消失（管道断开后自行退出），不残留。

### 4.2 控制台识别（只读诊断）

使用 `desk-agent console --watch`，它每 0.5 秒读取一次物理控制台会话，只打印会话号、状态、登录时间和身份戳，不打印用户名，也不采集画面。

| 操作 | 预期输出 |
|---|---|
| 开机后停在登录界面 | `state=logon-screen`。**重点核对**：这一状态依赖 WTS 报告 `WTSConnected`，若显示 `console=none`，记录 `query session` 的输出 |
| 在登录界面登录 | `LoggedIn`，身份戳不变 |
| Win+L 锁屏 / 解锁 | `Locked` / `Unlocked`，身份戳不变 |
| 注销 | `LoggedOut` 或 `Replaced`（Windows 若为登录界面新建会话） |
| 同一控制台换另一账号登录 | `Replaced` |
| 快速切换用户 | `Replaced`，身份戳变化 |
| 从另一台电脑 RDP 登录 A 的同一账号，再断开 RDP | 连接时控制台 `Replaced` 或 `Detached`；断开后回到登录界面，身份戳与此前不同。**重点核对** `ConnectTime` 是否随之变化 |

诊断只读，在被控未入网时也可运行。观察开机未登录或跨注销变化时，使用独立于被测用户会话的管理终端。若当前终端随注销关闭，记为未观察到。若任何一行与预期不符，保留诊断输出，分享 `query session` 结果前遮盖用户名。

### 4.3 本机与后台开关

1. 全新安装后：`desk-agent status` 为 `secure_desktop=off`；后台设备详情「安全桌面访问」为「已关闭」。
2. 用普通用户终端执行 `desk-agent config secure-desktop on`，应因权限不足失败，开关不变。
3. 管理员执行 `on`，输出 `secure_desktop=on`；`%ProgramData%\Desk\audit.log` 新增一行 `secure_desktop.on`，含时间和执行账户。用 `icacls %ProgramData%\Desk\secure-desktop` 核对只有 SYSTEM 和 Administrators。
4. 用记事本（管理员）把 `secure-desktop` 改成乱码，`status` 应显示 `secure_desktop=invalid`；删除该文件后为 `off`。
5. 后台用审计员账号尝试修改开关，应被拒绝。管理员开启后，设备详情显示「后台已开启，设备端未开启」——**这是本阶段的预期**，因为设备端始终上报不支持。后台审计日志应有 `device.secure_desktop` 的前后值。
6. 两边都开启时，主控的桌面列表**不应**出现「Windows 登录界面」，锁屏的控制台**不应**出现 Ctrl+Alt+Delete 按钮。
7. 建立一个普通完全控制会话后，管理员关闭后台开关：本阶段没有带安全桌面许可的会话，现有会话应**不受影响**。本机执行 `off` 也不应影响现有会话，`audit.log` 新增 `secure_desktop.off`。

### 4.4 Worker 生命周期

1. 正常断开后，确认旧会话停止接收画面和发送输入。记录断开前后的 worker PID，同一用户桌面可复用空闲 worker。服务主动关闭管道时，另测旧 worker 的退出耗时，服务最多等待 3 秒再尝试强制结束。区分旧进程残留与服务新启动的 worker。
2. 远控中注销 Windows 用户：主控显示会话结束，worker 退出，后台审计显示结束原因。
3. 远控中结束 worker 进程：主控暂停或结束，服务重新为当前桌面启动新的 worker，旧会话不能继续收到画面。
4. 在混合显卡笔记本上，由 MSI 安装的服务启动的 worker 应使用 DXGI 采集，不回退到 GDI（`e578453` 的修复目前只在手动运行的测试中验证过）。记录显卡型号。
5. 用资源监视器观察 30 次连接与断开后，句柄数和内存没有持续增长，`\\.\pipe\DeskAgent.Worker` 只有一个实例。
6. 用 Process Explorer 确认 worker 以登录用户身份运行，不是 SYSTEM。

### 4.5 主控端

1. 主控连接 RDP 和控制台两个桌面，选择框中的名称与 `query session` 的会话号一致；本阶段不出现「Windows 登录界面」，顶栏不出现「Windows 安全桌面」标签。
2. 远控中锁屏或弹出 UAC：画面暂停，主控显示「等待 Windows 桌面恢复」，不显示锁屏或 UAC 内容；解锁后只显示新画面，暂停前按住的键不会在恢复后继续生效。完全控制会话的等待页另有「断开并使用 RDP 登录」按钮，仅查看会话没有。点击后当前共享结束，进入独立 RDP 登录页，不会自动填入或保存 Windows 密码。
3. 远控中切换用户：原会话结束，主控不显示新用户的桌面。
4. 在控制台桌面点击 Ctrl+Alt+Delete：提示「系统策略决定是否响应，安全界面需在本机操作」。根据本机 `SoftwareSASGeneration` 策略，Windows 显示或不显示安全选项页，但远端都不能看到或操作它。

5. Windows 主控的键盘（`e578453` 新增，需实体键盘，不能用模拟按键代替）：本机启用中文输入法，点击远控画面后输入字母、数字、退格、方向键和 Ctrl+C / Ctrl+V，被控端逐键回显，本机不弹出候选框。焦点移到主控的搜索框等本地输入框后，中文输入法恢复可用。松开按键或窗口失焦后，被控端没有卡住的按键。
6. 主控升级后自动恢复登录：不退出登录，退出客户端后换成新版再启动，无需重新输入账号、密码和验证码。选择「退出登录」后重启，应回到登录页。

### 4.6 断开自动锁屏

在完全控制会话中，桌面解锁状态下分别：

1. 主控点「断开」→ 被控立即锁屏。
2. 拔掉主控网线或关闭 Wi-Fi，等待会话超时 → 被控锁屏。
3. 管理员在后台撤销授权或终止会话 → 被控锁屏。
4. 仅查看会话断开 → **不**锁屏。
5. 本机用户拒绝确认的会话 → **不**锁屏。

### 4.7 无显示器远控

1. 登录后在「设置 → 无显示器远控」添加虚拟显示器，确认 UAC 提示后安装完成。核对驱动包版本 26.12.3。
2. 在「显示设置」把虚拟显示器设为主显示器，远控能看到画面并操作。
3. 拔掉物理显示器，重新连接，画面和输入正常。重启 Windows 后登录（在本机或通过 RDP），再次连接正常。
4. 接回物理显示器并设为主显示器，在同一处移除虚拟显示器，设备管理器中不再有 Desk 注册的显示设备。

### 4.8 版本兼容

| 服务端 | 主控 | 设备端 | 预期 |
|---|---|---|---|
| 新 | 新 | 新 | 全部功能正常，开关如 4.3 |
| 新 | 旧 | 新 | 能列出和连接 RDP 与控制台桌面，不出现登录界面 |
| 新 | 新 | 旧 | 后台开启后显示「后台已开启，设备端未开启」（旧版与未开启的新版无法区分），开关无效，连接正常 |
| 旧 | 新 | 新 | 能连接；主控不显示安全桌面相关内容 |
| 旧 | 旧 | 新 | 能连接，行为与旧版一致 |
| 新服务端升级 | — | — | 旧数据库启动新服务端，自动迁移后旧设备、旧会话记录完整，`secureDesktopAccess` 默认关闭 |

## 5. 进度（2026-12-14）

详细记录见[桌面验收记录](desktop-acceptance.md)。「回环」指单机合成桌面，不能代替实机。

| 项目 | 状态 | 已有证据 | 仍缺 |
|---|---|---|---|
| 4.1 Windows 服务 | 未开始 | 仅核对 MSI 声明的启动类型和故障恢复 | MSI 安装入网、重启后未登录上线、结束服务后的恢复 |
| 4.2 控制台识别 | 部分 | 已解锁状态两次读数一致 | 登录界面、锁屏、注销、换用户、RDP 断开 |
| 4.3 本机与后台开关 | 回环 | 服务端策略和后台端到端测试 | Windows 上的权限、ACL、审计文件和损坏配置 |
| 4.4 Worker 生命周期 | 部分 | worker 拒绝普通用户会话的管道；双显卡 DXGI 手动测试通过 | 真实服务启动 worker、管道关闭后的退出、30 次连接 |
| 4.5 主控端 | 未开始 | 界面测试 | 锁屏和 UAC 暂停、换用户、实体键盘、RDP 登录入口 |
| 4.6 断开自动锁屏 | 未开始 | — | 全部 5 项 |
| 4.7 无显示器远控 | 未开始 | — | 全部 4 项 |
| 4.8 版本兼容 | 回环通过 | `ef3e1c7` 五组交叉连接，数据库迁移 | Windows 实机上的新旧交叉连接 |

实机跨机连接另有两个前置问题：测试服务端签出的票据没有中继地址，直连失败时无法回退；Windows 测试机的 IPv6 回环不通。

## 6. 记录与退出

- 结果写入 `docs/desktop-acceptance.md` 的新小节，注明本文件的版本。
- 测试结束后：本机执行 `desk-agent config secure-desktop off`、`desk-agent unenroll`，卸载 MSI 并确认服务、`%ProgramFiles%\Desk` 和计划内的 `%ProgramData%\Desk` 内容已按预期清理；后台删除测试设备、测试账号和测试策略。
