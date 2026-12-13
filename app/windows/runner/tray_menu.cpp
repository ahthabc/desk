#include "tray_menu.h"

#include <flutter/standard_method_codec.h>
#include <strsafe.h>
#include <windowsx.h>

#include "resource.h"

namespace {

constexpr UINT kTrayEvent = WM_APP + 42;
enum Command : UINT { kOpen = 1, kMode, kSettings, kStop, kQuit };

template <typename T>
T Read(const flutter::EncodableMap* map, const char* name) {
  if (map) {
    const auto it = map->find(flutter::EncodableValue(std::string(name)));
    if (it != map->end()) {
      if (auto* value = std::get_if<T>(&it->second)) return *value;
    }
  }
  return {};
}

std::wstring Wide(const std::string& text) {
  if (text.empty()) return {};
  const int size = static_cast<int>(text.size());
  const int count = MultiByteToWideChar(CP_UTF8, 0, text.data(), size, nullptr, 0);
  std::wstring value(count, L'\0');
  MultiByteToWideChar(CP_UTF8, 0, text.data(), size, value.data(), count);
  return value;
}

}  // namespace

TrayMenu::TrayMenu(HWND window, flutter::FlutterEngine* engine)
    : channel_(engine->messenger(), "desk/menu",
               &flutter::StandardMethodCodec::GetInstance()) {
  icon_.cbSize = sizeof(icon_);
  icon_.hWnd = window;
  icon_.uID = IDI_APP_ICON;
  icon_.hIcon = LoadIconW(GetModuleHandleW(nullptr), MAKEINTRESOURCEW(IDI_APP_ICON));
  icon_.uCallbackMessage = kTrayEvent;
  icon_.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
  Update(nullptr);
  channel_.SetMethodCallHandler([this](const auto& call, auto result) {
    if (call.method_name() != "status") {
      result->NotImplemented();
      return;
    }
    Update(std::get_if<flutter::EncodableMap>(call.arguments()));
    result->Success();
  });
}

TrayMenu::~TrayMenu() {
  channel_.SetMethodCallHandler(nullptr);
  Shell_NotifyIconW(NIM_DELETE, &icon_);
}

void TrayMenu::Update(const flutter::EncodableMap* state) {
  const auto visitor = Wide(Read<std::string>(state, "visitor"));
  const bool incoming = !visitor.empty() && !connected_;
  connected_ = !visitor.empty();
  can_change_ = Read<bool>(state, "canChange");
  viewing_ = Read<bool>(state, "viewing");
  mode_ = Wide(Read<std::string>(state, "mode"));
  status_ = !state ? L"Desk · 未登录"
                   : (Read<bool>(state, "online") ? L"Desk · 在线" : L"Desk · 离线");
  if (connected_) status_ = L"正在远程访问本机 · " + visitor;
  const auto tip = mode_.empty() ? status_ : status_ + L" · " + mode_;
  StringCchCopyW(icon_.szTip, ARRAYSIZE(icon_.szTip), tip.c_str());
  RefreshIcon();
  if (registered_ && incoming) {
    NOTIFYICONDATAW notice = icon_;
    notice.uFlags = NIF_INFO;
    notice.dwInfoFlags = NIIF_INFO;
    StringCchCopyW(notice.szInfoTitle, ARRAYSIZE(notice.szInfoTitle), L"Desk");
    StringCchCopyW(notice.szInfo, ARRAYSIZE(notice.szInfo), status_.c_str());
    Shell_NotifyIconW(NIM_MODIFY, &notice);
  }
}

void TrayMenu::RefreshIcon() {
  if (registered_ && Shell_NotifyIconW(NIM_MODIFY, &icon_)) return;
  registered_ = icon_.hIcon && Shell_NotifyIconW(NIM_ADD, &icon_);
  if (registered_) {
    icon_.uVersion = NOTIFYICON_VERSION_4;
    version4_ = Shell_NotifyIconW(NIM_SETVERSION, &icon_) != FALSE;
  } else if (!IsWindowVisible(icon_.hWnd)) {
    // Explorer may be unavailable at login or during a shell restart.
    // Never leave the client hidden without a way to reach it.
    ShowWindow(icon_.hWnd, SW_SHOWNA);
  }
}

