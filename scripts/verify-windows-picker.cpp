// 只取消当前进程中由测试线程打开且标题匹配的文件选择器。
#include <windows.h>
#include <shobjidl.h>
#include <wrl/client.h>
#include <cstdio>
#include <thread>
#include <string_view>
#include <atomic>

using Microsoft::WRL::ComPtr;
static constexpr wchar_t title[] = L"DBSpoke REL-05 picker control";

static BOOL CALLBACK dismiss(HWND window, LPARAM posted) {
    wchar_t label[80]{};
    DWORD pid = 0;
    GetWindowThreadProcessId(window, &pid);
    if (pid != GetCurrentProcessId() || !IsWindowVisible(window)) return TRUE;
    GetWindowTextW(window, label, 80);
    if (wcscmp(title, label) != 0) return TRUE;
    HWND button = GetDlgItem(window, IDCANCEL);
    if (!button || !IsWindowEnabled(button) || !PostMessageW(button, BM_CLICK, 0, 0)) return TRUE;
    *reinterpret_cast<bool*>(posted) = true;
    return FALSE;
}

static bool show_picker() {
    ComPtr<IFileOpenDialog> picker;
    if (FAILED(CoCreateInstance(CLSID_FileOpenDialog, nullptr, CLSCTX_INPROC_SERVER,
                                IID_PPV_ARGS(&picker)))) return false;
    const COMDLG_FILTERSPEC filter{L"SQL", L"*.sql"};
    if (FAILED(picker->SetFileTypes(1, &filter))) return false;
    if (FAILED(picker->SetTitle(title))) return false;
    const DWORD owner = GetCurrentThreadId();
    std::atomic<bool> done{false};
    bool cancelled = false;
    std::thread watchdog([&] {
        Sleep(400);
        for (int i = 0; i < 100 && !done; ++i) {
            if (!cancelled) EnumThreadWindows(owner, dismiss, reinterpret_cast<LPARAM>(&cancelled));
            Sleep(50);
        }
        if (!done) {
            std::printf("timeout posted=%d\n", int(cancelled));
            std::fflush(stdout);
            ExitProcess(6);
        }
    });
    HRESULT result = picker->Show(nullptr);
    done = true;
    watchdog.join();
    return cancelled && result == HRESULT_FROM_WIN32(ERROR_CANCELLED);
}

static bool run_once() {
    if (FAILED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE))) return false;
    bool ok = show_picker();
    CoUninitialize();
    return ok;
}

static bool sample(const char* mode, int count) {
    DWORD handles = 0;
    if (!GetProcessHandleCount(GetCurrentProcess(), &handles)) return false;
    std::printf("%s count=%d handles=%lu\n", mode, count, handles);
    std::fflush(stdout);
    return true;
}

int main(int argc, char** argv) {
    if (argc != 2) return 2;
    const std::string_view mode(argv[1]);
    if (mode != "fresh" && mode != "reuse" && mode != "reinit") return 2;
    if (mode == "reuse" && FAILED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE))) return 3;
    bool ok = true;
    for (int i = 1; i <= 64 && ok; ++i) {
        std::printf("start %d\n", i);
        std::fflush(stdout);
        if (mode == "reuse") ok = show_picker();
        else if (mode == "reinit") ok = run_once();
        else std::thread([&] { ok = run_once(); }).join();
        if (ok && i % 16 == 0) ok = sample(argv[1], i);
    }
    if (mode == "reuse") CoUninitialize();
    if (!ok) return 4;
    Sleep(30000);
    return sample("idle", 64) ? 0 : 5;
}
