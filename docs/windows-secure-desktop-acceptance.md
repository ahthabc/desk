# Windows 安全桌面阶段性实机验收（第 1–3、6 步）

- 兼容性基线为 `ef3e1c7`，旧版对照为 `5a0af24`。服务端和 Web 运行代码自 `a178786` 起未变，仍可使用该版服务端包。第 4.4 节的采集后端检查使用另行标注的诊断版，两种构建的结果分开记录。
- 设计：[Windows 安全桌面远控设计](superpowers/specs/2026-12-13-windows-secure-desktop-design.md)。
- 本轮不验收第 4、5 步。当前版本**不会**在登录界面、锁屏或 UAC 安全桌面上采集画面或注入输入。本机和后台开关只保存、审计和联动撤销，设备端始终上报 `supports_secure_desktop = false`。普通 Desk 共享中若看到登录界面画面或能在 UAC 提示上操作，按严重缺陷记录并停止测试。结束共享后单独打开的 RDP 登录页另测。
- 第 4、5 步的设备端源码已在分支上实现，但不在第 1 节的任何测试包内，也未经实机验收。含这些改动的构建不适用上一条，见第 7 节。
- 2026-12-15 起被控端不再有本机开关，安全桌面访问只由后台的设备策略决定，见设计 4.2 节的修订说明。第 4.3 节里关于本机开关的步骤只适用于此前的测试包；含此改动的构建按第 7 节验收。

## 1. 测试包

| 产物 | 位置 | SHA-256 | 说明 |
|---|---|---|---|
| Mac 主控 | `app/build/installers/desk-0.1.0-dev-macos-arm64.pkg` | `093fd78f…e131f` | 由 `ef3e1c7` 构建的开发包，pkg 未签名，应用为 ad-hoc 签名。同目录 12-13 的 deb/rpm 是旧提交构建的，不要使用 |
| 服务端 | `server/bin/test-a178786/desk-server-0.1.0-test.a178786-<平台>.{tar.gz,zip}` | 见同目录 `SHA256SUMS` | linux-amd64、linux-arm64、darwin-arm64、windows-amd64，内嵌本版 Web 后台 |
| 离线源码 | `desk-windows-acceptance.zip` 内的 `desk-secure-desktop.bundle` 与 `diagnostics.patch` | 见包内 `SHA256SUMS` | bundle 包含新旧基线。补丁含本轮诊断、验收文档和交叉测试脚本。停用只到 `66e70fd` 的旧包 |
| Windows x64 诊断版 MSI | `desk-0.1.0-dev-windows-x64-diagnostics.msi`，单独提供 | `6016981404dfb412d160bf1ec1dd800ef287d0918b61d8628bacf92357ba30b0` | 本轮未签名开发包，使用标准证书校验。已解包核对载荷，未安装 |
| Windows x64 基线 MSI | 分别在新、旧源码目录生成 | 各自记录 | 见第 2 节。诊断包只用于后端检查，不混入基线对照 |

拷贝到测试机后先核对哈希。上表诊断版的哈希只对应本轮提供的文件。重新构建请另记哈希，离线源码按包内的 `SHA256SUMS` 核对。

## 2. 在 Windows 构建机生成 MSI

Flutter 的 Windows 桌面端和 WiX 只能在原生 Windows 上构建。构建机需要：

- Visual Studio 2022 的「使用 C++ 的桌面开发」、Windows SDK，在「x64 Native Tools Command Prompt」或同等的开发者 PowerShell 中执行。
- Rust MSVC 工具链（`x86_64-pc-windows-msvc`，1.94 及以上）、Flutter 3.50.1、Python 3.9+、Git。
- 静态 libvpx：执行 `vcpkg install libvpx:x64-windows-static-md`。在构建终端设置 `VPX_DIR` 为 vcpkg 安装目录下的 `installed\x64-windows-static-md` 完整路径，`VPX_LIB_NAME` 取其 `lib\*vpx*.lib` 的文件名，去掉扩展名。见[发布流水线](../.github/workflows/release.yml)。
- WiX 5.0.2 及同版本 Util 扩展：`dotnet tool install --global wix --version 5.0.2`，`wix extension add -g WixToolset.Util.wixext/5.0.2`。

在空目录中用 PowerShell 执行。离线时先在此目录展开验收 ZIP，使用配套 bundle 和补丁，提前准备依赖缓存。在线时可直接拉取仓库。分支头可能继续前进，两条路径均要检出并核对完整提交号。

```powershell
$new = 'ef3e1c79005c5bb32fc0e0516d9bc9967ea8be87'
$old = '5a0af24f283aed1caedffbb8be40ca7fcd3e690b'
$source = 'https://github.com/ahthabc/desk.git'
if (Test-Path -LiteralPath .\desk-secure-desktop.bundle) {
    $source = (Resolve-Path .\desk-secure-desktop.bundle).Path
    $hashes = Get-Content -LiteralPath .\SHA256SUMS -ErrorAction Stop
    foreach ($name in 'desk-secure-desktop.bundle', 'diagnostics.patch') {
        $sha = (Get-FileHash -LiteralPath $name -Algorithm SHA256 -ErrorAction Stop).Hash
        if ($hashes -notcontains "$sha  $name") { throw "校验失败 $name" }
    }
}
git clone --no-checkout -b feat/secure-desktop-step1 $source desk
if ($LASTEXITCODE -ne 0) { throw "源码拉取失败" }
Set-Location desk
git switch --detach $new
if ($LASTEXITCODE -ne 0 -or (git rev-parse HEAD) -ne $new) { throw "源码缺少目标版本，请更换源码包" }
if (git status --porcelain) { throw "基线目录有本地改动" }
python -B app/tool/build.py --package development
if ($LASTEXITCODE -ne 0) { throw "MSI 构建失败" }
Get-FileHash -Algorithm SHA256 -LiteralPath .\app\build\installers\desk-0.1.0-dev-windows-x64.msi | Format-List Path, Hash
```