void TrayMenu::Restore() {
  ShowWindow(icon_.hWnd, IsIconic(icon_.hWnd) ? SW_RESTORE : SW_SHOW);
  SetForegroundWindow(icon_.hWnd);
}

void TrayMenu::Popup(POINT point) {
  HMENU menu = CreatePopupMenu();
  if (!menu) {
    Restore();
    return;
  }
  // Avoid interpreting a visitor's name as a keyboard mnemonic.
  std::wstring label;
  for (const auto ch : status_) {
    if (ch == L'&') label += L'&';
    label += ch;
  }
  AppendMenuW(menu, MF_GRAYED, 0, label.c_str());
  AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
  AppendMenuW(menu, MF_STRING, kOpen, L"打开主窗口");
  SetMenuDefaultItem(menu, kOpen, FALSE);
  if (!mode_.empty()) {
    const bool edit = can_change_ && !viewing_ && !connected_;
    AppendMenuW(menu, edit ? MF_STRING : MF_GRAYED, kMode,
                (L"远控模式 · " + mode_ + L"…").c_str());
    AppendMenuW(menu, viewing_ ? MF_GRAYED : MF_STRING, kSettings, L"设置…");
  }
  if (connected_) {
    AppendMenuW(menu, can_change_ ? MF_STRING : MF_GRAYED, kStop,
                L"断开并关闭远控");
  }
  AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
  AppendMenuW(menu, MF_STRING, kQuit, L"退出 Desk");

  SetForegroundWindow(icon_.hWnd);
  const int command = TrackPopupMenu(
      menu, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY, point.x, point.y,
      0, icon_.hWnd, nullptr);
  DestroyMenu(menu);
  PostMessageW(icon_.hWnd, WM_NULL, 0, 0);
  switch (command) {
    case kOpen:
      Restore();
      break;
    case kMode:
    case kSettings:
      Restore();
      channel_.InvokeMethod(command == kMode ? "mode" : "settings", nullptr);
      break;
    case kStop:
      channel_.InvokeMethod("stop", nullptr);
      break;
    case kQuit:
      // Flutter sends a second WM_CLOSE after Dart finishes session cleanup.
      // Allow both messages through the normal lifecycle handler.
      quitting_ = PostMessageW(icon_.hWnd, WM_CLOSE, 0, 0) != FALSE;
      break;
  }
}

bool TrayMenu::HandleMessage(UINT message, WPARAM wparam, LPARAM lparam) {
  if (message == WM_CLOSE && !quitting_) {
    RefreshIcon();
    if (!registered_) {
      // With no tray, require an explicit choice before exiting.
      if (MessageBoxW(icon_.hWnd, L"暂时无法使用系统托盘。是否退出 Desk？",
                      L"Desk", MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) == IDYES) {
        quitting_ = true;
        return false;
      }
      ShowWindow(icon_.hWnd, SW_MINIMIZE);
    } else {
      ShowWindow(icon_.hWnd, SW_HIDE);
    }
    return true;
  }
  if (taskbar_created_ && message == taskbar_created_) {
    RefreshIcon();
    return true;
  }
  if (message != kTrayEvent) return false;
  // The legacy shell reports mouse releases instead of select/context events.
  const UINT event = LOWORD(lparam);
  if (event == NIN_SELECT || event == NIN_KEYSELECT ||
      event == NIN_BALLOONUSERCLICK || (!version4_ && event == WM_LBUTTONUP)) {
    Restore();
  } else if (event == WM_CONTEXTMENU || (!version4_ && event == WM_RBUTTONUP)) {
    POINT point = {GET_X_LPARAM(wparam), GET_Y_LPARAM(wparam)};
    if (!version4_ || (point.x == -1 && point.y == -1)) GetCursorPos(&point);
    Popup(point);
  }
  return true;
}
