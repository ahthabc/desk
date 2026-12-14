# Windows 安全桌面阶段性实机验收（第 1–3、6 步）

- 兼容性基线为 `ef3e1c7`，旧版对照为 `5a0af24`。服务端和 Web 运行代码自 `a178786` 起未变，仍可使用该版服务端包。第 4.4 节的采集后端检查使用另行标注的诊断版，两种构建的结果分开记录。
- 设计：[Windows 安全桌面远控设计](superpowers/specs/2026-12-13-windows-secure-desktop-design.md)。
- 本轮不验收第 4、5 步。当前版本**不会**在登录界面、锁屏或 UAC 安全桌面上采集画面或注入输入。本机和后台开关只保存、审计和联动撤销，设备端始终上报 `supports_secure_desktop = false`。普通 Desk 共享中若看到登录界面画面或能在 UAC 提示上操作，按严重缺陷记录并停止测试。结束共享后单独打开的 RDP 登录页另测。
- 第 4、5 步的设备端源码已在分支上实现，但不在第 1 节的任何测试包内，也未经实机验收。含这些改动的构建不适用上一条，见第 7 节。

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
| 新 | 新 | 旧 | 后台开启后显示「后台已开启，设备端未开启」（旧版与未开启的新版无法区分），开关无效，连接正常 |
| 旧 | 新 | 新 | 能连接；主控不显示安全桌面相关内容 |
| 旧 | 旧 | 新 | 能连接，行为与旧版一致 |
| 新服务端升级 | — | — | 旧数据库启动新服务端，自动迁移后旧设备、旧会话记录完整，`secureDesktopAccess` 默认关闭 |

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

## 5. 进度（2026-12-14）

详细记录见[桌面验收记录](desktop-acceptance.md)。「回环」指单机合成桌面，不能代替实机。

| 项目 | 状态 | 已有证据 | 仍缺 |
|---|---|---|---|
| 4.1 Windows 服务 | 未开始 | 仅核对 MSI 声明的启动类型和故障恢复 | MSI 安装入网、重启后未登录上线、结束服务后的恢复 |
| 4.2 控制台识别 | 部分 | 已解锁状态两次读数一致 | 登录界面、锁屏、注销、换用户、RDP 断开 |
| 4.3 本机与后台开关 | 回环 | 服务端策略和后台端到端测试 | Windows 上的权限、ACL、审计文件和损坏配置 |
| 4.4 Worker 生命周期 | 部分 | worker 拒绝普通用户会话的管道。默认 DXGI 和模拟 DXGI 不受支持后的 GDI 均取得 1920×1080 主屏帧 | MSI 服务启动的 worker 后端取样、驱动自然触发 GDI 回退、管道关闭后的退出、30 次连接 |
| 4.5 主控端 | 部分 | 界面测试、证书测试版升级、Windows 到 Mac 的中继画面和鼠标 | 同渠道正式包升级、锁屏和 UAC 暂停、换用户、实体键盘、RDP 登录入口 |
| 4.6 断开自动锁屏 | 未开始 | — | 全部 5 项 |
| 4.7 无显示器远控 | 未开始 | — | 全部 4 项 |
| 4.8 版本兼容 | 基础连接和迁移回环通过 | Windows x64 上 `ef3e1c7` 与 `5a0af24` 五组通过。旧库升级后 6 条设备、4 条会话原字段一致，新增开关均为 0 | 实机新旧交叉、各版本开关和提示 |

**网络按环境分别记录**。12 月 13 日一次外网测试的签票响应中 `relayAddr` 为空，直连失败后没有中继可用。12 月 14 日 Windows 到 Mac 已观察到中继画面和鼠标反馈，其他部署仍需核对当次签票响应及实际路径。该 Windows 测试机访问 `::1` 失败只影响相关 IPv6 回环用例，IPv4 回环和已验证的跨机路径单独判定。详见[跨机实测与网络记录](desktop-acceptance.md)。

## 6. 记录与退出

