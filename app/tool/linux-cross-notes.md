# Linux ARM64 构建与验证记录

## 常规构建

在安装了 Flutter、Rust、libvpx 开发包、Clang、CMake、Ninja、pkg-config、
GTK 3 和 libsecret 开发包的 ARM64 Linux 桌面上，从仓库根目录执行
`python3 app/tool/build.py`。脚本构建 Rust 组件和 Flutter release，并把
控制端库、图标和许可证放入 `app/build/linux/arm64/release/bundle/`。

## macOS 上的分步构建

这次验证使用 Apple Silicon 主机和 Debian 12 ARM64 临时容器。主机负责
Flutter 资源和 Dart 前端，容器负责 Linux AOT 编译与原生链接。整个过程使用
临时 SDK 和应用副本。未在宿主系统安装服务，也未运行被控端。

1. 使用 Flutter 3.50.1 和 Dart 3.14.0。从 SDK 的 `bin/cache/engine.stamp`
   取得引擎版本，本次为 `4d35714800b9266b6693a58e1225ecd7e9e45ed7`。
   下载同版官方引擎包
   `https://storage.googleapis.com/flutter_infra_release/flutter/<版本>/linux-arm64-release/linux-arm64-flutter-gtk.zip`，
   解压到临时 SDK 的 `bin/cache/artifacts/engine/linux-arm64-release/`。
   同版引擎的通用 ICU 数据放在 `linux-arm64/icudtl.dat`。
2. 容器内保留原始 Linux `gen_snapshot`。临时 SDK 中用同名脚本转交调用。
   将输入的 `app.dill` 复制到容器的相同绝对路径，在容器中运行原始程序并透传
   全部参数，最后将 `--elf=` 指定的结果复制回主机。检查
   `gen_snapshot --version` 中的目标为 `linux_arm64`。
3. 在临时应用副本中执行以下命令，使用锁文件中的依赖和当前 Dart 源码。

   ```sh
   flutter pub get --offline
   flutter --no-version-check assemble --output=build \
     -dTargetPlatform=linux-arm64 -dBuildMode=release \
     -dTrackWidgetCreation=false -dTargetFile=lib/main.dart \
     -dTreeShakeIcons=true -dDartObfuscation=false \
     release_bundle_linux-arm64_assets
   ```

4. 将 `linux/`、`native/`、`build/flutter_assets/`、`build/lib/` 和
   `build/native_assets/` 复制到容器的 `/app/`，保留软链接，排除 macOS
   的 `._*` 文件。将 `linux/flutter/ephemeral/.plugin_symlinks/` 指向容器内
   同版本的 pub 依赖，设置 `ephemeral/generated_config.cmake` 中的
   `PROJECT_DIR` 为 `/app`。仅在容器的临时副本中，把
   `linux/flutter/CMakeLists.txt` 的 Flutter tool backend 段替换成
   `add_custom_target(flutter_assemble DEPENDS ${FLUTTER_LIBRARY} ${FLUTTER_LIBRARY_HEADERS})`，
   因为上一步已执行相同的 assemble 目标。
5. 使用 Clang 14、CMake 3.25、GTK 3.24.38、glibc 2.36 和 libsecret 0.20.5
   构建可执行文件和插件。可选 JNI 插件没有找到 JVM，当前客户端不依赖 JVM。

   ```sh
   cd /app
   out=/app/build/linux/arm64/release
   CC=clang-14 CXX=clang++-14 cmake -S linux -B "$out" -GNinja \
     -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$out/bundle"
   cmake --build "$out" --target install
   tar -C "$out" -cf linux-flutter-bundle.tar bundle
   ```

   此 tar 只含 Flutter 产物。安装包还需加入同架构的 `lib/libdesk_ffi.so`、
   图标和许可证，并提供该库依赖的 libvpx。

## 验证

- 对 `desk-app` 和 `lib/*.so` 使用 `file` 确认均为 AArch64 ELF，
  使用 `ldd` 检查动态依赖，使用 `readelf -d desk-app` 确认
  `RUNPATH` 为 `$ORIGIN/lib`，且 `libgcc_s.so.1` 排在 Flutter 引擎之前。
  Flutter 3.50.1 的 ARM64 GTK 引擎导出了自己的 `_Unwind_*` 符号。
  预先链接系统异常处理库可以让存储插件捕获钥匙串不可用时的 C++ 异常。
- 在容器内的 1280×720 Xvfb 显示器上以 `LIBGL_ALWAYS_SOFTWARE=1`、
  `GDK_BACKEND=x11` 和独立的 `dbus-run-session` 启动应用。验证中文登录页
  正常绘制。由于测试会话没有 Secret Service，页面提示无法读取系统凭据。
  此验证未连接真实服务器，也未验证实际凭据持久化。
- 从仓库根目录执行以下独立测试，检查颜色通道、连续变更分辨率、4K 帧、
  空帧和越界尺寸。

  ```sh
  clang++ -std=c++14 -Wall -Werror -O2 -fsanitize=address,undefined \
    app/native/rgba_frame_test.cc -o /tmp/desk-rgba-test
  /tmp/desk-rgba-test
  ```
- 另外用临时 Flutter 测试入口和模拟 `desk_frame_copy` 动态库验证外部纹理。
  在同一虚拟显示器上依次创建 16 个纹理，传入超过 32 位的句柄，首帧返回空，
  后续从 640×180 切到 320×180。最终显示的四个色块按左上、右上、左下、
  右下分别为红、蓝、黄、青。重复注销和迟到的 `mark` 均未引起崩溃。
  刻意在控件移除前注销纹理时，引擎曾记录找不到旧纹理的警告。
  Linux 引擎通过借用的指针读取纹理，缓冲区会保留到下一次纹理读取或引擎关闭。
  测试入口和模拟库未放入交付包。
