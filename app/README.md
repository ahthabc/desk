# Desk 桌面主控端

`desk-app` 负责登录、查找授权设备和发起远程会话。只用来主控的电脑无需入网。需要接受远程协助的电脑由管理员另行[安装和入网](../packaging/README.md)，每次连接仍需被控端用户同意。

## 构建

先准备[仓库开发环境](../README.md#开发环境)、Python 3.9+ 和包含 Dart 3.14 的 Flutter SDK。本次使用 Flutter 3.50.1。用 `flutter doctor -v` 检查目标平台工具链，保持 Rust、Flutter 与 libvpx 的目标架构一致。

| 主机 | 其他依赖 | 构建后启动的文件（相对 app/） |
|---|---|---|
| macOS 14+ | Xcode、动态 libvpx | `build/macos/Build/Products/Release/desk-app.app` |
| Linux | Clang、CMake、Ninja、GTK 3、libsecret 和 libvpx 的开发包，运行时推荐启用 Secret Service 和中文字体 | `build/linux/<架构>/release/bundle/desk-app` |
| Windows | Visual Studio C++ 桌面开发工具、Windows SDK、MSVC Rust 工具链和静态 libvpx | `build/windows/<架构>/runner/Release/desk-app.exe` |

在仓库根目录执行以下命令。Windows 可直接运行 `python -B app/tool/build.py`，需要开发安装包时追加 `--package development`。

```sh
make build-client
make package-client
```

第一条命令编译主控、动态库和独立的设备端程序，并把动态库放入应用目录。单独运行 `flutter build` 会缺少 Rust 库。第二条命令包含第一条的工作，另将应用和设备端打包到 `app/build/installers/`，不会安装或注册服务。版本取自 [pubspec.yaml](pubspec.yaml)。打包工具、服务目录、签名与公证步骤见[安装包手册](../packaging/README.md)。

## 连接设备

1. 输入服务器 HTTPS 地址，例如 `https://desk.example.org:8443`，不要填写 API 路径。证书必须受信任，信令服务需支持 TLS 1.3。按服务器要求首次扫描二维码或手工绑定验证器，再输入动态验证码。
2. 在“我的设备”中按名称、系统或 ID 搜索，也可只看在线设备。列表每 10 秒刷新。没有目标设备时，先核对当前登录的服务器和账号，再让管理员检查设备审批及授权。
3. 点击在线设备旁的“连接”，等待对方确认。远程画面在同一窗口内打开。工具栏显示直连或中继、QUIC 往返时延和解码帧率，支持切换原始大小或适应窗口。仅查看权限下不会转发键鼠。桌面暂停期间隐藏画面并停止发送输入。
4. 点击“断开”返回设备列表。切换服务器前从设置退出登录。系统凭据库中保存服务器、用户名和刷新令牌，密码与访问令牌不落盘。若无法保存或清除凭据，请留意界面警告，检查系统凭据库是否可用。

## 联调与维护

- 在 macOS 或 Linux 仓库根目录执行 `make test-client`。它会检查构建和打包脚本、运行 Flutter 静态分析与测试，再用临时控制面、合成桌面和真实 VP9、QUIC 验证直连、中继、只读权限和审计。测试不安装软件，不操作宿主桌面。平台专属安装包测试只在对应系统运行。设置 `DESK_CLIENT_TEST_LIBRARY` 为从本地可信安装包解出的动态库绝对路径，即可用相同测试复验该库。
- [C 接口](../core/crates/ffi/desk_ffi.h) 与 [Dart 绑定](lib/native_session.dart) 手工同步。Rust 持有临时私钥与会话。Dart 根据公钥和可选的原会话编号申请票据，只将当前请求对应的授权材料交还 Rust。关闭时先请求正常断开，再释放句柄和原生纹理。
- 应用通过 `desk/texture` 平台通道管理纹理。原生 runner 使用 `desk_frame_copy` 取得最新 BGRA 帧，Windows 和 Linux 执行通道转换。Dart 只处理状态与纹理编号。[测试探针](tool/probe.dart) 单独读取合成帧来验证接口。
- Linux、Windows 共用的像素处理测试可在仓库根目录用 `c++ -std=c++17 app/native/rgba_frame_test.cc -o /tmp/desk-rgba-test && /tmp/desk-rgba-test` 运行。本次 Linux ARM64 分步构建和虚拟显示器测试见[构建记录](tool/linux-cross-notes.md)。完整安装、锁屏、权限保留和性能验收见[桌面验收](../docs/desktop-acceptance.md)。