输出 `app\build\installers\desk-0.1.0-dev-windows-x64.msi`，开发包未签名。记录其 SHA-256。旧版和诊断版使用独立目录，避免同名 MSI 混用。旧版按上面的步骤改用 `$old`。

**构建诊断版**。在已检出新基线的 `desk` 目录执行下列命令。若使用已包含本轮改动的开发源码，直接从该源码构建并记录提交号和本地改动，跳过应用补丁的操作。验收时同时记录诊断补丁与 MSI 的 SHA-256。

```powershell
git clone --no-checkout . ..\desk-diag
if ($LASTEXITCODE -ne 0) { throw "复制源码失败" }
git -C ..\desk-diag switch --detach $new
if ($LASTEXITCODE -ne 0 -or (git -C ..\desk-diag rev-parse HEAD) -ne $new) { throw "诊断基线不符" }
git -C ..\desk-diag apply --index ..\diagnostics.patch
if ($LASTEXITCODE -ne 0) { throw "诊断补丁不匹配" }
Push-Location ..\desk-diag
try {
    python -B app/tool/build.py --package development
    if ($LASTEXITCODE -ne 0) { throw "诊断版构建失败" }
    Get-FileHash -Algorithm SHA256 -LiteralPath ..\diagnostics.patch, .\app\build\installers\desk-0.1.0-dev-windows-x64.msi
} finally { Pop-Location }
```

## 3. 测试环境

| 角色 | 配置 |
|---|---|
| 被控 A | Windows 11 24H2 x64，物理显示器，本地账号 + 测试域账号各一，已启用 RDP（仅用于 RDP 断开场景） |
| 被控 B | Windows 10 22H2 x64，可拔除显示器或无头虚拟机，用于无显示器场景 |
| Mac 主控 | macOS 14+ 安装本版 Mac 主控，另备一台旧版主控（`5a0af24`） |
| Windows 主控 | 与被控机分开的 Windows 10 22H2 或 Windows 11 x64 电脑，准备实体键盘、中文输入法、同渠道新旧客户端及同一 Windows 用户。第 4.5 节使用完全控制和仅查看两种授权 |
| 服务端 | 本版测试服务端和旧版服务端各一套，隔离部署，测试账号只授予测试设备 |

被控端用 MSI 安装后，在管理员 PowerShell 中执行 `& "$env:ProgramFiles\Desk\desk-agent.exe" enroll --server https://HOST`，将 HOST 替换为测试服务端地址，在后台审批。也可以不开终端：客户端登录页的「连接设置」里有「入网」按钮，经 UAC 和管理员窗口确认后效果相同（第 4.9 节）。下文的 `desk-agent` 均指该路径，除普通用户权限测试外使用管理员终端。

每一项记录：日期、被测机、Windows 版本与内部版本号、显示器模式、服务端和主控版本、连接路径（直连或中继）、预期、实际、截图（不得含凭据或他人桌面内容）。日志中不要保存令牌、私钥、密码和画面。

## 4. 验收项目

### 4.1 Windows 服务

1. 安装并入网后执行 `sc.exe qc DeskAgent`，启动类型应为自动。`desk-agent status` 显示已入网；第 1 节的测试包为 `secure_desktop=off`，2026-12-15 起的构建为 `secure_desktop=supported`，表示具备能力，是否有权使用由后台的设备策略决定。
2. 重启 Windows，不登录任何用户。后台设备应在 1 分钟内在线。
3. 在任务管理器中结束 `desk-agent.exe`（服务进程）。服务应按故障恢复策略自动重启，后台恢复在线。
4. 在已有远控会话时结束服务进程。主控应收到会话结束，用户会话中的 worker 进程应在数秒内消失（管道断开后自行退出），不残留。

### 4.2 控制台识别（只读诊断）

使用 `desk-agent console --watch`，它每 0.5 秒读取一次物理控制台会话，只打印会话号、状态、登录时间和身份戳，不打印用户名，也不采集画面。它还列出 Desk 能识别的登录会话，也就是系统服务提供给主控选择的桌面：`login=会话号 transport=console|rdp|ica locked=true|false`，一个都没有时是 `logins=none`。RDP 保持连接时应出现 `transport=rdp` 的一行。

