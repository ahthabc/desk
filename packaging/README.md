# Desk 客户端安装包

在目标系统、目标架构上使用 Python 3.9+。从仓库根目录运行，先按 [app 的构建说明](../app/README.md) 准备完整的 Flutter Release 目录和单独的 Rust `desk-agent`。两者应使用同一份源码、架构和 libvpx。版本使用三个数字段，升级时递增版本。

[libvpx.txt](../app/licenses/libvpx.txt) 由上游 [LICENSE](https://github.com/webmproject/libvpx/blob/v1.17.0/LICENSE) 和 [PATENTS](https://github.com/webmproject/libvpx/blob/v1.17.0/PATENTS) 按顺序直接拼接。已核对 v1.12.0 与 v1.17.0 的两份原文一致。更新 libvpx 时，请按实际版本复核原文，若有变动，同步更新许可文件和 `package.py` 中的 SHA-256。打包时会核对 PKG、DEB 和 RPM 的解包内容，Windows 会检查应用目录中的许可文件并核对 MSI 解包后的文件哈希。旧构建若缺少专利授权文本，请重新构建应用。

## 本地开发包

通常运行 `make package-client` 即可编译并打包到 `app/build/installers/`。以下命令用于直接打包已经准备好的构建产物。

```sh
python3 packaging/package.py macos --development --version 0.1.0 \
  --app app/build/macos/Build/Products/Release/desk-app.app \
  --agent core/target/release/desk-agent --out app/build/packages

python3 packaging/package.py linux --development --version 0.1.0 \
  --app app/build/linux/x64/release/bundle \
  --agent core/target/release/desk-agent --out app/build/packages
```

```powershell
python packaging/package.py windows --development --version 0.1.0 `
  --app app/build/windows/x64/runner/Release `
  --agent core/target/release/desk-agent.exe --out app/build/packages
```

示例使用 x64 目录，Arm 机器换成对应的实际构建路径。构建只在临时副本上处理文件，生成带 `-dev` 的本地测试包并解包校验。macOS 的可执行代码使用 ad-hoc 签名，安装包本身未签名。脚本不会执行安装、注册服务、访问桌面或自动入网。仅在隔离测试机上安装开发包。

### macOS 14+

- 需要 Xcode 命令行工具。应用内的 `Contents/Frameworks/libdesk_ffi.dylib` 应通过 `@loader_path` 引用同目录的 `libvpx.<主版本>.dylib`。打包时将 agent 复制到 `Contents/Helpers`，改用应用内的同一份库。应用固定安装在 `/Applications/desk-app.app`，不要移动或手动覆盖。
- pkg 安装 `/Library/LaunchDaemons/com.desk.agent.plist` 和 `/Library/LaunchAgents/com.desk.worker.plist`，安装完成时加载系统服务和当前控制台用户的图形任务。其他用户下次登录时加载。
- 仅在准备好向 Apple 提交公证时将 `--development` 改为 `--release`。在构建机钥匙串中预配同一团队的证书和公证凭据。环境变量 `DESK_APPLICATION_IDENTITY`、`DESK_INSTALLER_IDENTITY` 分别填写完整的 `Developer ID Application: 公司名 (团队 ID)` 和 `Developer ID Installer: 公司名 (团队 ID)`，`DESK_NOTARY_PROFILE` 填写已配置的 notarytool 凭据名称。
- 发布流程从内到外重签动态库、框架、agent 和主程序，启用 Hardened Runtime 与时间戳，签署 pkg，再经 notarytool 提交、等待、附加公证票据并校验。升级时保持签名身份、bundle ID 和 agent 路径稳定。

### Windows

- 在原生 Windows 上使用 WiX 5 和同版本 Util 扩展。例如在已装 .NET SDK 的构建机上执行 `dotnet tool install --global wix --version 5.0.2` 和 `wix extension add -g WixToolset.Util.wixext/5.0.2`。请用与该 WiX 工具兼容的 .NET 运行时。WiX 的[目录校验](https://github.com/wixtoolset/wix/blob/v5.0.2/src/wix/WixToolset.Core/ExtensibilityServices/BundleValidator.cs#L145-L162)使用 Windows 盘符，在 Unix 上会报 WIX0389。
- 目录包含 `desk-app.exe`、`desk_ffi.dll`、Flutter 运行库、插件和 data。agent 与 FFI 使用静态 libvpx。部署前检查目标系统具备对应架构的 Microsoft Visual C++ 运行库。支持 x64 和 ARM64，MSI 版本三个字段上限依次为 255、255、65535。
- MSI 将文件安装到 Program Files 下的 Desk 目录，创建开始菜单入口，注册自动启动、故障后重启的 `DeskAgent` 系统服务。服务按入网状态启动 worker。升级时暂停并重新安装服务，卸载时删除服务。
- 入网不用命令行。客户端登录页的[连接设置](../app/README.md#连接设置)里有「本机设备服务」一节，提供「入网」「查看状态」和「退网」。每次操作先经 Windows 管理员确认，随后弹出的窗口列出服务器地址和 CA 证书的 SHA-256，按 `Y` 才执行（只按回车等于取消）。结果和失败原因直接显示在客户端里，不用去翻那个窗口。便携版没有系统服务，不显示这些按钮。
- 新包总是替换已安装的 Desk，同版本的开发包也一样，并排安装留下的多条旧记录会一并清掉。升级前先从托盘退出 Desk。此前同版本的包是并排安装的，Windows Installer 会保留版本号相同的 `desk-app.exe`，于是新的 `app.so` 配着没有注册新插件的旧外壳；装上带本条的包即可修复。
- 发布机在 PATH 准备 Windows SDK 的 `signtool`，在当前用户的个人证书存储中预配企业代码签名证书。将 `DESK_CERT_SHA1` 设为无空格的 40 位证书指纹，`DESK_TIMESTAMP_URL` 设为企业许可的 HTTPS RFC 3161 时间戳地址。`--release` 先对全部 EXE、DLL 使用 SHA-256 签名及验签，生成并解包核对 MSI 后再签署和验证 MSI。

### Linux

- 在对应发行版构建，默认同时产出 deb、rpm。可以指定 `--format deb` 或 `--format rpm`。需要 binutils，deb 需要 dpkg-dev，rpm 需要 rpmbuild、rpm2cpio 和 cpio。构建目录包含 `lib/libdesk_ffi.so` 和 `data/desk.png`。用系统动态库链接 libvpx，构建工具从 ELF 生成相关依赖。跨发行版发布前核对 GTK、libvpx、libsecret、glibc 等运行库的 ABI。DEB 依赖文泉驿微米黑、Noto CJK 或文泉驿正黑中的一种，RPM 依赖 Fontconfig 提供的 `font(:lang=zh-cn)`。Linux 的 `--release` 使用正式文件名，仓库签名由发行渠道处理。
- 包安装 `/usr/bin/desk-agent`、`/usr/lib/desk`、系统和用户单元、应用菜单入口及 hicolor 图标。安装后启动系统服务，用户单元在下次 X11 图形会话启动时生效。升级后重新登录以加载新版 worker。仅支持 logind 管理的 GNOME/KDE X11 会话。确认对话框需要 zenity 或 kdialog。
- 移除包会停用服务和用户单元。已经运行的用户任务随当前图形会话结束。需要清除设备身份时先以管理员权限执行 `desk-agent unenroll`。

## 验证

运行 `python3 -B packaging/test_package.py`，脚本检查模式选择、缺少签名配置时的行为和各平台服务定义。在 macOS 和 Linux 上用临时编译的最小程序构建、解包测试安装包。Linux 测试另需 C 编译器、libvpx 开发包和 desktop-file-utils。Windows 测试需要在 Visual Studio 64 位开发者终端运行，并预装 WiX 和 Util。脚本使用 WiX 解包并按内容哈希核对完整输入。构建和自检均不会执行安装脚本。

对本地可信 DEB 执行 `make test-deb DEB=/path/to/desk.deb` 可在一次性容器内验证安装和卸载、两种入网流程、虚拟桌面登录及重启后的令牌恢复。测试仅在容器里安装临时 CA，见[验收说明](../docs/desktop-acceptance.md)。

在获准的测试机上另外验收以下行为。

1. 全新安装后以管理员身份运行 `desk-agent status`。macOS 使用 `/Applications/desk-app.app/Contents/Helpers/desk-agent`，Windows 使用 `%ProgramFiles%\Desk\desk-agent.exe`。应显示未入网、离线；服务不连接服务器，macOS 不弹出录屏或辅助功能授权。只做主控时无需入网。
2. 登录客户端，核对本机 ID 与后台一致、默认关闭远控且显示在线。审批并授权后开启远控，检查本地确认、系统权限和关闭开关后的会话终止。退出登录应下线。需要独立系统服务时，Windows 在客户端登录页的「连接设置」里点「入网」，macOS 和 Linux 以管理员身份执行 `desk-agent enroll --server https://HOST`，两者都要完成审批。`desk-agent status` 查询该系统服务，不代表登录用户的设备状态。
3. 验证服务崩溃重启、系统重启、版本升级与移除。macOS 额外用两版同一签名身份的已公证安装包验证升级后系统授权仍然有效。开发包无法证明权限保留。
4. 对外分发前核对公司证书、产品许可、第三方许可文本和实际随包分发的 libvpx 等依赖。
