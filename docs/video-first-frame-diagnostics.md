# Windows 首帧诊断

以管理后台会话 ID 的前 8 位（`sid`）和桌面代次（`epoch`）对照两端记录。重连会换 ID，恢复画面会换代次。只比较同一端的 `elapsed_ms`，两端起点和时钟可能不同。被控端的行首时间为服务写日志的 UTC 时间，主控端 `unix_ms` 为事件发生时的 Unix 毫秒数。

## 记录位置

- Windows 被控端系统服务沿用 `desk-agent log` 的本机管理员日志，默认显示最近 80 行。客户端随附的桌面助手不写系统服务日志。
- 被控机在线时不必登录它：管理后台的「设备详情 → 服务日志」和主控 App 设备列表的「调阅日志」（需要该设备的完全控制权限）可以取到同一份日志的最近 200 行。服务端不保存内容，每次调阅记入操作日志，见[设计](superpowers/specs/2026-12-17-remote-service-log-design.md)。
- macOS 和 Linux 主控端把同样的记录写到标准错误输出，没有文件；要留存就用 `open -n --stderr <文件> Desk.app` 这类方式启动。
- Windows 主控端在当前用户的 `%LOCALAPPDATA%\Desk\logs\video.log` 写入记录。256 KiB 后轮转为 `video.1.log`，保留一份。写入队列上限 64 条。写入失败、队列满或进程突然退出时可能缺行。
- 诊断只记录固定的状态和错误类别、短 ID、序号、尺寸、字节数及耗时等元数据。无图像内容、输入事件、凭据、地址和原始错误文本。仅两端都使用带诊断的版本时才有完整记录，旧会话无法追溯。

## 通道建不起来或建好后没有数据（2026-12-17 增补）

首帧记录从通道建好之后才开始。通道之前和通道之外的三处各有一组记录，都只有固定标签和计数。

**主控建连**（和视频记录写在同一处，`sid` 在拿到票据后才有）：

| 记录 | 含义 |
|---|---|
| `stage=connect_requested` | 连接请求已经服务端发给被控机 |
| `stage=connect_accepted` | 被控机接受，开始尝试直连（最多 5 秒） |
| `stage=connect_relay_requested` | 直连没有握手成功，已向服务端申请中转 |
| `stage=connect_relay_granted`、`connect_relay_bound` | 拿到中转凭据、中转服务确认了本端的绑定 |
| `stage=connect_channel` | 通道建好，之后才有 `rx_start` |
| `stage=connect_failed after=<上一步> reason=…` | 在哪一步之后失败。`after=grant` 表示没拿到票据；`after=relay_bound` 且耗时约 30 秒表示经中转的握手一直没完成 |

**中转服务**（服务端日志）。申请中转时记 `中继通道 session=<sid> channel=<8 位>`；通道空闲 60 秒被回收时记一行 `relay channel=<8 位> open_ms=… forwarded=A/B early=A/B moved=N rebind=N stray=N`，`A` 是主控一侧，`B` 是被控机一侧：

| 字段 | 含义 |
|---|---|
| `forwarded` | 每一侧发来并已转给对端的包数。一侧为 0 表示它的包没有到达中转服务 |
| `early` | 对端还没绑定时收到的包数，握手初期少量出现是正常的 |
| `moved` | 来自已绑定主机、但端口不是绑定时那个的包数。大于 0 表示这一侧的 NAT 中途换了映射，中转不会跟过去，两个方向随之都断 |
| `rebind` | 因该侧已绑定在别的地址而被拒绝的绑定请求数 |
| `stray` | 来自其他地址的包数 |

两侧 `forwarded` 都在增长而两端仍然收不到，问题在中转服务到客户端的回程；都停在很小的数且 `moved` 为 0，是包没有到达中转服务。

**登录后跟到用户桌面**（主控 App 的判断；macOS、Linux 写标准错误输出，Windows 写 `%LOCALAPPDATA%\Desk\logs\app.log`，256 KiB 轮转一份）：