连接登录界面或锁屏失败、主控显示「远端桌面暂不可用」时，在管理员 PowerShell 里运行 `desk-agent log`。每次申请桌面失败都记一行：票据没有安全桌面权限时直接写明；等了 4 秒也没有桌面时，写下票据的权限、控制台连接是否还在、服务是否该为它启动安全 worker、两个 worker 最后上报的状态（所在桌面、是否可用、原因码、尺寸）；worker 在但不提供桌面时同样。系统服务每次启动安全 worker 另记一行：耗时、结果（启动失败的原因、进程退出码）。worker 自己的报错和服务循环异常结束的原因也在这里。每个会话另记三行：预留用时、与主控建立通道的路径（直连或中继）和用时（没有建成时是原因）、结束原因。时间是 UTC，精确到毫秒。

服务启动的两个 worker 都不开控制台窗口：`desk-agent.exe` 是控制台程序，被控桌面或登录界面上不该多出一个空窗口。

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

> 2026-12-15 起本机开关已移除。第 1–4 步和第 5–7 步里提到本机开关的部分只适用于此前的测试包；新构建的对应检查是第 7.2 节的「唯一的钥匙」一行。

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
4. 在混合显卡笔记本上，用第 2 节的诊断版 MSI 检查服务启动的 worker。记录显卡型号、驱动版本、会话类型和下方诊断结果。此项要求被测主屏使用 DXGI。
5. 用资源监视器观察 30 次连接与断开后，句柄数和内存没有持续增长，`\\.\pipe\DeskAgent.Worker` 只有一个实例。
6. 用 Process Explorer 确认 worker 以登录用户身份运行，不是 SYSTEM。

#### 4.4.1 确认实际采集后端

用已入网的诊断版服务建立普通桌面共享。主控确认收到首帧后，在被控机管理员 PowerShell 取样。分开记录连接前、共享中和断开后的结果。命令查询已有状态，不启动新采集器。服务约每秒刷新，状态文件超过 4 秒会失效。

```powershell
$agent = Join-Path $env:ProgramFiles 'Desk\desk-agent.exe'
1..5 | ForEach-Object {
    $status = & $agent status
    if ($LASTEXITCODE -ne 0) { throw "读取服务状态失败" }
    $fields = $status -split ' ' | Where-Object { $_ -match '^(worker|capture|dxgi_hresult)=' }
    "$(Get-Date -Format HH:mm:ss) $($fields -join ' ')"
    Start-Sleep -Seconds 1
}
```

| 共享中的字段 | 判定 |
|---|---|
| `worker=ready capture=DXGI` | 当前会话已由 DXGI 产帧。持续取样并核对主控画面 |
| `capture=GDI dxgi_hresult=0x887A0004` | 已回退到 GDI，示例错误为 DXGI 不受支持。保留实际错误码，记为回退，DXGI 项未通过 |
| `capture=none` | 没有当前有效帧的后端报告。空闲、暂停、切换后首帧前及旧 worker 均可能出现。共享中持续出现应核对版本和帧状态 |
| 无 `capture` 字段 | 核对诊断版、服务在线与入网状态。旧基线没有该字段，不据此判定后端 |

同一连接暂停或结束后，等待状态刷新，旧后端应消失。恢复后按新帧重新判定。便携诊断版在被控端本机卡片显示「采集 · DXGI」或「采集 · GDI（DXGI 错误码）」。便携版与手动单帧探针均不能替代 MSI 服务验收。后端和错误码只走本机 IPC，不随视频或信令发送给主控。

### 4.5 主控端

1. 主控连接 RDP 和控制台两个桌面，选择框中的名称与 `query session` 的会话号一致；本阶段不出现「Windows 登录界面」，顶栏不出现「Windows 安全桌面」标签。
2. 远控中锁屏或弹出 UAC：画面暂停，主控显示「等待 Windows 桌面恢复」，不显示锁屏或 UAC 内容；解锁后只显示新画面，暂停前按住的键不会在恢复后继续生效。完全控制会话的等待页另有「断开并使用 RDP 登录」按钮，仅查看会话没有。点击后当前共享结束，进入独立 RDP 登录页，不会自动填入或保存 Windows 密码。
3. 远控中切换用户：原会话结束，主控不显示新用户的桌面。
4. 在控制台桌面点击 Ctrl+Alt+Delete：提示「系统策略决定是否响应，安全界面需在本机操作」。根据本机 `SoftwareSASGeneration` 策略，Windows 显示或不显示安全选项页，但远端都不能看到或操作它。

5. 在 Windows 主控启用中文输入法，使用实体键盘和完全控制权限。被控端打开空白记事本并选英文输入。点击远控画面，输入字母、数字，验证退格、方向键和选中文字后 Ctrl+C / Ctrl+V 对远端文本的作用。本机不弹候选框。按住方向键时让窗口失焦，松键后切回，光标应停止移动。返回设备列表，在搜索框确认中文输入法恢复。另测仅查看不会向远端发送按键。
6. 同一 Windows 用户、同一服务器、同一客户端渠道下，确认刷新令牌有效且能写入安全存储。在托盘选「退出 Desk」，确认旧进程结束，换成新版再启动，应自动恢复登录。选「退出登录」后重启，应回到登录页。标准版与证书测试版的记录相互独立，凭据失效时应重新认证。

#### 4.5.1 锁屏提示和恢复隔离（后续源码）

本项需要同时更新被控端和服务端。第 1 节的基线包和前一轮诊断包不含这项改动。普通桌面共享仍须由 Windows 用户在被控端完成登录或解锁，Desk 不接收 Windows 密码。

