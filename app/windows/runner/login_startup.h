#ifndef RUNNER_LOGIN_STARTUP_H_
#define RUNNER_LOGIN_STARTUP_H_

#include <flutter/flutter_engine.h>

inline constexpr wchar_t kLoginArgument[] = L"--login-startup";

void RegisterLoginStartup(flutter::FlutterEngine* engine);

#endif  // RUNNER_LOGIN_STARTUP_H_