| 记录 | 含义 |
|---|---|
| `handoff stage=armed` | 连接的是登录界面，登录后会自动跟进 |
| `handoff stage=not_armed reason=…` | 不会跟进。`desktops=N` 表示设备当时列出了不止一个桌面（例如刚断开的 RDP 会话还在清单里） |
| `handoff stage=skipped reason=…` | 会话因控制台换号结束，但条件不满足：`no_input`、`input_too_old`（最后一次输入已过 15 秒）、`background`（窗口不在前台）、`not_first_screen`、`leaving`、`phase=…` |
| `handoff stage=lookup` | 开始向服务端查新桌面，最多 12 秒 |
| `handoff stage=target polls=N` | 第 N 次查询拿到新桌面，随后发起新连接（看 `connect_*`） |
| `handoff stage=lookup_failed reason=…` | 没有可跟进的桌面：`desktops=N`、`not_eligible`、`no_new_desktop`、`still_locked`、`target_rejected`、`target_gone`、`deadline`、`cancelled`、`device_missing` |

## 怎样看一次等待

登录换号后若已出现 `handoff_approved`，请查新会话的采集日志。Windows 用户桌面首次创建采集器失败时，`capture_init_retry` 记录首次失败。后续请求按 100、200、400、800 毫秒退避，此后间隔保持 800 毫秒，最多尝试 9 次。每次重新核验当前桌面和权限，暂停或停止时清除重试状态。连续四次遇到相同的设备忙、移除、重置或拒绝访问（`0x80070005`）错误时，可切换至 GDI。没接显示器的控制台会一直拒绝 DXGI 桌面复制，属于最后一种，切换后 `ipc_frame` 显示 `backend=GDI dxgi_hresult=0x80070005`。单次拒绝访问、桌面丢失或会话断开不会触发此回退。

恢复时查看 `capture_init_recovered`，耗尽次数时查看 `capture_init_error`。`attempt` 表示尝试次数，Windows 返回错误码时记录 `hresult`。恢复时的零值表示 DXGI 创建成功。最终以 `ipc_frame` 和主控端 `published` 判断是否出画面。

| 观察 | 可确定的范围 |
|---|---|
| 只有 `tx_start` 或 `capture_requested` | 媒体循环启动或已请求采集。请求可能被合并，不能据此认定工作进程已执行 |
| `capture_deferred`、`source_unavailable` | 本次请求被推迟或源不可用。首帧之前这些状态可以变化 |
| `capturing` 后出现 `capture_init_error`、`capture_error` 或 `capture_empty` | 采集初始化失败、采集报错或本次未取到画面。一次空帧不代表持续故障 |
| `ipc_frame` 带有 `backend=GDI dxgi_hresult=0x887A0027` | DXGI 首帧连续等待超时，GDI 已取到画面，编码后的帧已抵达被控端服务。继续核对 `dropped`、`tx_ack` 和主控的 `published` |
| `encoder_init_error` 或 `captured` 后出现 `encode_error` | 编码器初始化或编码出错。成功时 `encoded` 记录采集和编码的微秒数 |
| `encoded_discarded`，或 `ipc_frame dropped=true` | 已编码的帧在交给媒体循环前被丢弃。检查后续是否有 `tx_frame` |
| `tx_frame` 后有 `tx_error` | 查看打开流、写入、超时或连接中断等错误类别。首次传输确认前每 5 秒汇总 `tx_wait` |
| `tx_ack` | 对端传输层已确认该帧流。应用是否读完、解码、发布需要看主控记录 |
| `rx_wait streams=0` | 主控当前代次尚未接到新单向流。先对照同一代次的发送记录，留意提前到达的帧 |
| `rx_stream` 后无 `rx_frame` | 流可能尚未读完、被重置、类型或代次不符。查看 `rx_error` 和 `rx_wait` 的 `last`、`rejected`、`deferred` |
| `rx_frame` 后有 `reorder_wait` 或 `decode_error` | 已完整收帧，检查重排、参考帧、VP9 解码或尺寸校验。此时可能出现 `request_keyframe` |
| `decoded` 和 `published` | 画面已解码并发布到主控原生缓存。Flutter 纹理及实际屏幕显示还需单独确认 |