1. 用独立测试机的便携版作为被控端。保持本机用户会话处于活动状态，按 Win+L。在主控点击「连接」，等状态上报和列表刷新。应看到「Windows 已锁定」，等待期间不签发会话票据。
2. 在被控机本地解锁。等提示更新后，主控应能手动选择「连接此桌面」。再分别验证无活动会话、显示器暂不可用和旧版被控端。没有明确的锁屏报告时，不能把这些情况显示为已锁定。
3. 在已建立的普通共享中短暂锁屏再本地解锁。被控端一旦报告桌面不可用，必须先暂停，再按新的桌面代次恢复。旧代次的输入和帧不得进入恢复后的共享。若换了用户或工作进程，应结束原连接。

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
| 新 | 新 | 旧 | 后台开启后显示「后台已开启，被控端版本不支持」（第 1 节的测试包显示「后台已开启，设备端未开启」），不下发安全桌面许可，主控提示被控端版本不支持，连接正常 |
| 旧 | 新 | 新 | 能连接；主控不显示安全桌面相关内容 |
| 旧 | 旧 | 新 | 能连接，行为与旧版一致 |
| 新服务端升级 | — | — | 旧数据库启动新服务端，自动迁移后旧设备、旧会话记录完整，`secureDesktopAccess` 默认关闭 |

旧设备端停在登录界面时不上报这个桌面：主控列表显示「无活动会话」，等待窗口在无活动桌面的说明后提示被控端的 Desk 版本不支持安全桌面访问、需要升级。

#### 4.8.1 复现五组基础连接

在第 2 节的 `desk` 根目录执行，旁边应有含 `--matrix` 脚本的 `desk-diag`。若另开终端，先按第 2 节设置 `$new` 和 `$old` 的完整提交号。需要 OpenSSL 1.1.1+、Go、Rust、Flutter 和 libvpx。分别导出两个已核对的源码快照，避免切换目录时混入另一版的二进制。请使用空的输出目录。

```powershell
$env:CGO_ENABLED = '0'
foreach ($rev in $new, $old) {
    $root = "..\matrix-$rev"
    if (Test-Path -LiteralPath $root) { throw "已有测试目录 $root" }
    git archive --format=zip -o "$root.zip" $rev
    if ($LASTEXITCODE -ne 0) { throw "导出源码失败 $rev" }
    python -B -m zipfile -e "$root.zip" $root
    if ($LASTEXITCODE -ne 0) { throw "解压源码失败 $rev" }
    go -C "$root/server" build -o desk-server.exe ./cmd/desk-server
    if ($LASTEXITCODE -ne 0) { throw "服务端构建失败 $rev" }
    Push-Location "$root/app"
    try {
        flutter pub get --enforce-lockfile
        if ($LASTEXITCODE -ne 0) { throw "Flutter 依赖准备失败 $rev" }
    } finally { Pop-Location }
    cargo build --locked --manifest-path "$root/core/Cargo.toml" --target-dir "$root/core/target" -p desk-agent -p desk-ffi
    if ($LASTEXITCODE -ne 0) { throw "主控组件构建失败 $rev" }
    cargo build --locked --manifest-path "$root/core/Cargo.toml" --target-dir "$root/core/target" -p desk-session --example desktop
    if ($LASTEXITCODE -ne 0) { throw "合成设备构建失败 $rev" }
}
python -B ..\desk-diag\app\tool\test_widget_session.py --matrix "..\matrix-$new" "..\matrix-$old"
if ($LASTEXITCODE -ne 0) { throw "交叉测试失败，检查最后一组输出" }
```

按上表前五行的顺序切换服务端、主控、合成设备端。主控的 Flutter、FFI 和本机助手始终同版。每组须看到登记与退出通过，以及 `view OK`、`pause OK`、`switch OK`、`relay OK`。暂停用合成 Linux 桌面，切换项选择模拟的 Windows RDP 目标。脚本不覆盖真实控制台、锁屏、后台开关和安全桌面票据。

每组使用独立临时库。第五组的旧服务端退出后，脚本用新服务端启动同一临时库，逐列比对原有设备、会话数据并检查新增开关。两项都应通过。本轮输出为 `upgrade devices OK (6 rows, secure_desktop_access=0)` 和 `upgrade sessions OK (4 rows, secure_desktop=0)`。不要使用生产数据库。

### 4.9 登录前连接设置：私有 CA 与设备服务入网

以下各项都不需要登录 Desk 账号，「连接设置」在登录页登录按钮的下方。第 1–5 项需要一套证书由私有 CA 签发的测试服务端（自建根 CA 签发，SAN 含服务器 IP 或域名）。用正常校验证书的客户端验收，不要用跳过证书校验的测试版。CA 私钥只放在服务端一侧，不放进仓库、日志和截图。

