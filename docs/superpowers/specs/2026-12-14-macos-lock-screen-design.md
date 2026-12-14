# macOS 锁屏远程解锁设计

- 日期：2026-12-14
- 状态：实现中，待 macOS 实机验收
- 基线：feat/secure-desktop-step1@da5acf3
- 关联：[Windows 安全桌面设计](2026-12-13-windows-secure-desktop-design.md) 第 4、5 节的两把钥匙和票据许可；[总体设计](2026-12-13-remote-desktop-design.md) 8.7 节锁屏暂停

## 1. 目标

已登录用户的 Mac 锁屏后，持有完全控制权限的远端可以看到锁屏界面，并输入该用户的密码解锁。解锁后，同一次远控继续操作用户桌面。

参考 RustDesk 和 CrossDesk 的做法：锁屏期间不停止采集，键鼠在 HID 层注入（`kCGHIDEventTap`）。RustDesk 以 AGPL-3.0 发布，CrossDesk 以 GPL-3.0 发布，Desk 以 Apache-2.0 发布。本设计只参考它们的做法，不复制代码。

### 1.1 不做

- 开机后无人登录时的登录窗口（LoginWindow 会话）。它需要以 root 身份运行在 LoginWindow 会话里的进程。
- 切换用户后跟随到另一位用户。现有规则不变：控制台用户变化即结束远控。
- 保存、代填或读取 macOS 密码。
- 仅查看连接。锁屏时仍按原规则暂停。

## 2. 授权

沿用 Windows 安全桌面的两把钥匙和票据字段，不新增服务端策略。

| 钥匙 | Windows 独立服务 | macOS 独立服务 | macOS 桌面客户端 |
|---|---|---|---|
| 后台 | `secure_desktop_access` | 同左 | 同左 |
| 本机 | `desk-agent config secure-desktop on` | 同左，写入 `/Library/Application Support/Desk` | 本机用户开启的无人值守 |

- 两把钥匙都开启时，设备上报 `supports_secure_desktop`。服务端对完全控制连接签发 `secure_desktop` 票据。
- macOS 没有桌面选择，票据的 `desktop_id` 为空。只有 Windows 设备端要求带许可的票据指定桌面。
- 任一钥匙关闭后，新连接不再获得许可。会话进行中关闭后台开关时，服务端按现有流程撤销会话。本机钥匙关闭后，锁屏代次立即不可用，会话暂停。

## 3. 锁屏代次

锁屏和解锁都会切换代次，与 Windows 设计第 6.1 节相同：

1. worker 上报 `macos_lock_screen_ready`：控制台用户已锁屏，屏幕录制和辅助功能权限都已授予，主显示器尺寸可读。此时 `desktop_available` 仍为 false。
2. Hub 只在票据带许可且本机钥匙开启时把它视为可用，并在 `Start` 里标记 `lock_screen`。
3. 锁屏代次的采集和输入只在锁屏状态下有效，普通代次只在解锁状态下有效。状态与代次不符时，worker 暂停并等待新的代次，旧代次的输入不会落到另一种桌面上。
4. 锁屏代次的 `DesktopState.secure` 为 true，主控端显示「锁屏」。

本机确认：

- 远控开始时已锁屏：锁屏代次不弹确认框，桌面前没有人能确认。
- 同一次远控解锁后：沿用本次授权，不再弹确认框。
- 远控开始时未锁屏：按现有规则处理。

## 4. 断开锁屏

一次远控如果用过锁屏代次，结束时重新锁屏，避免远端解锁后把桌面留在无人看管的状态。macOS 没有公开的立即锁屏接口。这里在运行时解析 `login.framework` 的 `SACLockScreenImmediate`，解析失败时记录警告，不阻止会话结束。

## 5. 验收（实机）

1. 两把钥匙都开启，Mac 锁屏后发起完全控制：能看到锁屏界面，输入密码后解锁，继续操作桌面。
2. 远控中 Ctrl+Cmd+Q 锁屏，再远程解锁：画面暂停后恢复，旧按键不会重放。
3. 仅查看连接，或任一钥匙关闭：锁屏时仍然暂停。
4. 远端解锁后断开：Mac 重新锁屏。
5. 锁屏期间切换到另一位用户：远控结束。
6. 分别验证独立服务和桌面客户端（App Sandbox）两种部署方式下 HID 注入能否到达密码框。