首帧发布前，主控约每 5 秒报告一次 `rx_wait`。同一代次重复错误只记录首例和累计数。正常静止画面不会逐帧写日志。管理后台的会话建立和桌面进入事件不能代替这些记录。

## Windows 首帧超时

新建采集器后，DXGI 连续 5 次等待首帧超时（每次 50 毫秒），下次采集请求通过会话检查后使用 GDI。调度和初始化也需要时间，实际出帧可能超过 250 毫秒。被控端日志对 `capture_empty` 去重，不要用它的行数推算超时次数。

零等待轮询和读取错误会中断连续计数。DXGI 产出过完整帧后，静止画面等待超时不会触发切换。回退只对当前采集器有效，重新创建时优先尝试 DXGI。

## 首帧发布后断开

主控端按同一 `sid` 查找下列记录。Windows 会话号、Desk 会话短 ID 和桌面代次是三个不同的值。

- `desktop_pause` 表示暂停展示旧桌面。恢复时 `desktop_resume` 给出新代次和 `secure` 状态。新代次的 `published` 证明主控已收到并发布新画面。仅凭暂停记录中的 `secure=false` 无法判断目标桌面。
- `session_end` 记录本次连接的结束原因和持续时间，即使此前已发布画面也会记录。旧版的 `rx_end` 仅在首帧仍未解码时输出，缺少该行不能证明连接一直存活。
- `reconnected next_sid=…` 关联自动重连前后的两次连接。`reconnect_failed` 和 `reconnect_cancelled` 分别表示失败和取消。只有新的 `rx_start` 无法证明是自动重连。
- 若被控端首先出现 `capture_deferred`，随后约 30 秒仍无 `capturing`，核对被控端本机确认结果。仅凭超时长度无法区分未响应、拒绝和工作进程异常退出。

### 区分被控端的退出原因

若安全桌面已成功传过画面，后续读取返回 `0x80070005`，被控端会记录 `stage=capture_denied_pause`。工作进程立即释放采集和输入资源，不再尝试读取被拒绝的桌面。等待期间即使心跳仍报告原桌面，也不能恢复旧代次。5 秒内仍未观察到桌面切换，会记录 `capture denied without a desktop transition` 并退出。此处理不适用于初始化、编码或输入失败。

会话结束时，已收到首帧传输确认的连接也会记录 `stage=tx_end`，其中 `first_ack` 只说明最后一个桌面代次内是否收到过确认。若原因是 `LocalSessionChanged`，先查同一短 ID 的 `stage=local_session_changed`。其中 `source=frame_channel_closed` 表示视频通道已关闭，`instance_mismatch` 表示工作进程标识不符，`no_desktop` 表示没有活动桌面，`handover_rejected` 表示未获准交接。`start`、`pause`、`capture`、`input` 表示相应命令未能交给本机后端。再对照工作进程在此前记录的错误定位起因。

解锁期间，服务和工作进程独立核对 Windows 控制台。已建立的安全桌面连接若遇到控制台暂时无法查询或目标列表尚未就绪，会暂停并等待最多 5 秒，期间不接受旧桌面的画面或输入。服务发现此状态时记 `stage=console_wait`，确认原控制台和目标恢复时记 `stage=console_restored`。仅工作进程遇到短暂查询失败时，服务侧可能没有这两行。

### 暂停后一直不恢复

主控停在「等待 Windows 桌面恢复」时，被控端的会话还在，但两个工作进程都没有提供可用桌面。暂停满 3 秒，服务记一行 `stage=pause_wait`，此后每 10 秒再记一行，直到恢复或会话结束。正常的锁屏和解锁交接不到 1 秒，不会出现这一行。

