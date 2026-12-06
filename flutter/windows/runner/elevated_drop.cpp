#include "elevated_drop.h"

#include <shellapi.h>
#include <windowsx.h>

#include <flutter/method_channel.h>
#include <flutter/standard_method_codec.h>

#include <memory>
#include <string>

namespace {

using Channel = flutter::MethodChannel<flutter::EncodableValue>;

struct DropState {
  WNDPROC previous;
  std::unique_ptr<Channel> drop;
  std::unique_ptr<Channel> trace;
};

constexpr wchar_t kStateProp[] = L"ZhidieElevatedDrop";
constexpr UINT kCopyGlobalData = 0x0049;      // WM_COPYGLOBALDATA, undocumented

bool IsElevated() {
  HANDLE token = nullptr;
  if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) {
    return false;
  }
  TOKEN_ELEVATION elevation{};
  DWORD size = 0;
  const bool ok = GetTokenInformation(token, TokenElevation, &elevation,
                                      sizeof(elevation), &size) != FALSE;
  CloseHandle(token);
  return ok && elevation.TokenIsElevated != 0;
}

std::string Utf8(const std::wstring& wide) {
  if (wide.empty()) {
    return {};
  }
  const int size = WideCharToMultiByte(CP_UTF8, 0, wide.data(),
                                       static_cast<int>(wide.size()), nullptr,
                                       0, nullptr, nullptr);
  if (size <= 0) {
    return {};
  }
  std::string out(size, '\0');
  WideCharToMultiByte(CP_UTF8, 0, wide.data(), static_cast<int>(wide.size()),
                      out.data(), size, nullptr, nullptr);
  return out;
}

// WM_DROPFILES has to be let through the message filter, so any lower
// integrity process can post one. Explorer posts it as the user releases the
// mouse over this window: refuse one that comes at any other time. The upload
// still asks the user to confirm.
bool FromUserDrop(HWND hwnd) {
  LASTINPUTINFO input{sizeof(input)};
  if (!GetLastInputInfo(&input)) {
    return false;
  }
  const LONG since_input = GetMessageTime() - static_cast<LONG>(input.dwTime);
  if (since_input > 500) {
    return false;
  }
  const int button = GetSystemMetrics(SM_SWAPBUTTON) ? VK_RBUTTON : VK_LBUTTON;
  if (GetAsyncKeyState(button) & 0x8000) {
    return false;
  }
  RECT window{};
  const DWORD pos = GetMessagePos();
  const POINT cursor{GET_X_LPARAM(pos), GET_Y_LPARAM(pos)};
  return GetWindowRect(GetAncestor(hwnd, GA_ROOT), &window) &&
         PtInRect(&window, cursor);
}

LRESULT CALLBACK DropProc(HWND hwnd, UINT message, WPARAM wparam,
                          LPARAM lparam) {
  auto* state = static_cast<DropState*>(GetPropW(hwnd, kStateProp));
  if (state == nullptr) {
    return DefWindowProcW(hwnd, message, wparam, lparam);
  }
  if (message == WM_DROPFILES) {
    auto drop = reinterpret_cast<HDROP>(wparam);
    if (!FromUserDrop(hwnd)) {
      DragFinish(drop);
      state->trace->InvokeMethod("refused", nullptr);
      return 0;
    }
    POINT point{};
    DragQueryPoint(drop, &point);
    flutter::EncodableList paths;
    const UINT count = DragQueryFileW(drop, 0xFFFFFFFF, nullptr, 0);
    for (UINT i = 0; i < count; ++i) {
      const UINT length = DragQueryFileW(drop, i, nullptr, 0);
      std::wstring path(length + 1, L'\0');
      DragQueryFileW(drop, i, path.data(), length + 1);
      path.resize(length);
      std::string utf8 = Utf8(path);
      if (!utf8.empty()) {
        paths.push_back(flutter::EncodableValue(std::move(utf8)));
      }
    }
    DragFinish(drop);
    state->trace->InvokeMethod("elevated", nullptr);
    // desktop_drop reports where the drag entered, then the drop, in the
    // view's client coordinates; DragQueryPoint gives the same.
    state->drop->InvokeMethod(
        "entered", std::make_unique<flutter::EncodableValue>(
                       flutter::EncodableList{
                           flutter::EncodableValue(double(point.x)),
                           flutter::EncodableValue(double(point.y))}));
    state->drop->InvokeMethod(
        "performOperation",
        std::make_unique<flutter::EncodableValue>(std::move(paths)));
    return 0;
  }
  const WNDPROC previous = state->previous;
  if (message == WM_NCDESTROY) {
    SetWindowLongPtrW(hwnd, GWLP_WNDPROC, reinterpret_cast<LONG_PTR>(previous));
    RemovePropW(hwnd, kStateProp);
    delete state;
  }
  return CallWindowProcW(previous, hwnd, message, wparam, lparam);
}

}  // namespace

void ZhidieAcceptElevatedDrops(HWND view, flutter::BinaryMessenger* messenger) {
  if (view == nullptr || messenger == nullptr || !IsElevated()) {
    return;
  }
  if (GetPropW(view, kStateProp) != nullptr) {
    return;
  }
  auto* state = new DropState{
      nullptr,
      std::make_unique<Channel>(messenger, "desktop_drop",
                                &flutter::StandardMethodCodec::GetInstance()),
      std::make_unique<Channel>(messenger, "zhidie/drop",
                                &flutter::StandardMethodCodec::GetInstance())};
  if (!SetPropW(view, kStateProp, state)) {
    delete state;
    return;
  }
  state->previous = reinterpret_cast<WNDPROC>(SetWindowLongPtrW(
      view, GWLP_WNDPROC, reinterpret_cast<LONG_PTR>(DropProc)));
  if (state->previous == nullptr) {
    RemovePropW(view, kStateProp);
    delete state;
    return;
  }
  // While an OLE target is registered, Explorer only tries OLE, which UIPI
  // blocks; without one it falls back to WM_DROPFILES.
  RevokeDragDrop(view);
  const UINT messages[] = {WM_DROPFILES, kCopyGlobalData};
  for (UINT message : messages) {
    ChangeWindowMessageFilterEx(view, message, MSGFLT_ALLOW, nullptr);
  }
  DragAcceptFiles(view, TRUE);
}