1. **未选 CA 时登录被拒**。地址填私有 CA 服务端后直接登录，应提示「无法验证服务器证书。服务器使用私有 CA 时，请在连接设置中选择 CA 证书」，不应出现验证码或密码错误之类的提示。
2. **选择 CA 并核对指纹**。点「连接设置」→「自定义 CA 证书」，打开管理员给的 CA 证书文件（PEM 或 DER）；对话框弹不出来时，把文件路径粘贴到「证书文件路径」再点「读取」。界面上的主体、签发者、有效期和 SHA-256 应与管理员公布的逐项一致。登录页的地址下方出现「已信任自定义 CA 证书」。
3. **测试连接**。未选 CA 时提示证书不受信任；选对 CA 后提示「连接成功，服务器证书受信任」；把端口改错后提示无法连接服务器。整个过程不发送账号。
4. **登录和信令都信任该 CA**。登录并连接一台被控端，登录和会话都应成功。点「清除」或在「更改」里移除该 CA 后再登录，应重新被拒，提示同第 1 项。换一个没有选过 CA 的服务器地址也一样。可用 `curl --ssl-no-revoke https://HOST/` 对照，Desk 同样不检查证书吊销状态。
5. **便携版被控端**。在没有安装系统服务的 Windows 上运行便携版，用同一私有 CA 服务端登录并开启远控，后台应显示本机在线。便携助手与登录使用同一份 CA 设置。
6. **界面入网**。已安装 MSI 的被控机，在「连接设置」的「本机设备服务」里点「入网」并确认。UAC 同意后弹出的管理员窗口列出「服务器：…」和「CA 证书：SHA-256 …」，指纹应与第 2 项一致，按 `Y`。管理员窗口和「连接设置」里都显示设备编号和等待审批，后台出现待审批设备；审批后 `desk-agent status` 显示已入网，重启后不登录也在线。
7. **取消与拒绝**。入网确认框点「取消」不触发 UAC；UAC 点「否」后界面提示「已取消管理员确认」，服务状态不变；管理员窗口按 `N` 或直接回车显示「已取消，本机没有改动。」，「连接设置」里也显示这一句，而不是「操作未完成」。用中文输入法打出的全角 `ｙ` 同样执行入网。
8. **标准用户**。用不属于管理员组的 Windows 账户登录系统后点「入网」，应直接提示「请使用管理员账户登录 Windows 后再操作」，不弹出凭据框。
9. **查看状态与退网**。「查看状态」经 UAC 后在管理员窗口里显示状态，不需要回答；「退网」还要在那个窗口里按 `Y`。两者的结果都直接显示在「连接设置」里。退网后后台离线、`desk-agent status` 显示未入网，重新入网后恢复。配了自定义 CA 时这两项也应成功，它们不带 CA。
10. **失败原因带回**。让入网失败（例如断开网络后点「入网」，或换一个连不上的服务器地址），「连接设置」里直接显示「失败：」和具体原因，不再是「操作未完成，请看弹出的管理员窗口」；管理员窗口里是同一行。「添加虚拟显示器」「移除虚拟显示器」失败时同样直接显示原因。
11. **管理员保护**。在账户属于 Administrators 组、普通进程没有关联提升令牌的 Windows 11 上（开启「管理员保护」，`desk-agent account` 显示 `linked=0 listed=1 standing=administrator`），点「入网」应弹出 Windows 的授权（Windows Hello 或 PIN），而不是「请使用管理员账户登录 Windows 后再操作」；管理员窗口列出服务器和指纹，按 `Y` 后结果回到「连接设置」。那个窗口由系统临时创建的管理员账户运行，要读得到 Desk 写出的 CA 文件，也写得到结果的管道。
12. **Desk 已在管理员身份下运行**。关闭了 UAC 的机器上，点「入网」不弹确认，直接出现管理员窗口；按 `Y` 后结果回到「连接设置」，不再显示「操作未完成」。
13. **不重复登记**。系统服务入网后（Windows），Desk 设备页的「本机」卡片显示「由系统服务提供」，没有「允许远程控制」开关，`desk-agent service-status` 显示 `enrolled=1`，后台不再出现客户端登记的第二条同名设备。在「连接设置」里给系统服务退网后，卡片恢复为可开关的「本机」，客户端重新登记。入网之前登记的客户端设备记录留在后台并显示离线，由管理员停用或删除。

## 5. 进度（2026-12-14）

详细记录见[桌面验收记录](desktop-acceptance.md)。「回环」指单机合成桌面，不能代替实机。

| 项目 | 状态 | 已有证据 | 仍缺 |
|---|---|---|---|
| 4.1 Windows 服务 | 未开始 | 仅核对 MSI 声明的启动类型和故障恢复 | MSI 安装入网、重启后未登录上线、结束服务后的恢复 |
| 4.2 控制台识别 | 部分 | 已解锁状态两次读数一致 | 登录界面、锁屏、注销、换用户、RDP 断开 |
| 4.3 后台开关 | 回环 | 服务端策略和后台端到端测试 | 实机上的开启与关闭（7.2「唯一的钥匙」）。本机开关已于 2026-12-15 移除，不再有 ACL、审计文件和损坏配置项 |
| 4.4 Worker 生命周期 | 部分 | worker 拒绝普通用户会话的管道。默认 DXGI 和模拟 DXGI 不受支持后的 GDI 均取得 1920×1080 主屏帧 | MSI 服务启动的 worker 后端取样、驱动自然触发 GDI 回退、管道关闭后的退出、30 次连接 |
| 4.5 主控端 | 部分 | 界面测试、证书测试版升级、Windows 到 Mac 的中继画面和鼠标 | 同渠道正式包升级、锁屏和 UAC 暂停、换用户、实体键盘、RDP 登录入口 |
| 4.6 断开自动锁屏 | 未开始 | — | 全部 5 项 |
| 4.7 无显示器远控 | 未开始 | — | 全部 4 项 |
| 4.8 版本兼容 | 基础连接和迁移回环通过 | Windows x64 上 `ef3e1c7` 与 `5a0af24` 五组通过。旧库升级后 6 条设备、4 条会话原字段一致，新增开关均为 0 | 实机新旧交叉、各版本开关和提示 |
| 4.9 连接设置 | 回环 | 真实 TLS 握手的测试：选对该服务器的 CA 才能登录和探测；便携助手的启动消息带 CA；入网按钮传给 desk-agent 的参数；管理员窗口的结果经管道回到调用方的测试（写端关闭后读取、非子进程的回答被丢弃、真实子进程写入）；账户判断的单元测试（已提升、关联令牌、仅系统名单、三者皆无）与 `desk-agent account` 的集成测试 | 实机上的 UAC 与管理员窗口、私有 CA 服务端的登录与信令、便携版被控端、标准用户、失败原因带回、管理员保护、Desk 自身已提权 |

