#include "flutter_window.h"

#include <cstdlib>
#include <optional>
#include <string>

#include "flutter/generated_plugin_registrant.h"

namespace {

// Resolves the pidfile that zecnero's Rust tor.rs writes when it spawns the
// arti child. It lives under LOCALAPPDATA to match dirs::data_local_dir() on
// Windows (non-roaming), so we read it directly without linking extra
// shell/known-folder APIs.
std::wstring TorPidFilePath() {
  wchar_t buf[MAX_PATH] = {0};
  DWORD len = GetEnvironmentVariableW(L"LOCALAPPDATA", buf, MAX_PATH);
  if (len == 0 || len >= MAX_PATH) {
    return L"";
  }
  return std::wstring(buf) + L"\\zecnero_wallet\\tor\\arti.pid";
}

DWORD ReadPidFromFile(const std::wstring& path) {
  HANDLE h = CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr,
                         OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
  if (h == INVALID_HANDLE_VALUE) {
    return 0;
  }
  char buf[64] = {0};
  DWORD read = 0;
  if (!ReadFile(h, buf, sizeof(buf) - 1, &read, nullptr)) {
    CloseHandle(h);
    return 0;
  }
  CloseHandle(h);
  return static_cast<DWORD>(strtoul(buf, nullptr, 10));
}

// Kills the wallet's arti child if it is still running. This fires on normal
// window close. A crash/force-kill that skips this handler is covered by
// tor.rs's cleanup_stale() on the next launch.
void KillArtiChild() {
  std::wstring pidfile = TorPidFilePath();
  if (pidfile.empty()) {
    return;
  }
  DWORD pid = ReadPidFromFile(pidfile);
  if (pid == 0) {
    return;
  }
  HANDLE proc = OpenProcess(PROCESS_TERMINATE, FALSE, pid);
  if (proc != nullptr) {
    TerminateProcess(proc, 0);
    CloseHandle(proc);
  }
  DeleteFileW(pidfile.c_str());
}

}  // namespace

FlutterWindow::FlutterWindow(const flutter::DartProject& project)
    : project_(project) {}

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
  SetChildContent(flutter_controller_->view()->GetNativeWindow());

  flutter_controller_->engine()->SetNextFrameCallback([&]() {
    this->Show();
  });

  // Flutter can complete the first frame before the "show window" callback is
  // registered. The following call ensures a frame is pending to ensure the
  // window is shown. It is a no-op if the first frame hasn't completed yet.
  flutter_controller_->ForceRedraw();

  return true;
}

void FlutterWindow::OnDestroy() {
  // Arti is a child process; the wallet owns it. Kill it the moment the window
  // closes so it never outlives the app (the next-launch cleanup covers
  // crashes where this handler is skipped).
  KillArtiChild();

  if (flutter_controller_) {
    flutter_controller_ = nullptr;
  }

  Win32Window::OnDestroy();
}

LRESULT
FlutterWindow::MessageHandler(HWND hwnd, UINT const message,
                              WPARAM const wparam,
                              LPARAM const lparam) noexcept {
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