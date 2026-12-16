// Windows 11 loads this IExplorerCommand in a COM surrogate.
#define UNICODE
#define _UNICODE
#include <windows.h>
#include <shlobj.h>
#include <shlwapi.h>
#include <wrl.h>
#include <memory>
#include <string>

using namespace Microsoft::WRL;
extern "C" IMAGE_DOS_HEADER __ImageBase;

class __declspec(uuid("8dada283-3f26-4d85-a3cb-96e4be3216c1")) VimaCommand final
    : public RuntimeClass<RuntimeClassFlags<ClassicCom>, IExplorerCommand, IObjectWithSite> {
    ComPtr<IUnknown> site;

    HRESULT background(IShellItem** item) {
        if (!site) return E_FAIL;
        ComPtr<IFolderView> view;
        HRESULT hr = IUnknown_QueryService(site.Get(), SID_SFolderView, IID_PPV_ARGS(&view));
        if (FAILED(hr)) return hr;
        ComPtr<IShellFolder> folder;
        hr = view->GetFolder(IID_PPV_ARGS(&folder));
        if (FAILED(hr)) return hr;
        return SHGetItemFromObject(folder.Get(), IID_PPV_ARGS(item));
    }

    static HRESULT sibling(const wchar_t* name, wchar_t (&path)[MAX_PATH]) {
        DWORD len = GetModuleFileNameW(reinterpret_cast<HMODULE>(&__ImageBase), path, MAX_PATH);
        if (!len || len >= MAX_PATH || !PathRemoveFileSpecW(path) || !PathAppendW(path, name))
            return HRESULT_FROM_WIN32(ERROR_BAD_PATHNAME);
        return S_OK;
    }

public:
    IFACEMETHODIMP SetSite(IUnknown* source) override { site = source; return S_OK; }
    IFACEMETHODIMP GetSite(REFIID iid, void** out) override {
        return site ? site->QueryInterface(iid, out) : E_FAIL;
    }
    IFACEMETHODIMP GetTitle(IShellItemArray*, PWSTR* out) override {
        return SHStrDupW(L"Vima で開く", out);
    }
    IFACEMETHODIMP GetIcon(IShellItemArray*, PWSTR* out) override {
        wchar_t path[MAX_PATH];
        HRESULT hr = sibling(L"Vima.ico", path);
        return FAILED(hr) ? hr : SHStrDupW(path, out);
    }
    IFACEMETHODIMP GetToolTip(IShellItemArray*, PWSTR* out) override {
        *out = nullptr;
        return E_NOTIMPL;
    }
    IFACEMETHODIMP GetCanonicalName(GUID* out) override {
        *out = __uuidof(VimaCommand);
        return S_OK;
    }
    IFACEMETHODIMP GetState(IShellItemArray* items, BOOL, EXPCMDSTATE* state) override {
        *state = ECS_ENABLED;
        if (items) {
            SFGAOF attrs = 0;
            if (SUCCEEDED(items->GetAttributes(SIATTRIBFLAGS_AND, SFGAO_FILESYSTEM, &attrs))
                && !(attrs & SFGAO_FILESYSTEM)) *state = ECS_HIDDEN;
        }
        return S_OK;
    }
    IFACEMETHODIMP GetFlags(EXPCMDFLAGS* out) override { *out = ECF_DEFAULT; return S_OK; }
    IFACEMETHODIMP EnumSubCommands(IEnumExplorerCommand** out) override {
        *out = nullptr;
        return E_NOTIMPL;
    }
    IFACEMETHODIMP Invoke(IShellItemArray* items, IBindCtx*) override try {
        DWORD count = 0;
        HRESULT hr = items ? items->GetCount(&count) : S_OK;
        if (FAILED(hr)) return hr;
        std::wstring args = L"--";
        // Background clicks can have no selection. Resolve the active folder via the site.
        for (DWORD i = 0; i == 0 || i < count; ++i) {
            ComPtr<IShellItem> item;
            hr = count ? items->GetItemAt(i, &item) : background(&item);
            if (FAILED(hr)) return hr;
            PWSTR raw = nullptr;
            hr = item->GetDisplayName(SIGDN_FILESYSPATH, &raw);
            if (FAILED(hr)) return hr;
            std::unique_ptr<wchar_t, decltype(&CoTaskMemFree)> path(raw, CoTaskMemFree);
            SFGAOF attrs = 0;
            hr = item->GetAttributes(SFGAO_FOLDER, &attrs);
            if (FAILED(hr)) return hr;
            bool directory = count <= 1 && (attrs & SFGAO_FOLDER);
            if (directory) args = L"--cwd";
            args += L" \"";
            args += raw;
            if (args.back() == L'\\') args += L'.';
            args += L'"';
        }
        wchar_t exe[MAX_PATH];
        hr = sibling(L"..\\bin\\vima.exe", exe);
        if (FAILED(hr)) return hr;
        SHELLEXECUTEINFOW launch{sizeof(launch)};
        launch.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
        launch.lpFile = exe;
        launch.lpParameters = args.c_str();
        launch.nShow = SW_SHOWNORMAL;
        return ShellExecuteExW(&launch) ? S_OK : HRESULT_FROM_WIN32(GetLastError());
    } catch (...) {
        return E_OUTOFMEMORY;
    }
};

CoCreatableClass(VimaCommand);

STDAPI DllGetClassObject(REFCLSID clsid, REFIID iid, void** out) {
    return Module<InProc>::GetModule().GetClassObject(clsid, iid, out);
}
STDAPI DllCanUnloadNow() {
    return Module<InProc>::GetModule().Terminate() ? S_OK : S_FALSE;
}