**网络按环境分别记录**。12 月 13 日一次外网测试的签票响应中 `relayAddr` 为空，直连失败后没有中继可用。12 月 14 日 Windows 到 Mac 已观察到中继画面和鼠标反馈，其他部署仍需核对当次签票响应及实际路径。该 Windows 测试机访问 `::1` 失败只影响相关 IPv6 回环用例，IPv4 回环和已验证的跨机路径单独判定。详见[跨机实测与网络记录](desktop-acceptance.md)。

## 6. 记录与退出

- 结果写入 `docs/desktop-acceptance.md` 的新小节，注明本文件的版本。
- 测试结束后：本机执行 `desk-agent unenroll`（此前的测试包先执行 `desk-agent config secure-desktop off`），卸载 MSI 并确认服务、`%ProgramFiles%\Desk` 和计划内的 `%ProgramData%\Desk` 内容已按预期清理；后台关闭测试设备的安全桌面访问，删除测试设备、测试账号和测试策略。

## 7. 第 4、5 步（源码已实现，待实机验收）

本节对应分支上安全 worker 和 Hub 交接的设备端实现，以及主控端放行锁屏控制台的改动，只经过 `core` 和主控端的测试。第 1 节的测试包不含这些改动。用它构建的版本在后台策略关闭时，行为与上面各节的预期一致；后台策略打开后，行为以本节为准，下面每一项在实机确认前都按「未验证」对待。

### 7.1 行为

1. 安全 worker 只在三个条件同时成立时启动：设备已启用且在线、有一个票据带安全桌面许可的已预留或进行中的会话、控制台附着未变。任一条件失效，服务关闭 `DeskAgent.Secure` 管道，worker 在 3 秒宽限内自行退出，否则被结束。没有会话时没有常驻的 SYSTEM worker。
2. 安全 worker 以 LocalSystem 运行在控制台会话的 `Winlogon` 桌面，只保留 `SeChangeNotifyPrivilege`。它只在 `Default` 以外的输入桌面上采集和注入，输入桌面回到 `Default` 后随下一个心跳报告不可用。它永不在 `Default` 上工作，也不弹本机确认。
3. 已建立的控制会话遇到锁屏、UAC 提示或回到登录界面时暂停，再由安全 worker 以新的桌面代次继续，主控显示「Windows 安全桌面」。回到用户桌面沿用 6.1 的条件：换了附着、换了用户或丢了许可则结束会话。
4. 在登录界面由远端登录后，登录 worker 不再弹本机确认。这里比设计 4.4 更严：要求远端在本次安全桌面访问期间发送过输入。本机有人在键盘上登录而远端没有输入时，会话结束。
5. 后台策略打开后，桌面列表在控制台停在登录界面时多出「Windows 登录界面」。设备对登录界面、以及会话中已被安全 worker 接管的锁屏，都放行 Ctrl+Alt+Delete 请求，是否响应仍由本机策略决定。
6. 连接前控制台就已锁屏时，主控可以直接发起连接，落在锁屏界面上解锁。服务端只在票据会带安全桌面许可时才把这个桌面标为可放行；主控据此把它列为可选，并显示「已锁屏 · 可远程解锁」。没有许可时与以前一样置灰，提示等待本机解锁。
7. 远控期间每次进入或离开安全桌面，设备向服务端报告一条带序号的事件，写明时间和桌面名称（通常是 `Winlogon`）。远控期间控制台出现新登录时再报告一条，写明用户名和登录时间，无论是不是远端自己登录的。用户名取自系统；Desk 不读取、不传输、不保存密码。这些事件与连接、建立、结束事件走同一条通道，断线后补报；服务端按会话和序号去重，只接受票据带许可的会话。后台「会话记录 → 详情」按次序列出。
8. 设备总是上报控制台是否停在登录界面。服务端在设备列表里同时说明这次连接为何带或不带安全桌面许可：`granted`、`view`、`device`（被控端版本不支持）、`policy`（管理员未开启）。两者只用于显示，不授予任何访问。
9. 主控端的设备列表据此区分四种状态：已锁屏、未登录、无活动会话、无权限。无权限时写明缺的是哪一项：需要完全控制权限、被控端版本不支持安全桌面访问，或管理员未开启安全桌面访问。旧版服务端不返回这两项，显示与以前一致。
10. 被控端不再有本机开关（2026-12-15）。独立服务入网的 Windows 设备始终上报 `supports_secure_desktop = true`，始终跟随控制台并列出登录界面。是否有权访问只由后台的设备策略决定：策略关闭时，服务端把登录界面从桌面列表里隐藏，锁屏只能暂停；管理员打开后立即生效，不需要在被控机上执行任何命令，关闭则断开带许可的会话。升级前留下的 `secure-desktop` 文件不再读取。升级不会改变后台策略；升级前已在后台打开策略、只差本机开关的设备，被控端升级后即可被远程登录。

