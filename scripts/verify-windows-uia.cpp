// Windows SDK 可选检查。仅读取工作台测试进程的系统辅助说明。
#define UNICODE
#define _UNICODE
#include <windows.h>
#include <initguid.h>
#include <uiautomation.h>
#include <wrl/client.h>

#include <cstdio>
#include <map>
#include <string>

using Microsoft::WRL::ComPtr;

struct TestWindow {
    DWORD pid;
    HWND handle = nullptr;
};

static BOOL CALLBACK findWindow(HWND handle, LPARAM data) {
    auto &test = *reinterpret_cast<TestWindow *>(data);
    DWORD pid = 0;
    GetWindowThreadProcessId(handle, &pid);
    if (pid == test.pid && IsWindowVisible(handle)) {
        wchar_t name[64] = {};
        GetClassNameW(handle, name, 64);
        if (wcscmp(name, L"Tauri Window") == 0) {
            test.handle = handle;
            return FALSE;
        }
    }
    return TRUE;
}

static void check(HRESULT result) {
    if (FAILED(result)) throw result;
}

static std::wstring text(IUIAutomationElement *item, PROPERTYID property) {
    VARIANT value{};
    check(item->GetCurrentPropertyValue(property, &value));
    std::wstring result = value.vt == VT_BSTR && value.bstrVal ? value.bstrVal : L"";
    VariantClear(&value);
    return result;
}

static bool verify(TestWindow test, const std::wstring &mode) {
    EnumWindows(findWindow, reinterpret_cast<LPARAM>(&test));
    if (!test.handle) return false;
    ComPtr<IUIAutomation> automation;
    check(CoCreateInstance(CLSID_CUIAutomation, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&automation)));
    ComPtr<IUIAutomationElement> window;
    check(automation->ElementFromHandle(test.handle, &window));
    int owner = 0;
    check(window->get_CurrentProcessId(&owner));
    if (static_cast<DWORD>(owner) != test.pid) return false;

    std::map<std::wstring, std::wstring> expected;
    ComPtr<IUIAutomationCondition> condition;
    VARIANT value{};
    if (mode == L"fields") {
        expected = {{L"id", L"INTEGER"}, {L"note", L"TEXT"},
                    {L"phone", L"TEXT · 高风险"}, {L"staff_no", L"TEXT · 高风险"}};
        value.vt = VT_I4;
        value.lVal = UIA_CheckBoxControlTypeId;
        check(automation->CreatePropertyCondition(UIA_ControlTypePropertyId, value, &condition));
    } else {
        expected = {{L"查询结果表格", L"已加载 " + mode + L" 行，显示 4 列"}};
        value.vt = VT_BSTR;
        value.bstrVal = SysAllocString(expected.begin()->first.c_str());
        HRESULT result = automation->CreatePropertyCondition(UIA_NamePropertyId, value, &condition);
        VariantClear(&value);
        check(result);
    }

    // DOM 完成后系统辅助功能树仍可能在更新。只重读说明，不重发页面操作。
    for (int attempt = 0; attempt < 20; ++attempt) {
        if (attempt) Sleep(100);
        ComPtr<IUIAutomationElementArray> items;
        check(window->FindAll(TreeScope_Descendants, condition.Get(), &items));
        int count = 0;
        check(items->get_Length(&count));
        std::map<std::wstring, std::wstring> actual;
        for (int i = 0; i < count; ++i) {
            ComPtr<IUIAutomationElement> item;
            check(items->GetElement(i, &item));
            auto name = text(item.Get(), UIA_NamePropertyId);
            if (expected.count(name) && !actual.emplace(name, text(item.Get(), UIA_FullDescriptionPropertyId)).second)
                return false;
        }
        if (actual == expected) return true;
    }
    return false;
}

int wmain(int argc, wchar_t **argv) {
    if (argc != 3) return 1;
    wchar_t *end = nullptr;
    DWORD pid = wcstoul(argv[1], &end, 10);
    std::wstring mode = argv[2];
    if (!pid || *end || (mode != L"fields" && mode != L"50" && mode != L"5000")) return 1;
    if (FAILED(CoInitializeEx(nullptr, COINIT_MULTITHREADED))) return 1;
    bool ok = false;
    try {
        ok = verify({pid}, mode);
    } catch (HRESULT result) {
        std::fprintf(stderr, "UI Automation HRESULT 0x%08lx\n", static_cast<unsigned long>(result));
    }
    CoUninitialize();
    if (!ok) std::fprintf(stderr, "测试窗口或 FullDescription 不符合预期\n");
    return ok ? 0 : 2;
}