| 字段 | 含义 |
|---|---|
| `paused_ms` | 已暂停的毫秒数 |
| `bound` | 会话当前绑定的工作进程：`login`（用户桌面）或 `secure`（安全桌面） |
| `target` | 服务自己从 Windows 读到的所选桌面：`unlocked`、`locked`、`logon_screen`，目标不在列表里时为 `none` |
| `login worker …`、`secure worker …` | 各自最后一次上报：`available`、`reason`、`pending`（显示器尺寸暂不可读）、`size` |
| `wts` | 该工作进程读到的会话锁定标记：`unlocked`、`locked`、`unknown`，没有记录时为 `none` |
| `thread` | 工作进程线程所在的桌面：`default`、`other`，读不到时为 `unreadable` |
| `input` | 当前接收输入的桌面：`default`、`other`，打不开时为 `unreadable`。用户进程打不开安全桌面，属正常 |
| `io` | 该桌面是否正在接收输入 |

登录工作进程只有在 `wts=unlocked`、`thread=default`、`input=default`、`io=true` 且 `pending=false` 时才提供桌面。安全工作进程只在 `input=other` 时提供桌面。两边都不满足的那一项就是卡住的原因。两个工作进程都报 `wts=locked input=default` 时，Windows 已把会话标记为锁定，输入却还在用户桌面上：可能是锁屏界面没有出现，也可能是锁定标记没有更新。

带安全桌面许可的会话在这个状态下等待时（预留桌面，或暂停满 1 秒），服务向 Windows 请求一次安全注意界面，并记一行 `stage=lock_screen_requested session=<控制台会话号> wait=reservation|pause`。之后安全工作进程报 `input=other` 并提供桌面，说明 Windows 响应了；仍是 `input=default`，说明没有响应，先核对本机策略 `SoftwareSASGeneration`。规则见[安全桌面设计](superpowers/specs/2026-12-13-windows-secure-desktop-design.md) 6.4 节。

这四项只有固定取值，不含桌面名称、用户名和按键。它们在上报前一刻单独读取，不参与是否放行的判断；只有安全工作进程的 `input` 一项另被服务用来决定是否请求上面的安全注意界面。登录工作进程退出时，`login worker session N: …` 一行的末尾也带上它最后一次上报。

工作进程的 `console attachment changed` 表示读到了不同的控制台标识。`console unavailable during desktop transition` 表示查询未在时限内恢复。确认交接成功要看主控同一 `sid` 后续的 `desktop_resume secure=false` 和新代次 `published`。

在 `desk-agent log` 中按会话短 ID 和时间对照。被控端的 `stage=target_lost` 表示服务刷新桌面列表时，原目标已消失且连接无法继续跟随。看同一行的 `reason`。

| 值 | 服务当时观察到的状态 |
|---|---|
| `console_number_changed` | Windows 控制台会话号变化 |
| `attachment_changed` | 会话号相同，控制台附着标识变化 |
| `console_unavailable` | 当前查不到原连接所需的控制台 |
| `target_unavailable` | 控制台未变，当前没有可接续的目标 |
| `target_removed` | 连接原本未绑定控制台，所选桌面消失 |

登录后控制台换号时，主控可在同一窗口为新桌面申请一次独立授权。原 `sid` 的 `LOCAL_SESSION_CHANGED` 仍会记录。核对新会话的 `published`、后台设备和账号、主控顶部新控制台编号，不能把旧会话的 `desktop_pause` 当作成功。新旧票据独立，原连接的网络重连标记 `reconnected` 不适用于此流程。详见[换号验收](windows-secure-desktop-acceptance.md#75-登录时-windows-控制台换号)。

启用被控端无人值守后，按时间查看服务日志中的 `stage=handoff_wait`（等待新票据）、`handoff_approved`（核验通过）、`handoff_declined`（未通过，检查 `reason`）和 `handoff_revoked`（授权或信令失效）。`windows_account` 表示登录的 Windows 用户与授权用户不符，`grant` 表示票据、账号、权限或时间不符合要求，`desktop` 表示目标不符。直接连接已解锁桌面的无人值守核验记为 `stage=unattended_approved`。核验通过后仍需检查新会话首帧。日志不记录密码和按键。

若先出现 `secure worker itself` 错误，`capture request failed` 和 `input request failed` 区分失败的请求类型。单独的 `unexpected end of file` 只表示管道读到了末尾。没有 `target_lost` 也不能排除进程早于目录刷新退出。主控顶部的会话号来自最初选中的目标，断开后仍会保留。
