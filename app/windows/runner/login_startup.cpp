#include "login_startup.h"

#include <flutter/method_channel.h>
#include <flutter/standard_method_codec.h>
#include <windows.h>
#include <shlobj.h>
#include <wrl/client.h>

#include <string>

namespace {

using Microsoft::WRL::ComPtr;

// The user's visible Startup folder is the sole source of truth. Never
// replace another application's shortcut or change Startup Apps policy.
const char* LoginItem(const std::string& method) {
  wchar_t exe[MAX_PATH] = {};
  const DWORD length = GetModuleFileNameW(nullptr, exe, MAX_PATH);
  if (!length || length >= MAX_PATH) return nullptr;
  PWSTR folder = nullptr;
  const DWORD flags = method == "enable" ? KF_FLAG_CREATE : KF_FLAG_DONT_VERIFY;
  const HRESULT hr = SHGetKnownFolderPath(FOLDERID_Startup, flags, nullptr, &folder);
  std::wstring path = folder ? folder : L"";
  CoTaskMemFree(folder);
  if (FAILED(hr) || path.empty()) return nullptr;
  path += L"\\Desk.lnk";

  const DWORD attrs = GetFileAttributesW(path.c_str());
  const bool exists = attrs != INVALID_FILE_ATTRIBUTES;
  if (!exists) {
    const DWORD error = GetLastError();
    if (error != ERROR_FILE_NOT_FOUND && error != ERROR_PATH_NOT_FOUND) {
      return nullptr;
    }
    if (method != "enable") return "disabled";
  } else if (attrs & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)) {
    return "conflict";
  }

  // wWinMain initializes COM on the platform thread.
  ComPtr<IShellLinkW> shortcut;
  ComPtr<IPersistFile> file;
  if (FAILED(CoCreateInstance(CLSID_ShellLink, nullptr, CLSCTX_INPROC_SERVER,
                              IID_PPV_ARGS(shortcut.GetAddressOf()))) ||
      FAILED(shortcut.As(&file))) {
    return nullptr;
  }
  if (exists) {
    wchar_t target[MAX_PATH] = {};
    wchar_t arguments[MAX_PATH] = {};
    if (FAILED(file->Load(path.c_str(), STGM_READ)) ||
        shortcut->GetPath(target, MAX_PATH, nullptr, SLGP_RAWPATH) != S_OK ||
        _wcsicmp(target, exe) != 0 ||
        FAILED(shortcut->GetArguments(arguments, MAX_PATH)) ||
        // Only manage Desk's original shortcut or the tray-aware version.
        (arguments[0] && wcscmp(arguments, kLoginArgument) != 0)) {
      return "conflict";
    }
    if (method == "disable") {
      return DeleteFileW(path.c_str()) ? "disabled" : nullptr;
    }
    return "enabled";
  }

  const std::wstring executable(exe);
  const auto directory = executable.substr(0, executable.find_last_of(L'\\'));
  if (FAILED(shortcut->SetPath(exe)) ||
      FAILED(shortcut->SetArguments(kLoginArgument)) ||
      FAILED(shortcut->SetWorkingDirectory(directory.c_str())) ||
      FAILED(shortcut->SetShowCmd(SW_SHOWNORMAL))) {
    return nullptr;
  }
  // Reserve the name exclusively before asking the shell to save the link.
  HANDLE created = CreateFileW(path.c_str(), GENERIC_WRITE, 0, nullptr,
                               CREATE_NEW, FILE_ATTRIBUTE_NORMAL, nullptr);
  if (created == INVALID_HANDLE_VALUE) return nullptr;
  CloseHandle(created);
  if (FAILED(file->Save(path.c_str(), TRUE))) {
    DeleteFileW(path.c_str());
    return nullptr;
  }
  return "enabled";
}

}  // namespace

void RegisterLoginStartup(flutter::FlutterEngine* engine) {
  flutter::MethodChannel<> channel(engine->messenger(), "desk/login-startup",
                                   &flutter::StandardMethodCodec::GetInstance());
  channel.SetMethodCallHandler([](const auto& call, auto result) {
    const auto& method = call.method_name();
    if (method != "status" && method != "enable" && method != "disable") {
      result->NotImplemented();
      return;
    }
    const auto* status = LoginItem(method);
    if (status) {
      result->Success(flutter::EncodableValue(std::string(status)));
    } else {
      result->Error("loginItem", "Could not access the Desk startup shortcut");
    }
  });
}