### 7.2 实机待确认

| 项 | 预期 | 现状 |
|---|---|---|
| 安全 worker 启动 | `desk-agent secure-worker` 以 LocalSystem 出现在控制台会话，桌面上没有窗口 | 2026-12-16 在 Windows 11 内部版本 26300 上经服务记录验证：worker 在 `Winlogon` 上可用。此前在这台机器上启动被拒绝访问（os error 5），令牌副本改为可模拟级别并加上 winlogon 令牌的备用路径后通过，当时的记录不区分用的是哪一种。桌面上有无窗口未确认 |
| `Winlogon` 上的采集 | 锁屏、登录界面、UAC 画面可读。DXGI 被拒时回退 GDI，`status` 显示 `capture=GDI` | 同一台机器上登录界面的一次会话持续 117 秒，结束时 `capturing=true`。画面是否正确、锁屏和 UAC 画面均未确认 |
| 向安全桌面注入 | 登录界面可输入密码，UAC 提示可点击，锁屏可解锁 | 未验证 |
| 桌面之间切换 | 锁屏 → 安全选项页 → 解锁的过程中线程换桌面成功，旧代次的输入和帧不进入新代次 | 未验证 |
| 收尾 | 会话结束后安全 worker 在 3 秒内退出，空闲时任务管理器里没有 `secure-worker` | 同一次会话：主控结束后 109 毫秒 worker 退出。空闲时是否留有进程未确认 |
| 会话交接与免确认 | 7.1 第 3、4 条 | 仅单元测试 |
| 连接前已锁屏 | 主控从列表直接连接，落在锁屏界面，可远程解锁（7.1 第 6 条） | 仅主控测试和设备单元测试 |
| 已锁定但没有锁屏界面 | 控制台被标记为锁定而输入桌面仍是 `Default`（无显示器的机器上空闲约 20 分钟后，或会话结束锁屏约 11 分钟后出现）。此时连接，或会话因此暂停满 1 秒：服务日志出现 `stage=lock_screen_requested`，随后主控落在锁屏的登录界面，可远程解锁（设计 6.4） | 仅设备单元测试。2026-12-17 实机记录了修复前的现象：连接 4 秒后以 `DesktopUnavailable` 失败，进行中的会话暂停 120 秒后结束 |
| 审计事件 | 锁屏、解锁、在登录界面登录后，后台会话详情依次出现「进入安全桌面 · Winlogon」「离开安全桌面 · Winlogon」「远控期间登录 · 用户名」。本机有人登录而远端没有输入时，登录同样被记录，随后会话结束（7.1 第 7 条） | 仅单元测试 |
| 唯一的钥匙 | 被控机不做任何本机操作。后台策略关闭时，设备详情显示「已关闭」，主控看不到登录界面；管理员打开后显示「已生效」，主控无需升级被控端即可连接登录界面和锁屏。关闭后进行中的许可会话被断开。旧版本留下的 `secure-desktop` 文件不影响结果（7.1 第 10 条） | 仅单元测试 |
| 审计事件补报 | 远控期间断开信令再恢复，已报告的事件不丢失、不重复 | 仅单元测试 |
| 四种状态 | 锁屏、未登录、RDP 断开后无活动会话，以及三种无权限原因下，设备列表和选择框的文字与 7.1 第 8、9 条一致；用 `desk-agent console watch` 核对设备上报的登录界面状态 | 仅主控测试和服务端单元测试 |
| WTS 登录时间的量纲 | `desk-agent console` 的 `logon=` 与当前 FILETIME 同一量纲 | 已在 Windows 10 22H2（19045）上只读核对 |
| 登录用户进程进不了安全桌面 | 用户 worker 在任何情况下都拿不到安全桌面 | 已在同一台机器上只读核对 |

### 7.3 已知缺口

- 设计第 7 节的审计事件（`secure_desktop_entered`、`secure_desktop_left`、`logon_during_session`）和四种状态的区分已在源码中实现，只经过单元测试，见 7.2。在安全桌面上会话结束时只记录「进入」，不记录「离开」，由会话的结束事件收尾。
- 便携版不安装服务，被控端用它时锁屏仍然只能暂停，主控也照旧置灰锁屏的桌面。
- 非 Windows 平台的构建只做了代码核对，本机没有对应的编译目标。

### 7.4 解锁过渡期回归验收

2026-12-17 的旧版实机记录显示首帧正常发布，随后工作进程以 `console attachment changed` 退出，主控未收到新桌面。旧版没有区分控制台暂不可查和标识已经改变。新版已用模拟会话验证下列行为，仍需在目标机复验。

