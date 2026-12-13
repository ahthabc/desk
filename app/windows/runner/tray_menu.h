#ifndef RUNNER_TRAY_MENU_H_
#define RUNNER_TRAY_MENU_H_

#include <flutter/encodable_value.h>
#include <flutter/flutter_engine.h>
#include <flutter/method_channel.h>
#include <windows.h>
#include <shellapi.h>

#include <string>

// Owned by the Flutter window and removed before the engine is destroyed.
class TrayMenu {
 public:
  TrayMenu(HWND window, flutter::FlutterEngine* engine);
  ~TrayMenu();

  bool available() const { return registered_; }
  bool HandleMessage(UINT message, WPARAM wparam, LPARAM lparam);

 private:
  void Update(const flutter::EncodableMap* state);
  void RefreshIcon();
  void Restore();
  void Popup(POINT point);

  flutter::MethodChannel<> channel_;
  NOTIFYICONDATAW icon_{};
  const UINT taskbar_created_ = RegisterWindowMessageW(L"TaskbarCreated");
  bool registered_ = false;
  bool version4_ = false;
  bool quitting_ = false;
  bool can_change_ = false;
  bool viewing_ = false;
  bool connected_ = false;
  std::wstring status_;
  std::wstring mode_;
};

#endif  // RUNNER_TRAY_MENU_H_