- 结果写入 `docs/desktop-acceptance.md` 的新小节，注明本文件的版本。
- 测试结束后：本机执行 `desk-agent config secure-desktop off`、`desk-agent unenroll`，卸载 MSI 并确认服务、`%ProgramFiles%\Desk` 和计划内的 `%ProgramData%\Desk` 内容已按预期清理；后台删除测试设备、测试账号和测试策略。

## 7. 第 4、5 步（源码已实现，待实机验收）

本节对应分支上安全 worker 和 Hub 交接的设备端实现，只经过 `core` 的单元测试。第 1 节的测试包不含这些改动。用它构建的版本在开关关闭、或许可未签入票据时，行为与上面各节的预期一致；两边都开启后，行为以本节为准，下面每一项在实机确认前都按「未验证」对待。

### 7.1 行为

1. 安全 worker 只在四个条件同时成立时启动：设备已启用且在线、本机开关开启、有一个票据带安全桌面许可的已预留或进行中的会话、控制台附着未变。任一条件失效，服务关闭 `DeskAgent.Secure` 管道，worker 在 3 秒宽限内自行退出，否则被结束。没有会话时没有常驻的 SYSTEM worker。
2. 安全 worker 以 LocalSystem 运行在控制台会话的 `Winlogon` 桌面，只保留 `SeChangeNotifyPrivilege`。它只在 `Default` 以外的输入桌面上采集和注入，输入桌面回到 `Default` 后随下一个心跳报告不可用。它永不在 `Default` 上工作，也不弹本机确认。
3. 已建立的控制会话遇到锁屏、UAC 提示或回到登录界面时暂停，再由安全 worker 以新的桌面代次继续，主控显示「Windows 安全桌面」。回到用户桌面沿用 6.1 的条件：换了附着、换了用户或丢了许可则结束会话。
4. 在登录界面由远端登录后，登录 worker 不再弹本机确认。这里比设计 4.4 更严：要求远端在本次安全桌面访问期间发送过输入。本机有人在键盘上登录而远端没有输入时，会话结束。
5. 两边都开启后，设备上报 `supports_secure_desktop = true`，桌面列表在控制台停在登录界面时多出「Windows 登录界面」。设备对登录界面、以及会话中已被安全 worker 接管的锁屏，都放行 Ctrl+Alt+Delete 请求，是否响应仍由本机策略决定。

### 7.2 实机待确认

| 项 | 预期 | 现状 |
|---|---|---|
| 安全 worker 启动 | `desk-agent secure-worker` 以 LocalSystem 出现在控制台会话，桌面上没有窗口 | 未验证 |
| `Winlogon` 上的采集 | 锁屏、登录界面、UAC 画面可读。DXGI 被拒时回退 GDI，`status` 显示 `capture=GDI` | 未验证 |
| 向安全桌面注入 | 登录界面可输入密码，UAC 提示可点击，锁屏可解锁 | 未验证 |
| 桌面之间切换 | 锁屏 → 安全选项页 → 解锁的过程中线程换桌面成功，旧代次的输入和帧不进入新代次 | 未验证 |
| 收尾 | 会话结束后安全 worker 在 3 秒内退出，空闲时任务管理器里没有 `secure-worker` | 仅单元测试 |
| 会话交接与免确认 | 7.1 第 3、4 条 | 仅单元测试 |
| WTS 登录时间的量纲 | `desk-agent console` 的 `logon=` 与当前 FILETIME 同一量纲 | 已在 Windows 10 22H2（19045）上只读核对 |
| 登录用户进程进不了安全桌面 | 用户 worker 在任何情况下都拿不到安全桌面 | 已在同一台机器上只读核对 |

### 7.3 已知缺口

- 设计第 7 节的审计事件（`secure_desktop_entered`、`secure_desktop_left`、`logon_during_session`）尚未实现，需要协议和服务端改动。
- 主控不能对已锁屏的控制台发起新连接，桌面列表把锁屏的桌面置灰。锁屏只能在已建立的会话中遇到，或从登录界面开始。
- 非 Windows 平台的构建只做了代码核对，本机没有对应的编译目标。