1. 原控制台解锁期间短暂缺少 Windows 会话数据时，连接暂停，旧画面和输入失效。5 秒内核实控制台身份、桌面目标并通过原授权检查后，主控应在相同 `sid` 下收到 `desktop_resume`，随后在新 `epoch` 看到用户桌面的 `published`。核对实际画面与用户桌面一致。
2. 分别验证控制台编号改变、同号但附着标识改变、查询持续失败以及等待中主动断开。旧连接不得获得新桌面权限，断开后不得自行恢复。
3. 保留两端的时间、短会话 ID、桌面代次和事件名。判读见[首帧和桌面切换诊断](video-first-frame-diagnostics.md)。不得记录密码或键盘输入内容。
4. 复验登录画面已显示、随后读取被拒绝的场景。旧版实机记录显示 GDI 首帧已确认，采集返回 `0x80070005`，随后安全 worker 退出并导致管道关闭。新版若遇同一错误，检查被控端 `capture_denied_pause` 和主控端 `desktop_pause`。原控制台身份、许可及登录交接条件均有效时，应在同一 Desk 会话看到用户桌面新代次的 `desktop_resume secure=false` 和 `published`，再验证画面可更新。未出现采集拒绝时无需出现该诊断事件。拒绝持续且 5 秒内未观察到桌面切换时应停止，不重复采集。

### 7.5 登录时 Windows 控制台换号

1. 从系统服务提供的唯一 Windows 登录界面连接。使用已获完全控制和安全桌面许可的账号，在 Desk 前台完成正常 Windows 登录。以被控端的 `target_lost reason=console_number_changed` 确认是否实际换号。旧票据只对原桌面有效，原连接应结束。
2. 主控保留窗口，显示「正在切换 Windows 桌面」。只有原登录界面在最近 15 秒内有交互且收到 `LOCAL_SESSION_CHANGED` 才检查设备列表，最多等待 12 秒。只有原设备上唯一、会话号及桌面 ID 均已改变的未锁定控制台符合条件。主控申请一次全新票据，检查登录状态、设备公钥及新会话 ID。服务器和被控端按新连接重新授权。满足下方无人值守条件时自动进入，其余情况仍按原流程确认或拒绝。
3. 成功时，后台应有独立的两条会话记录。主控日志应从旧 `sid` 的 `session_end` 转为新 `sid` 的 `rx_start`、`decoded` 和 `published`，顶栏显示新会话号。核对画面持续更新，旧按键和鼠标状态不得延续。若原控制台未换号，按 7.4 验收。
4. 分别测试撤销许可、公钥变化、多桌面、RDP、目标再次变化、被控端拒绝或未确认、等待时主动断开。不得显示未经批准的桌面，不得循环申请访问。正常登录后再切换用户也不得触发本流程。

#### 系统服务的无人值守模式

1. 主控和被控端均安装新版 MSI。被控端本机卡片显示「由系统服务提供」时，检查「本机远控模式」。已经显示「无人值守」即可测试。需要开启时，使用目标 Windows 用户在服务在线、已获批且没有远程会话时选择「无人值守」，完成管理员确认。验证时无需停止服务、填写主控用户 ID 或执行接续命令。
2. 后台为该设备和主控账号授予完全控制，开启安全桌面访问。实际登录时由 Windows 验证密码，Desk 不保存密码。服务根据本机授权记录核对服务器、签名密钥、设备身份及登录进程的用户 SID。这里的授权适用于后台当前和以后批准的账号，范围限于该 Windows 用户的唯一、已解锁的本地控制台，RDP 桌面不适用。
3. 从 Windows 登录画面登录，换号后查看新会话。服务检测到换号时应记录 `stage=handoff_wait`。下一次接续须在 15 秒内使用同一 Desk 账号的新票据，且目标桌面 ID 及会话 ID 都应更新。核验通过时记录 `stage=handoff_approved`。核对主控进入用户桌面后画面和键鼠恢复，无人需要在被控端点击确认。直接连接符合条件的已解锁桌面时记录 `stage=unattended_approved`。
   - 核对新会话的被控端 `tx_ack` 和主控端 `published`。持续移动窗口、操作键鼠至少 30 秒，确认不会自动重新锁屏。若首帧前出现 `capture_init_retry`，核对后续恢复情况，单独的 `handoff_approved` 不能证明画面已恢复。
   - 分别验证主动断开和工作进程管道意外关闭。完全控制结束时，原用户桌面仍活动才应触发锁屏。重复采集、输入和同一次连接暂停恢复时均不应触发断开锁屏。
4. 在本机模式中选回「远程协助」，检查依赖该授权的活动连接停止，下一次连接用户桌面恢复确认。另测服务退网、权限撤销、其他 Windows 用户、同机多个桌面及信令离线，均不得凭旧记录自动进入。重新入网后检查模式已重置。
5. 旧版个人客户端与系统服务是不同的入网设备，前者的记录不能转授给后者。旧版系统服务已经保存的指定账号接续许可应显示为限定范围，仍只允许原账号换号接续。除非所有者主动更改模式，升级不扩大范围。仅后台安全桌面权限不能代替无人值守授权。
