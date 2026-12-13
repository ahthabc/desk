#include "flutter_window.h"

#include <flutter/method_channel.h>
#include <flutter/standard_method_codec.h>
#include <optional>

#include "desk_texture.h"
#include "flutter/generated_plugin_registrant.h"
#include "login_startup.h"
#include "tray_menu.h"

FlutterWindow::FlutterWindow(const flutter::DartProject& project, bool login_start)
    : project_(project), login_start_(login_start) {}

FlutterWindow::~FlutterWindow() {}

bool FlutterWindow::OnCreate() {
  if (!Win32Window::OnCreate()) {
    return false;
  }

  RECT frame = GetClientArea();

  // The size here must match the window dimensions to avoid unnecessary surface
  // creation / destruction in the startup path.
  flutter_controller_ = std::make_unique<flutter::FlutterViewController>(
      frame.right - frame.left, frame.bottom - frame.top, project_);
  // Ensure that basic setup of the controller was successful.
  if (!flutter_controller_->engine() || !flutter_controller_->view()) {
    return false;
  }
  RegisterPlugins(flutter_controller_->engine());
  RegisterDeskTextures(flutter_controller_->engine());
  RegisterLoginStartup(flutter_controller_->engine());
  flutter::MethodChannel<> keyboard(flutter_controller_->engine()->messenger(),
                                    "desk/remote_keyboard",
                                    &flutter::StandardMethodCodec::GetInstance());
  keyboard.SetMethodCallHandler([this](const auto& call, auto result) {
    const auto* active = std::get_if<bool>(call.arguments());
    if (call.method_name() != "setActive" || !active) {
      result->NotImplemented();
      return;
    }
    SetRemoteKeyboard(*active);
    result->Success();
  });
  tray_ = std::make_unique<TrayMenu>(GetHandle(), flutter_controller_->engine());
  SetChildContent(flutter_controller_->view()->GetNativeWindow());

  flutter_controller_->engine()->SetNextFrameCallback([this]() {
    if (!login_start_ || !tray_->available()) Show();
  });

  // Flutter can complete the first frame before the "show window" callback is
  // registered. The following call ensures a frame is pending to ensure the
  // window is shown. It is a no-op if the first frame hasn't completed yet.
  flutter_controller_->ForceRedraw();

  return true;
}

void FlutterWindow::SetRemoteKeyboard(bool active) {
  if (remote_keyboard_ == active) return;
  const HWND view = flutter_controller_->view()->GetNativeWindow();
  // The local IME can consume VK_PROCESSKEY before Flutter sees a key.
  // Leave the user's input mode intact and restore this view's own context.
  if (active) {
    previous_ime_ = ImmAssociateContext(view, nullptr);
  } else {
    ImmAssociateContext(view, previous_ime_);
    previous_ime_ = nullptr;
  }
  remote_keyboard_ = active;
}

void FlutterWindow::PrepareRemoteKey(MSG& msg) const {
  if (!remote_keyboard_ || msg.hwnd != flutter_controller_->view()->GetNativeWindow() ||
      msg.hwnd != GetFocus()) return;
  if (msg.message != WM_KEYDOWN && msg.message != WM_KEYUP &&
      msg.message != WM_SYSKEYDOWN && msg.message != WM_SYSKEYUP) return;
  // Some virtual keyboards provide only a virtual key. Preserve real scan
  // codes. Fill a missing one before TranslateMessage also copies it to WM_CHAR.
  if ((msg.lParam & 0xff0000) || msg.wParam == VK_PACKET ||
      msg.wParam == VK_PROCESSKEY) return;
  const UINT scan = MapVirtualKeyW(static_cast<UINT>(msg.wParam), MAPVK_VK_TO_VSC_EX);
  if (scan == 0 || (scan >> 8) == 0xe1) return;
  msg.lParam |= static_cast<LPARAM>(scan & 0xff) << 16;
  if ((scan >> 8) == 0xe0) msg.lParam |= 1 << 24;
}

void FlutterWindow::OnDestroy() {
  SetRemoteKeyboard(false);
  tray_.reset();
  if (flutter_controller_) {
    flutter_controller_ = nullptr;
  }

  Win32Window::OnDestroy();
}

LRESULT
FlutterWindow::MessageHandler(HWND hwnd, UINT const message,
                              WPARAM const wparam,
                              LPARAM const lparam) noexcept {
  // WM_CLOSE must be consumed before Flutter requests application exit.
  if (tray_ && tray_->HandleMessage(message, wparam, lparam)) return 0;

  // Give Flutter, including plugins, an opportunity to handle window messages.
  if (flutter_controller_) {
    std::optional<LRESULT> result =
        flutter_controller_->HandleTopLevelWindowProc(hwnd, message, wparam,
                                                      lparam);
    if (result) {
      return *result;
    }
  }

  switch (message) {
    case WM_FONTCHANGE:
      flutter_controller_->engine()->ReloadSystemFonts();
      break;
  }

  return Win32Window::MessageHandler(hwnd, message, wparam, lparam);
}
