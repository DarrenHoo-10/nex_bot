#ifndef NOMINMAX
#define NOMINMAX
#endif
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif

#include <windows.h>
#include <unknwn.h>
#include <inspectable.h>
#include <restrictederrorinfo.h>
#include <hstring.h>

#include <d3d11.h>
#include <d3d11_4.h>
#include <dxgi1_2.h>
#include <dwmapi.h>
#include <wtsapi32.h>
#include <wincodec.h>
#include <bcrypt.h>
#include <wincrypt.h>
#include <tlhelp32.h>
#include <io.h>
#include <fcntl.h>

#include <windows.graphics.capture.interop.h>
#include <windows.graphics.directx.direct3d11.interop.h>

#ifdef GetObject
#undef GetObject
#endif
#ifdef GetCurrentTime
#undef GetCurrentTime
#endif

#include <winrt/base.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Foundation.Collections.h>
#include <winrt/Windows.Foundation.Metadata.h>
#include <winrt/Windows.Graphics.h>
#include <winrt/Windows.Graphics.Capture.h>
#include <winrt/Windows.Graphics.DirectX.h>
#include <winrt/Windows.Graphics.DirectX.Direct3D11.h>
#include <winrt/Windows.Data.Json.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <cerrno>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <iostream>
#include <limits>
#include <memory>
#include <mutex>
#include <optional>
#include <set>
#include <string>
#include <string_view>
#include <thread>
#include <type_traits>
#include <utility>
#include <vector>

namespace {

namespace wdj = winrt::Windows::Data::Json;
namespace wf = winrt::Windows::Foundation;
namespace wfm = winrt::Windows::Foundation::Metadata;
namespace wg = winrt::Windows::Graphics;
namespace wgc = winrt::Windows::Graphics::Capture;
namespace wgdx = winrt::Windows::Graphics::DirectX;
namespace wgd3d = winrt::Windows::Graphics::DirectX::Direct3D11;

constexpr int kProtocolVersion = 1;
constexpr std::string_view kHelperVersion = "0.1.0";

constexpr size_t kMaxLineBytes = 1024u * 1024u;
constexpr size_t kReadChunkBytes = 64u * 1024u;
constexpr uint64_t kMaxSafeIntU64 = 9007199254740991ULL;
constexpr double kMaxSafeIntDouble = 9007199254740991.0;
constexpr size_t kMaxPreviousHashBytes = 128u;
constexpr uint64_t kMaxJpegBytes = 1500000ULL;
constexpr uint32_t kMaxTextureEdge = 16384u;
constexpr size_t kHashPrefixBytes = 12u;
constexpr size_t kMaxAncestorHops = 64u;

constexpr uint32_t kDefaultMaxDimension = 960u;
constexpr uint32_t kMinMaxDimension = 320u;
constexpr uint32_t kMaxMaxDimension = 1600u;
constexpr double kDefaultQuality = 0.55;
constexpr double kMinQuality = 0.3;
constexpr double kMaxQuality = 0.9;

constexpr DWORD kInitialFrameTimeoutMs = 2500u;
constexpr DWORD kWarmFrameWaitMs = 16u;
constexpr int64_t kIdleSessionReleaseMs = 35000LL;

template <typename Fn>
class ScopeExit {
public:
    explicit ScopeExit(Fn&& fn) noexcept : fn_(std::move(fn)) {}
    ~ScopeExit() noexcept {
        if (active_) {
            fn_();
        }
    }
    ScopeExit(ScopeExit const&) = delete;
    ScopeExit& operator=(ScopeExit const&) = delete;
    ScopeExit(ScopeExit&& other) noexcept : fn_(std::move(other.fn_)), active_(std::exchange(other.active_, false)) {}
    ScopeExit& operator=(ScopeExit&&) = delete;

    void release() noexcept { active_ = false; }

private:
    Fn fn_;
    bool active_{ true };
};

template <typename Fn>
ScopeExit<std::decay_t<Fn>> makeScopeExit(Fn&& fn) noexcept {
    return ScopeExit<std::decay_t<Fn>>(std::forward<Fn>(fn));
}

class HandleGuard {
public:
    explicit HandleGuard(HANDLE handle = nullptr) noexcept : handle_(handle) {}
    ~HandleGuard() noexcept { reset(); }
    HandleGuard(HandleGuard const&) = delete;
    HandleGuard& operator=(HandleGuard const&) = delete;

    HANDLE get() const noexcept { return handle_; }
    explicit operator bool() const noexcept { return handle_ != nullptr && handle_ != INVALID_HANDLE_VALUE; }

    void reset(HANDLE next = nullptr) noexcept {
        if (handle_ != nullptr && handle_ != INVALID_HANDLE_VALUE) {
            CloseHandle(handle_);
        }
        handle_ = next;
    }

private:
    HANDLE handle_;
};

class ApartmentGuard {
public:
    ApartmentGuard() {
        winrt::init_apartment(winrt::apartment_type::multi_threaded);
    }
    ~ApartmentGuard() noexcept {
        winrt::uninit_apartment();
    }
    ApartmentGuard(ApartmentGuard const&) = delete;
    ApartmentGuard& operator=(ApartmentGuard const&) = delete;
};

void wipeString(std::string& value) noexcept {
    if (!value.empty()) {
        SecureZeroMemory(value.data(), value.size());
    }
}

void wipeBytes(void* data, size_t size) noexcept {
    if (data != nullptr && size > 0) {
        SecureZeroMemory(data, size);
    }
}

void appendJsonString(std::string& out, std::string_view text) {
    static constexpr char kHex[] = "0123456789abcdef";
    out.push_back('"');
    for (unsigned char ch : text) {
        switch (ch) {
            case '"': out.append("\\\""); break;
            case '\\': out.append("\\\\"); break;
            case '\b': out.append("\\b"); break;
            case '\f': out.append("\\f"); break;
            case '\n': out.append("\\n"); break;
            case '\r': out.append("\\r"); break;
            case '\t': out.append("\\t"); break;
            default:
                if (ch < 0x20u) {
                    out.append("\\u00");
                    out.push_back(kHex[(ch >> 4u) & 0x0Fu]);
                    out.push_back(kHex[ch & 0x0Fu]);
                } else {
                    out.push_back(static_cast<char>(ch));
                }
                break;
        }
    }
    out.push_back('"');
}

void appendIdPrefix(std::string& out, std::optional<uint64_t> id) {
    out.append("{\"id\":");
    if (id.has_value()) {
        out.append(std::to_string(*id));
    } else {
        out.append("null");
    }
}

std::string buildErrorLine(std::optional<uint64_t> id, std::string_view code, std::string_view message) {
    std::string out;
    out.reserve(96u + code.size() + message.size());
    appendIdPrefix(out, id);
    out.append(",\"error\":{\"code\":");
    appendJsonString(out, code);
    out.append(",\"message\":");
    appendJsonString(out, message);
    out.append("}}\n");
    return out;
}

std::string buildPingLine(uint64_t id, bool captureSupported) {
    std::string out;
    out.reserve(256u);
    appendIdPrefix(out, id);
    out.append(",\"result\":{\"protocol_version\":");
    out.append(std::to_string(kProtocolVersion));
    out.append(",\"version\":");
    appendJsonString(out, kHelperVersion);
    out.append(",\"pid\":");
    out.append(std::to_string(static_cast<uint64_t>(GetCurrentProcessId())));
    out.append(",\"platform\":\"windows\",\"backend\":\"wgc\",\"capabilities\":");
    if (captureSupported) {
        out.append("[\"frame/capture\",\"release\",\"cancel\",\"shutdown\"]");
    } else {
        out.append("[\"release\",\"cancel\",\"shutdown\"]");
    }
    out.append("}}\n");
    return out;
}

std::string buildReleaseLine(uint64_t id, bool invalidated) {
    std::string out;
    out.reserve(96u);
    appendIdPrefix(out, id);
    out.append(",\"result\":{\"released\":true,\"invalidated\":");
    out.append(invalidated ? "true" : "false");
    out.append("}}\n");
    return out;
}

std::string buildCancelLine(uint64_t id, bool cancelled) {
    std::string out;
    out.reserve(64u);
    appendIdPrefix(out, id);
    out.append(",\"result\":{\"cancelled\":");
    out.append(cancelled ? "true" : "false");
    out.append("}}\n");
    return out;
}

std::string buildShutdownLine(uint64_t id) {
    std::string out;
    out.reserve(48u);
    appendIdPrefix(out, id);
    out.append(",\"result\":{\"ok\":true}}\n");
    return out;
}

bool utf8ToHstring(std::string_view input, winrt::hstring& out) {
    if (input.empty()) {
        out = {};
        return true;
    }
    if (input.find('\0') != std::string_view::npos) {
        return false;
    }
    if (input.size() > static_cast<size_t>((std::numeric_limits<int>::max)())) {
        return false;
    }
    const int needed = MultiByteToWideChar(
        CP_UTF8,
        MB_ERR_INVALID_CHARS,
        input.data(),
        static_cast<int>(input.size()),
        nullptr,
        0);
    if (needed <= 0) {
        return false;
    }
    std::wstring wide(static_cast<size_t>(needed), L'\0');
    const int written = MultiByteToWideChar(
        CP_UTF8,
        MB_ERR_INVALID_CHARS,
        input.data(),
        static_cast<int>(input.size()),
        wide.data(),
        needed);
    if (written != needed) {
        return false;
    }
    out = winrt::hstring(wide.data(), static_cast<uint32_t>(written));
    return true;
}

bool wideToUtf8(std::wstring_view input, std::string& out) {
    if (input.empty()) {
        out.clear();
        return true;
    }
    if (input.size() > static_cast<size_t>((std::numeric_limits<int>::max)())) {
        return false;
    }
    const int needed = WideCharToMultiByte(
        CP_UTF8,
        WC_ERR_INVALID_CHARS,
        input.data(),
        static_cast<int>(input.size()),
        nullptr,
        0,
        nullptr,
        nullptr);
    if (needed <= 0) {
        return false;
    }
    out.resize(static_cast<size_t>(needed));
    const int written = WideCharToMultiByte(
        CP_UTF8,
        WC_ERR_INVALID_CHARS,
        input.data(),
        static_cast<int>(input.size()),
        out.data(),
        needed,
        nullptr,
        nullptr);
    if (written != needed) {
        out.clear();
        return false;
    }
    return true;
}

bool tryGetSafeInt(wdj::IJsonValue const& value, int64_t& out) {
    if (!value || value.ValueType() != wdj::JsonValueType::Number) {
        return false;
    }
    const double num = value.GetNumber();
    if (!std::isfinite(num) || num < -kMaxSafeIntDouble || num > kMaxSafeIntDouble || std::trunc(num) != num) {
        return false;
    }
    out = static_cast<int64_t>(num);
    return true;
}

bool tryGetSafeNonNegativeInt(wdj::IJsonValue const& value, uint64_t& out) {
    int64_t signedVal = 0;
    if (!tryGetSafeInt(value, signedVal) || signedVal < 0) {
        return false;
    }
    out = static_cast<uint64_t>(signedVal);
    return true;
}

bool tryGetSafePositiveInt(wdj::IJsonValue const& value, uint64_t& out) {
    uint64_t val = 0;
    if (!tryGetSafeNonNegativeInt(value, val) || val == 0) {
        return false;
    }
    out = val;
    return true;
}

std::wstring toLowerAscii(std::wstring_view text) {
    std::wstring lower;
    lower.reserve(text.size());
    for (wchar_t ch : text) {
        if (ch >= L'A' && ch <= L'Z') {
            lower.push_back(static_cast<wchar_t>(ch - L'A' + L'a'));
        } else {
            lower.push_back(ch);
        }
    }
    return lower;
}

template <size_t N>
bool isInWideArray(std::wstring_view value, std::array<std::wstring_view, N> const& list) noexcept {
    for (std::wstring_view item : list) {
        if (value == item) {
            return true;
        }
    }
    return false;
}

template <size_t N>
bool isInWideArrayCaseInsensitive(wchar_t const* value, std::array<wchar_t const*, N> const& list) noexcept {
    for (wchar_t const* item : list) {
        if (_wcsicmp(value, item) == 0) {
            return true;
        }
    }
    return false;
}

wdj::IJsonValue tryGetNamed(wdj::JsonObject const& obj, wchar_t const* key) {
    if (!obj || !obj.HasKey(key)) {
        return nullptr;
    }
    return obj.Lookup(key);
}

bool checkSessionUnlocked() noexcept {
    LPWSTR stateBuf = nullptr;
    DWORD stateBytes = 0;
    if (!WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSConnectState,
            &stateBuf,
            &stateBytes)) {
        return false;
    }
    auto freeState = makeScopeExit([&]() noexcept {
        if (stateBuf != nullptr) {
            WTSFreeMemory(stateBuf);
        }
    });
    if (stateBuf == nullptr || stateBytes < sizeof(WTS_CONNECTSTATE_CLASS)) {
        return false;
    }
    const auto connectState = *reinterpret_cast<WTS_CONNECTSTATE_CLASS const*>(stateBuf);
    if (connectState != WTSActive) {
        return false;
    }

    LPWSTR infoBuf = nullptr;
    DWORD infoBytes = 0;
    if (!WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &infoBuf,
            &infoBytes)) {
        return false;
    }
    auto freeInfo = makeScopeExit([&]() noexcept {
        if (infoBuf != nullptr) {
            WTSFreeMemory(infoBuf);
        }
    });
    if (infoBuf == nullptr || infoBytes < sizeof(WTSINFOEXW)) {
        return false;
    }
    const auto* info = reinterpret_cast<WTSINFOEXW const*>(infoBuf);
    if (info->Level != 1u) {
        return false;
    }
    if (static_cast<DWORD>(info->Data.WTSInfoExLevel1.SessionFlags) != WTS_SESSIONSTATE_UNLOCK) {
        return false;
    }

    HDESK desktop = OpenInputDesktop(0, FALSE, DESKTOP_READOBJECTS);
    if (desktop == nullptr) {
        return false;
    }
    auto closeDesk = makeScopeExit([&]() noexcept {
        CloseDesktop(desktop);
    });
    std::array<wchar_t, 256> desktopName{};
    DWORD needed = 0;
    if (!GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            desktopName.data(),
            static_cast<DWORD>((desktopName.size() - 1u) * sizeof(wchar_t)),
            &needed) ||
        needed == 0) {
        return false;
    }
    desktopName.back() = L'\0';
    return _wcsicmp(desktopName.data(), L"Default") == 0;
}

enum class AncestryCheckResult {
    NotAncestor,
    IsAncestor,
    Failed,
};

AncestryCheckResult checkIsSelfOrAncestor(DWORD myPid, DWORD targetPid) {
    if (targetPid == myPid) {
        return AncestryCheckResult::IsAncestor;
    }
    HandleGuard snapshot(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0));
    if (!snapshot) {
        return AncestryCheckResult::Failed;
    }
    std::vector<std::pair<DWORD, DWORD>> parentLinks;
    parentLinks.reserve(256u);
    PROCESSENTRY32W entry{};
    entry.dwSize = sizeof(entry);
    if (!Process32FirstW(snapshot.get(), &entry)) {
        return AncestryCheckResult::Failed;
    }
    do {
        parentLinks.emplace_back(entry.th32ProcessID, entry.th32ParentProcessID);
    } while (Process32NextW(snapshot.get(), &entry));

    std::set<DWORD> visited;
    DWORD current = myPid;
    for (size_t hop = 0; hop < kMaxAncestorHops; ++hop) {
        if (!visited.insert(current).second) {
            break;
        }
        bool found = false;
        DWORD parent = 0;
        for (auto const& link : parentLinks) {
            if (link.first == current) {
                parent = link.second;
                found = true;
                break;
            }
        }
        if (!found || parent == 0 || parent == current) {
            break;
        }
        if (parent == targetPid) {
            return AncestryCheckResult::IsAncestor;
        }
        current = parent;
    }
    return AncestryCheckResult::NotAncestor;
}

struct TargetIdentity {
    HWND hwnd{ nullptr };
    DWORD pid{ 0 };
    DWORD sessionId{ 0 };
    uint64_t creationTime{ 0 };
    RECT bounds{};

    bool sameOwner(TargetIdentity const& other) const noexcept {
        return hwnd == other.hwnd &&
               pid == other.pid &&
               sessionId == other.sessionId &&
               creationTime == other.creationTime;
    }
};

bool queryProcessImagePath(HANDLE process, std::wstring& outPath, DWORD& outError) {
    outError = ERROR_SUCCESS;
    size_t capacity = 1024u;
    while (capacity <= 32768u) {
        outPath.assign(capacity, L'\0');
        DWORD length = static_cast<DWORD>(outPath.size());
        if (QueryFullProcessImageNameW(process, 0, outPath.data(), &length)) {
            outPath.resize(length);
            return true;
        }
        const DWORD lastErr = GetLastError();
        if (lastErr != ERROR_INSUFFICIENT_BUFFER) {
            outError = lastErr;
            outPath.clear();
            return false;
        }
        capacity *= 2u;
    }
    outError = ERROR_INSUFFICIENT_BUFFER;
    outPath.clear();
    return false;
}

bool validateTargetWindow(
    DWORD reqPid,
    HWND hwnd,
    TargetIdentity& outIdentity,
    std::string_view& errorCode,
    std::string_view& errorMessage) {
    auto fail = [&](std::string_view code, std::string_view msg) noexcept {
        errorCode = code;
        errorMessage = msg;
        return false;
    };

    if (hwnd == nullptr || hwnd == GetDesktopWindow() || hwnd == GetShellWindow() || !IsWindow(hwnd)) {
        return fail("window_not_found", "window does not exist");
    }
    if (GetAncestor(hwnd, GA_ROOT) != hwnd) {
        return fail("window_not_found", "window is not a top-level window");
    }

    DWORD actualPid = 0;
    GetWindowThreadProcessId(hwnd, &actualPid);
    if (actualPid == 0) {
        return fail("window_not_found", "window no longer exists");
    }
    if (actualPid != reqPid) {
        return fail("window_owner_pid_mismatch", "window does not belong to requested pid");
    }

    const DWORD myPid = GetCurrentProcessId();
    const AncestryCheckResult ancestry = checkIsSelfOrAncestor(myPid, actualPid);
    if (ancestry == AncestryCheckResult::IsAncestor) {
        return fail("self_target", "cannot capture helper or ancestor process");
    }
    if (ancestry == AncestryCheckResult::Failed) {
        return fail("permission_denied", "unable to inspect process ancestry");
    }

    DWORD mySession = 0;
    DWORD targetSession = 0;
    if (!ProcessIdToSessionId(myPid, &mySession) || !ProcessIdToSessionId(actualPid, &targetSession)) {
        return fail("window_owner_pid_mismatch", "unable to verify window session");
    }
    if (mySession != targetSession) {
        return fail("window_owner_pid_mismatch", "window belongs to a different session");
    }

    HandleGuard process(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, actualPid));
    if (!process) {
        const DWORD openErr = GetLastError();
        if (openErr == ERROR_ACCESS_DENIED) {
            return fail("permission_denied", "cannot inspect target process");
        }
        return fail("window_not_found", "target process no longer exists");
    }

    DWORD exitCode = 0;
    if (!GetExitCodeProcess(process.get(), &exitCode) || exitCode != STILL_ACTIVE) {
        return fail("window_not_found", "target process is no longer active");
    }

    FILETIME createFt{};
    FILETIME exitFt{};
    FILETIME kernelFt{};
    FILETIME userFt{};
    if (!GetProcessTimes(process.get(), &createFt, &exitFt, &kernelFt, &userFt)) {
        return fail("permission_denied", "unable to verify target process identity");
    }
    const uint64_t createTime64 =
        (static_cast<uint64_t>(createFt.dwHighDateTime) << 32u) |
        static_cast<uint64_t>(createFt.dwLowDateTime);

    std::wstring imagePath;
    DWORD imageErr = ERROR_SUCCESS;
    if (!queryProcessImagePath(process.get(), imagePath, imageErr)) {
        if (imageErr == ERROR_ACCESS_DENIED) {
            return fail("permission_denied", "unable to query target process image");
        }
        return fail("window_not_found", "unable to query target process image");
    }
    const size_t slashPos = imagePath.find_last_of(L"\\/");
    const std::wstring_view rawBasename =
        slashPos == std::wstring::npos ? std::wstring_view(imagePath) : std::wstring_view(imagePath).substr(slashPos + 1u);
    const std::wstring basename = toLowerAscii(rawBasename);
    if (basename.empty()) {
        return fail("permission_denied", "target process image is unavailable");
    }

    static constexpr std::array<std::wstring_view, 4> kSelfImages = {
        L"nex-computer-preview.exe",
        L"nexbot.exe",
        L"nexbot client.exe",
        L"openmausbot.exe",
    };
    if (isInWideArray(basename, kSelfImages)) {
        return fail("self_target", "cannot capture excluded application");
    }

    static constexpr std::array<std::wstring_view, 7> kProtectedImages = {
        L"lockapp.exe",
        L"logonui.exe",
        L"consent.exe",
        L"credentialuibroker.exe",
        L"winlogon.exe",
        L"csrss.exe",
        L"dwm.exe",
    };
    if (isInWideArray(basename, kProtectedImages)) {
        return fail("permission_denied", "cannot capture protected system process");
    }

    std::array<wchar_t, 256> className{};
    const int classLen = GetClassNameW(hwnd, className.data(), static_cast<int>(className.size()));
    if (classLen <= 0) {
        return fail("window_not_found", "unable to query window class");
    }
    className.back() = L'\0';

    static constexpr std::array<wchar_t const*, 8> kShellClasses = {
        L"Progman",
        L"WorkerW",
        L"Shell_TrayWnd",
        L"Shell_SecondaryTrayWnd",
        L"NotifyIconOverflowWindow",
        L"MultitaskingViewFrame",
        L"TaskListThumbnailWnd",
        L"DV2ControlHost",
    };
    if (isInWideArrayCaseInsensitive(className.data(), kShellClasses)) {
        return fail("permission_denied", "cannot capture shell window");
    }

    if (_wcsicmp(className.data(), L"Windows.UI.Core.CoreWindow") == 0) {
        static constexpr std::array<std::wstring_view, 5> kProtectedCoreHosts = {
            L"searchhost.exe",
            L"startmenuexperiencehost.exe",
            L"shellexperiencehost.exe",
            L"lockapp.exe",
            L"screenclippinghost.exe",
        };
        if (isInWideArray(basename, kProtectedCoreHosts)) {
            return fail("permission_denied", "cannot capture protected shell window");
        }
    }

    DWORD affinity = 0;
    SetLastError(0);
    const BOOL affinityOk = GetWindowDisplayAffinity(hwnd, &affinity);
    const DWORD affinityErr = GetLastError();
    if (affinityOk != FALSE) {
        if (affinity != WDA_NONE) {
            return fail("permission_denied", "window display affinity restricts capture");
        }
    } else if (affinityErr == ERROR_ACCESS_DENIED) {
        return fail("permission_denied", "unable to verify window display affinity");
    } else if (affinityErr == ERROR_INVALID_WINDOW_HANDLE) {
        return fail("window_not_found", "window does not exist");
    } else {
        SetLastError(0);
        const LONG_PTR exStyle = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        const DWORD styleErr = GetLastError();
        if (exStyle == 0 && styleErr == ERROR_INVALID_WINDOW_HANDLE) {
            return fail("window_not_found", "window does not exist");
        }
        BOOL dwmEnabled = FALSE;
        const HRESULT dwmHr = DwmIsCompositionEnabled(&dwmEnabled);
        if ((affinityErr == ERROR_INVALID_PARAMETER ||
             affinityErr == ERROR_NOT_SUPPORTED ||
             affinityErr == ERROR_SUCCESS) &&
            (exStyle != 0 || styleErr == ERROR_SUCCESS) &&
            (exStyle & static_cast<LONG_PTR>(WS_EX_LAYERED)) == 0 &&
            SUCCEEDED(dwmHr) &&
            dwmEnabled != FALSE &&
            IsWindow(hwnd) != FALSE) {
            // GetWindowDisplayAffinity is only guaranteed for layered windows when DWM composition is enabled.
            // Ordinary non-layered Win32 windows may fail with these codes; WGC still enforces OS
            // display-affinity protection, and we never fall back to desktop capture.
        } else {
            // Unknown GetWindowDisplayAffinity failures fail closed.
            return fail("capture_failed", "unable to verify window display affinity");
        }
    }

    if (IsIconic(hwnd)) {
        return fail("window_not_visible", "window is minimized");
    }
    if (!IsWindowVisible(hwnd)) {
        return fail("window_not_visible", "window is not visible");
    }

    DWORD cloaked = 0;
    if (FAILED(DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &cloaked, sizeof(cloaked))) || cloaked != 0) {
        return fail("window_not_visible", "window is cloaked or hidden");
    }

    RECT bounds{};
    if (FAILED(DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &bounds, sizeof(bounds)))) {
        if (!GetWindowRect(hwnd, &bounds)) {
            return fail("window_not_visible", "window bounds are unavailable");
        }
    }
    if (bounds.right <= bounds.left || bounds.bottom <= bounds.top) {
        return fail("window_not_visible", "window has empty bounds");
    }

    DWORD verifyPid = 0;
    GetWindowThreadProcessId(hwnd, &verifyPid);
    if (verifyPid != actualPid) {
        return fail("window_owner_pid_mismatch", "window owner changed");
    }

    outIdentity.hwnd = hwnd;
    outIdentity.pid = actualPid;
    outIdentity.sessionId = targetSession;
    outIdentity.creationTime = createTime64;
    outIdentity.bounds = bounds;
    return true;
}

enum class FastWindowCheck {
    Ok,
    Gone,
    NotVisible,
};

FastWindowCheck fastCheckWindowStillValid(TargetIdentity const& identity) noexcept {
    if (identity.hwnd == nullptr || IsWindow(identity.hwnd) == FALSE) {
        return FastWindowCheck::Gone;
    }
    DWORD pidNow = 0;
    GetWindowThreadProcessId(identity.hwnd, &pidNow);
    if (pidNow != identity.pid) {
        return FastWindowCheck::Gone;
    }
    if (IsIconic(identity.hwnd) != FALSE || IsWindowVisible(identity.hwnd) == FALSE) {
        return FastWindowCheck::NotVisible;
    }
    DWORD cloaked = 0;
    if (FAILED(DwmGetWindowAttribute(identity.hwnd, DWMWA_CLOAKED, &cloaked, sizeof(cloaked))) || cloaked != 0u) {
        return FastWindowCheck::NotVisible;
    }
    return FastWindowCheck::Ok;
}

struct SessionSignals {
    std::atomic<bool> closed{ false };
    HANDLE frameEvent{ nullptr };

    SessionSignals() noexcept : frameEvent(CreateEventW(nullptr, FALSE, FALSE, nullptr)) {}
    ~SessionSignals() noexcept {
        if (frameEvent != nullptr) {
            CloseHandle(frameEvent);
        }
    }
    SessionSignals(SessionSignals const&) = delete;
    SessionSignals& operator=(SessionSignals const&) = delete;

    void signalFrame() const noexcept {
        if (frameEvent != nullptr) {
            SetEvent(frameEvent);
        }
    }

    void signalClosed() noexcept {
        closed.store(true, std::memory_order_release);
        if (frameEvent != nullptr) {
            SetEvent(frameEvent);
        }
    }
};

struct CaptureSessionState {
    bool hasIdentity{ false };
    TargetIdentity identity{};
    std::optional<uint64_t> generation{};
    wgc::GraphicsCaptureItem item{ nullptr };
    wgc::GraphicsCaptureItem::Closed_revoker closedRevoker{};
    wgc::Direct3D11CaptureFramePool framePool{ nullptr };
    wgc::Direct3D11CaptureFramePool::FrameArrived_revoker frameArrivedRevoker{};
    wgc::GraphicsCaptureSession session{ nullptr };
    wg::SizeInt32 poolSize{};
    std::shared_ptr<SessionSignals> signals{};
    winrt::com_ptr<ID3D11Texture2D> stagingTexture{};
    uint32_t stagingWidth{ 0 };
    uint32_t stagingHeight{ 0 };
    bool hasLatestTexture{ false };

    ~CaptureSessionState() noexcept { reset(); }

    bool matches(TargetIdentity const& other, std::optional<uint64_t> reqGeneration) const noexcept {
        return hasIdentity &&
               identity.sameOwner(other) &&
               generation == reqGeneration &&
               static_cast<bool>(item) &&
               static_cast<bool>(framePool) &&
               static_cast<bool>(session) &&
               static_cast<bool>(signals);
    }

    void reset() noexcept {
        frameArrivedRevoker.revoke();
        closedRevoker.revoke();
        if (session) {
            try {
                session.Close();
            } catch (...) {
            }
            session = nullptr;
        }
        if (framePool) {
            try {
                framePool.Close();
            } catch (...) {
            }
            framePool = nullptr;
        }
        item = nullptr;
        stagingTexture = nullptr;
        stagingWidth = 0;
        stagingHeight = 0;
        hasLatestTexture = false;
        poolSize = {};
        hasIdentity = false;
        identity = {};
        generation.reset();
        signals.reset();
    }
};

struct CaptureRequest {
    uint64_t id{ 0 };
    DWORD pid{ 0 };
    HWND hwnd{ nullptr };
    uint32_t maxDimension{ kDefaultMaxDimension };
    double quality{ kDefaultQuality };
    std::string previousHash{};
    std::optional<uint64_t> generation{};
};

struct CaptureResponse {
    std::string line{};
    bool containsImageData{ false };
    bool isFrameResult{ false };
    TargetIdentity verifiedIdentity{};
    std::shared_ptr<SessionSignals> sessionSignals{};
};

enum class BackendState : int {
    Unknown = 0,
    Unsupported = 1,
    Ready = 2,
};

bool isDeviceLost(HRESULT hr) noexcept {
    return hr == DXGI_ERROR_DEVICE_REMOVED ||
           hr == DXGI_ERROR_DEVICE_RESET ||
           hr == DXGI_ERROR_DRIVER_INTERNAL_ERROR;
}

class CaptureEngine {
public:
    ~CaptureEngine() noexcept {
        resetAll();
    }

    bool hasActiveSession() const noexcept {
        return sessionState_.hasIdentity ||
               static_cast<bool>(sessionState_.session) ||
               static_cast<bool>(sessionState_.framePool) ||
               static_cast<bool>(sessionState_.item) ||
               static_cast<bool>(sessionState_.stagingTexture);
    }

    bool isCurrentGenerationInvalidated() const noexcept {
        return currentGenerationInvalidated_;
    }

    bool matchesBoundIdentity(std::optional<uint64_t> generation, TargetIdentity const& identity) const noexcept {
        if (generation.has_value()) {
            return boundGeneration_.has_value() &&
                   *boundGeneration_ == *generation &&
                   boundIdentity_.has_value() &&
                   boundIdentity_->sameOwner(identity);
        }
        return sessionState_.hasIdentity && sessionState_.identity.sameOwner(identity);
    }

    // Returns true when `generation` was permanently invalidated due to missing window or owner mismatch,
    // including on the very first validation before `boundIdentity_` has been established.
    bool onValidationFailure(std::optional<uint64_t> generation, std::string_view errCode) noexcept {
        bool invalidated = false;
        if ((isCurrentGeneration(generation) || isBoundToGeneration(generation)) &&
            (errCode == "window_not_found" || errCode == "window_owner_pid_mismatch" || errCode == "window_gone")) {
            invalidateCurrentGeneration();
            invalidated = true;
        }
        resetSession();
        return invalidated;
    }

    void invalidateForCapture(std::optional<uint64_t> generation) noexcept {
        if (isCurrentGeneration(generation) ||
            isBoundToGeneration(generation) ||
            (sessionState_.hasIdentity && isCurrentGeneration(sessionState_.generation))) {
            invalidateCurrentGeneration();
        }
        resetSession();
    }

    void resetSession() noexcept {
        if (sessionState_.hasIdentity &&
            sessionState_.signals &&
            sessionState_.signals->closed.load(std::memory_order_acquire) &&
            isCurrentGeneration(sessionState_.generation)) {
            invalidateCurrentGeneration();
        }
        releaseStagingTexture();
        sessionState_.reset();
        hasCompletedCapture_ = false;
        lastCompletedGeneration_.reset();
    }

    void resetBackend(std::atomic<BackendState>& sharedState) noexcept {
        resetSession();
        winrtDevice_ = nullptr;
        d3dContext_ = nullptr;
        d3dDevice_ = nullptr;
        sharedState.store(BackendState::Unknown, std::memory_order_release);
    }

    bool ensureBackend(std::atomic<BackendState>& sharedState) noexcept {
        try {
            if (!wgc::GraphicsCaptureSession::IsSupported()) {
                resetBackend(sharedState);
                sharedState.store(BackendState::Unsupported, std::memory_order_release);
                return false;
            }
            if (d3dDevice_ && FAILED(d3dDevice_->GetDeviceRemovedReason())) {
                resetBackend(sharedState);
            }
            if (!d3dDevice_) {
                static constexpr std::array<D3D_FEATURE_LEVEL, 4> kFeatureLevels = {
                    D3D_FEATURE_LEVEL_11_1,
                    D3D_FEATURE_LEVEL_11_0,
                    D3D_FEATURE_LEVEL_10_1,
                    D3D_FEATURE_LEVEL_10_0,
                };
                const UINT flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
                HRESULT hr = D3D11CreateDevice(
                    nullptr,
                    D3D_DRIVER_TYPE_HARDWARE,
                    nullptr,
                    flags,
                    kFeatureLevels.data(),
                    static_cast<UINT>(kFeatureLevels.size()),
                    D3D11_SDK_VERSION,
                    d3dDevice_.put(),
                    nullptr,
                    d3dContext_.put());
                if (FAILED(hr)) {
                    d3dDevice_ = nullptr;
                    d3dContext_ = nullptr;
                    hr = D3D11CreateDevice(
                        nullptr,
                        D3D_DRIVER_TYPE_WARP,
                        nullptr,
                        flags,
                        kFeatureLevels.data(),
                        static_cast<UINT>(kFeatureLevels.size()),
                        D3D11_SDK_VERSION,
                        d3dDevice_.put(),
                        nullptr,
                        d3dContext_.put());
                }
                if (FAILED(hr) || !d3dDevice_ || !d3dContext_) {
                    resetBackend(sharedState);
                    sharedState.store(BackendState::Unsupported, std::memory_order_release);
                    return false;
                }
                if (auto multithread = d3dDevice_.try_as<ID3D11Multithread>()) {
                    multithread->SetMultithreadProtected(TRUE);
                }
                auto dxgiDevice = d3dDevice_.try_as<IDXGIDevice>();
                if (!dxgiDevice) {
                    resetBackend(sharedState);
                    sharedState.store(BackendState::Unsupported, std::memory_order_release);
                    return false;
                }
                winrt::com_ptr<::IInspectable> inspectable;
                hr = CreateDirect3D11DeviceFromDXGIDevice(dxgiDevice.get(), inspectable.put());
                if (FAILED(hr) || !inspectable) {
                    resetBackend(sharedState);
                    sharedState.store(BackendState::Unsupported, std::memory_order_release);
                    return false;
                }
                winrtDevice_ = inspectable.as<wgd3d::IDirect3DDevice>();
            }
            if (!wicFactory_) {
                const HRESULT hr = CoCreateInstance(
                    CLSID_WICImagingFactory,
                    nullptr,
                    CLSCTX_INPROC_SERVER,
                    __uuidof(IWICImagingFactory),
                    wicFactory_.put_void());
                if (FAILED(hr) || !wicFactory_) {
                    resetBackend(sharedState);
                    sharedState.store(BackendState::Unsupported, std::memory_order_release);
                    return false;
                }
            }
            sharedState.store(BackendState::Ready, std::memory_order_release);
            return true;
        } catch (...) {
            resetBackend(sharedState);
            sharedState.store(BackendState::Unsupported, std::memory_order_release);
            return false;
        }
    }

    CaptureResponse capture(
        CaptureRequest const& req,
        std::atomic<bool> const& cancelled,
        HANDLE cancelEvent,
        std::atomic<BackendState>& sharedState) {
        auto makeErr = [&](std::string_view code, std::string_view message) -> CaptureResponse {
            CaptureResponse errResp;
            errResp.line = buildErrorLine(req.id, code, message);
            return errResp;
        };
        auto isCancelled = [&]() noexcept -> bool {
            return cancelled.load(std::memory_order_acquire);
        };

        try {
            if (isCancelled()) {
                resetSession();
                return makeErr("user_aborted", "capture cancelled");
            }

            if (sessionState_.hasIdentity &&
                sessionState_.signals &&
                sessionState_.signals->closed.load(std::memory_order_acquire) &&
                isCurrentGeneration(sessionState_.generation)) {
                invalidateCurrentGeneration();
                resetSession();
            }

            bool generationAdvanced = false;
            if (req.generation.has_value()) {
                const uint64_t gen = *req.generation;
                if (highestGeneration_.has_value() && gen < *highestGeneration_) {
                    if (sessionState_.hasIdentity && sessionState_.generation == req.generation) {
                        resetSession();
                    }
                    return makeErr("window_gone", "preview target generation invalidated");
                }
                if (highestGeneration_.has_value() && gen == *highestGeneration_) {
                    if (currentGenerationInvalidated_) {
                        if (sessionState_.hasIdentity && sessionState_.generation == req.generation) {
                            resetSession();
                        }
                        return makeErr("window_gone", "preview target generation invalidated");
                    }
                } else {
                    highestGeneration_ = gen;
                    currentGenerationInvalidated_ = false;
                    boundGeneration_.reset();
                    boundIdentity_.reset();
                    resetSession();
                    generationAdvanced = true;
                }
            }

            const bool hadUngeneratedSession =
                !req.generation.has_value() &&
                sessionState_.hasIdentity &&
                !sessionState_.generation.has_value();
            const TargetIdentity prevUngeneratedIdentity =
                hadUngeneratedSession ? sessionState_.identity : TargetIdentity{};
            const bool ungeneratedSessionClosed =
                hadUngeneratedSession &&
                sessionState_.signals &&
                sessionState_.signals->closed.load(std::memory_order_acquire);

            const bool generationChanged =
                generationAdvanced ||
                (hasCompletedCapture_ && req.generation != lastCompletedGeneration_) ||
                (sessionState_.hasIdentity && sessionState_.generation != req.generation);
            const bool canDedup = hasCompletedCapture_ && !generationChanged;
            if (generationChanged) {
                resetSession();
            }

            if (!checkSessionUnlocked()) {
                resetSession();
                return makeErr("screen_locked", "the Windows session is locked");
            }

            if (ungeneratedSessionClosed) {
                resetSession();
                return makeErr("window_gone", "window closed during capture");
            }

            TargetIdentity preIdentity{};
            std::string_view errCode;
            std::string_view errMsg;
            if (!validateTargetWindow(req.pid, req.hwnd, preIdentity, errCode, errMsg)) {
                const bool invalidated = onValidationFailure(req.generation, errCode);
                return makeErr(invalidated ? "window_gone" : errCode, errMsg);
            }

            if (req.generation.has_value()) {
                if (!boundIdentity_.has_value()) {
                    boundGeneration_ = req.generation;
                    boundIdentity_ = preIdentity;
                } else if (!boundIdentity_->sameOwner(preIdentity)) {
                    invalidateCurrentGeneration();
                    resetSession();
                    return makeErr("window_gone", "window identity changed for preview generation");
                }
            } else if (hadUngeneratedSession && !prevUngeneratedIdentity.sameOwner(preIdentity)) {
                resetSession();
                return makeErr("window_gone", "window identity changed");
            }

            if (isCancelled()) {
                resetSession();
                return makeErr("user_aborted", "capture cancelled");
            }

            const auto preBackendSignals = sessionState_.hasIdentity ? sessionState_.signals : nullptr;
            if (!ensureBackend(sharedState)) {
                return makeErr("capture_failed", "Windows Graphics Capture backend is unavailable");
            }

            if ((isCurrentGeneration(req.generation) && currentGenerationInvalidated_) ||
                (preBackendSignals && preBackendSignals->closed.load(std::memory_order_acquire)) ||
                (sessionState_.hasIdentity &&
                 sessionState_.signals &&
                 sessionState_.signals->closed.load(std::memory_order_acquire))) {
                invalidateForCapture(req.generation);
                return makeErr("window_gone", "window closed during capture");
            }

            const bool sameSession = sessionState_.matches(preIdentity, req.generation);
            if (!sameSession) {
                if (!startSession(preIdentity, req.generation, errCode, errMsg)) {
                    const bool invalidated = onValidationFailure(req.generation, errCode);
                    return makeErr(invalidated ? "window_gone" : errCode, errMsg);
                }
            }

            auto drainLatestFrame = [&]() -> wgc::Direct3D11CaptureFrame {
                wgc::Direct3D11CaptureFrame latest{ nullptr };
                for (;;) {
                    wgc::Direct3D11CaptureFrame next = sessionState_.framePool.TryGetNextFrame();
                    if (!next) {
                        break;
                    }
                    if (latest) {
                        try {
                            latest.Close();
                        } catch (...) {
                        }
                    }
                    latest = std::move(next);
                }
                return latest;
            };

            const DWORD waitBudgetMs = sessionState_.hasLatestTexture ? kWarmFrameWaitMs : kInitialFrameTimeoutMs;
            const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(waitBudgetMs);
            wgc::Direct3D11CaptureFrame latest = drainLatestFrame();
            auto closeLatest = makeScopeExit([&]() noexcept {
                if (latest) {
                    try {
                        latest.Close();
                    } catch (...) {
                    }
                    latest = nullptr;
                }
            });

            while (!latest) {
                if (isCancelled()) {
                    resetSession();
                    return makeErr("user_aborted", "capture cancelled");
                }
                if (sessionState_.signals->closed.load(std::memory_order_acquire)) {
                    invalidateForCapture(req.generation);
                    return makeErr("window_gone", "window closed during capture");
                }
                const auto now = std::chrono::steady_clock::now();
                if (now >= deadline) {
                    break;
                }
                const auto remaining = std::chrono::duration_cast<std::chrono::milliseconds>(deadline - now).count();
                const DWORD waitMs = static_cast<DWORD>(std::clamp<int64_t>(remaining, 1, waitBudgetMs));
                HANDLE handles[2] = { sessionState_.signals->frameEvent, cancelEvent };
                const DWORD waitResult = WaitForMultipleObjects(2u, handles, FALSE, waitMs);
                if (waitResult == WAIT_OBJECT_0 + 1u) {
                    resetSession();
                    return makeErr("user_aborted", "capture cancelled");
                }
                if (waitResult == WAIT_TIMEOUT) {
                    latest = drainLatestFrame();
                    break;
                }
                if (waitResult != WAIT_OBJECT_0) {
                    resetSession();
                    return makeErr("capture_failed", "failed waiting for capture frame");
                }
                latest = drainLatestFrame();
            }

            if (latest) {
                const wg::SizeInt32 contentSize = latest.ContentSize();
                if (contentSize.Width <= 0 || contentSize.Height <= 0) {
                    latest.Close();
                    latest = nullptr;
                    resetSession();
                    return makeErr("window_not_visible", "captured frame is empty");
                }
                auto access = latest.Surface().as<::Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess>();
                winrt::com_ptr<ID3D11Texture2D> surfaceTexture;
                HRESULT hr = access->GetInterface(winrt::guid_of<ID3D11Texture2D>(), surfaceTexture.put_void());
                if (FAILED(hr) || !surfaceTexture) {
                    if (isDeviceLost(hr)) {
                        resetBackend(sharedState);
                    } else {
                        resetSession();
                    }
                    return makeErr("capture_failed", "failed to access capture surface");
                }

                D3D11_TEXTURE2D_DESC texDesc{};
                surfaceTexture->GetDesc(&texDesc);
                if (texDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM) {
                    resetSession();
                    return makeErr("capture_failed", "unexpected capture pixel format");
                }

                const uint32_t copyW = (std::min<uint32_t>)(texDesc.Width, static_cast<uint32_t>(contentSize.Width));
                const uint32_t copyH = (std::min<uint32_t>)(texDesc.Height, static_cast<uint32_t>(contentSize.Height));
                if (copyW == 0 || copyH == 0) {
                    resetSession();
                    return makeErr("window_not_visible", "captured surface is empty");
                }

                const bool resized =
                    contentSize.Width != sessionState_.poolSize.Width ||
                    contentSize.Height != sessionState_.poolSize.Height;
                if (resized) {
                    releaseStagingTexture();
                }

                hr = ensureStagingTexture(copyW, copyH);
                if (FAILED(hr)) {
                    if (isDeviceLost(hr)) {
                        resetBackend(sharedState);
                    } else {
                        resetSession();
                    }
                    return makeErr("capture_failed", "failed to allocate staging texture");
                }

                D3D11_BOX box{};
                box.left = 0;
                box.top = 0;
                box.front = 0;
                box.right = copyW;
                box.bottom = copyH;
                box.back = 1;
                d3dContext_->CopySubresourceRegion(
                    sessionState_.stagingTexture.get(),
                    0,
                    0,
                    0,
                    0,
                    surfaceTexture.get(),
                    0,
                    &box);
                sessionState_.hasLatestTexture = true;

                surfaceTexture = nullptr;
                access = nullptr;
                latest.Close();
                latest = nullptr;

                if (resized) {
                    sessionState_.framePool.Recreate(
                        winrtDevice_,
                        wgdx::DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        contentSize);
                    sessionState_.poolSize = contentSize;
                }
            }

            if (isCancelled()) {
                resetSession();
                return makeErr("user_aborted", "capture cancelled");
            }
            if (!sessionState_.signals || sessionState_.signals->closed.load(std::memory_order_acquire)) {
                invalidateForCapture(req.generation);
                return makeErr("window_gone", "window closed during capture");
            }
            if (!sessionState_.hasLatestTexture ||
                !sessionState_.stagingTexture ||
                sessionState_.stagingWidth == 0 ||
                sessionState_.stagingHeight == 0) {
                resetSession();
                return makeErr("timeout", "timed out waiting for window frame");
            }

            if (!checkSessionUnlocked()) {
                resetSession();
                return makeErr("screen_locked", "the Windows session is locked");
            }

            TargetIdentity postIdentity{};
            if (!validateTargetWindow(req.pid, req.hwnd, postIdentity, errCode, errMsg)) {
                const bool invalidated = onValidationFailure(req.generation, errCode);
                return makeErr(invalidated ? "window_gone" : errCode, errMsg);
            }
            if (!preIdentity.sameOwner(postIdentity)) {
                invalidateForCapture(req.generation);
                return makeErr("window_gone", "window identity changed during capture");
            }
            if (sessionState_.signals->closed.load(std::memory_order_acquire)) {
                invalidateForCapture(req.generation);
                return makeErr("window_gone", "window closed during capture");
            }
            if (isCancelled()) {
                resetSession();
                return makeErr("user_aborted", "capture cancelled");
            }

            const uint32_t srcW = sessionState_.stagingWidth;
            const uint32_t srcH = sessionState_.stagingHeight;
            uint32_t outW = srcW;
            uint32_t outH = srcH;
            const uint32_t longest = (std::max)(srcW, srcH);
            if (longest > req.maxDimension) {
                const double scale = static_cast<double>(req.maxDimension) / static_cast<double>(longest);
                outW = std::clamp<uint32_t>(
                    static_cast<uint32_t>(std::llround(static_cast<double>(srcW) * scale)),
                    1u,
                    req.maxDimension);
                outH = std::clamp<uint32_t>(
                    static_cast<uint32_t>(std::llround(static_cast<double>(srcH) * scale)),
                    1u,
                    req.maxDimension);
            }

            D3D11_MAPPED_SUBRESOURCE mapped{};
            HRESULT mapHr = d3dContext_->Map(sessionState_.stagingTexture.get(), 0, D3D11_MAP_READ, 0, &mapped);
            if (FAILED(mapHr) || mapped.pData == nullptr) {
                if (isDeviceLost(mapHr)) {
                    resetBackend(sharedState);
                } else {
                    resetSession();
                }
                return makeErr("capture_failed", "failed to map staging texture");
            }
            bool isMapped = true;
            auto unmapStaging = [&]() noexcept {
                if (isMapped) {
                    d3dContext_->Unmap(sessionState_.stagingTexture.get(), 0);
                    isMapped = false;
                }
            };
            auto unmapGuard = makeScopeExit([&]() noexcept { unmapStaging(); });

            const uint64_t minStride = static_cast<uint64_t>(srcW) * 4ULL;
            const uint64_t bufferSize64 = static_cast<uint64_t>(mapped.RowPitch) * static_cast<uint64_t>(srcH);
            if (static_cast<uint64_t>(mapped.RowPitch) < minStride ||
                bufferSize64 == 0 ||
                bufferSize64 > static_cast<uint64_t>((std::numeric_limits<UINT>::max)())) {
                return makeErr("capture_failed", "invalid staging surface layout");
            }

            winrt::com_ptr<IWICBitmap> bitmap;
            const HRESULT bitmapHr = wicFactory_->CreateBitmapFromMemory(
                srcW,
                srcH,
                GUID_WICPixelFormat32bppBGRA,
                mapped.RowPitch,
                static_cast<UINT>(bufferSize64),
                static_cast<BYTE*>(mapped.pData),
                bitmap.put());
            unmapStaging();
            unmapGuard.release();
            if (FAILED(bitmapHr) || !bitmap) {
                return makeErr("capture_failed", "failed to copy frame pixels");
            }

            auto wipeBitmap = makeScopeExit([&]() noexcept {
                if (!bitmap) {
                    return;
                }
                const WICRect lockRect{ 0, 0, static_cast<INT>(srcW), static_cast<INT>(srcH) };
                winrt::com_ptr<IWICBitmapLock> lock;
                if (SUCCEEDED(bitmap->Lock(&lockRect, WICBitmapLockWrite, lock.put())) && lock) {
                    UINT cb = 0;
                    WICInProcPointer pb = nullptr;
                    if (SUCCEEDED(lock->GetDataPointer(&cb, &pb)) && pb != nullptr && cb > 0) {
                        wipeBytes(pb, cb);
                    }
                }
            });

            if (isCancelled()) {
                resetSession();
                return makeErr("user_aborted", "capture cancelled");
            }

            winrt::com_ptr<IWICBitmapScaler> scaler;
            IWICBitmapSource* source = bitmap.get();
            if (outW != srcW || outH != srcH) {
                HRESULT scaleHr = wicFactory_->CreateBitmapScaler(scaler.put());
                if (FAILED(scaleHr) || !scaler) {
                    return makeErr("capture_failed", "failed to create bitmap scaler");
                }
                scaleHr = scaler->Initialize(bitmap.get(), outW, outH, WICBitmapInterpolationModeFant);
                if (FAILED(scaleHr)) {
                    return makeErr("capture_failed", "failed to initialize bitmap scaler");
                }
                source = scaler.get();
            }

            winrt::com_ptr<IStream> stream;
            if (FAILED(CreateStreamOnHGlobal(nullptr, TRUE, stream.put())) || !stream) {
                return makeErr("capture_failed", "failed to create memory stream");
            }
            auto wipeStream = makeScopeExit([&]() noexcept {
                if (!stream) {
                    return;
                }
                HGLOBAL handle = nullptr;
                if (SUCCEEDED(GetHGlobalFromStream(stream.get(), &handle)) && handle != nullptr) {
                    const SIZE_T totalSize = GlobalSize(handle);
                    if (totalSize > 0) {
                        void* ptr = GlobalLock(handle);
                        if (ptr != nullptr) {
                            wipeBytes(ptr, totalSize);
                            GlobalUnlock(handle);
                        }
                    }
                }
            });

            {
                winrt::com_ptr<IWICBitmapEncoder> encoder;
                HRESULT encHr = CoCreateInstance(
                    CLSID_WICJpegEncoder,
                    nullptr,
                    CLSCTX_INPROC_SERVER,
                    __uuidof(IWICBitmapEncoder),
                    encoder.put_void());
                if (FAILED(encHr) || !encoder) {
                    return makeErr("capture_failed", "failed to create JPEG encoder");
                }
                encHr = encoder->Initialize(stream.get(), WICBitmapEncoderNoCache);
                if (FAILED(encHr)) {
                    return makeErr("capture_failed", "failed to initialize JPEG encoder");
                }

                winrt::com_ptr<IWICBitmapFrameEncode> frameEncode;
                winrt::com_ptr<IPropertyBag2> props;
                encHr = encoder->CreateNewFrame(frameEncode.put(), props.put());
                if (FAILED(encHr) || !frameEncode) {
                    return makeErr("capture_failed", "failed to create JPEG frame");
                }
                if (props) {
                    PROPBAG2 option{};
                    wchar_t qualityName[] = L"ImageQuality";
                    option.pstrName = qualityName;
                    VARIANT varValue{};
                    varValue.vt = VT_R4;
                    varValue.fltVal = static_cast<float>(req.quality);
                    encHr = props->Write(1u, &option, &varValue);
                    if (FAILED(encHr)) {
                        return makeErr("capture_failed", "failed to configure JPEG quality");
                    }
                }
                encHr = frameEncode->Initialize(props.get());
                if (FAILED(encHr)) {
                    return makeErr("capture_failed", "failed to initialize JPEG frame");
                }
                encHr = frameEncode->SetSize(outW, outH);
                if (FAILED(encHr)) {
                    return makeErr("capture_failed", "failed to set JPEG dimensions");
                }
                WICPixelFormatGUID targetFormat = GUID_WICPixelFormat24bppBGR;
                encHr = frameEncode->SetPixelFormat(&targetFormat);
                if (FAILED(encHr)) {
                    return makeErr("capture_failed", "failed to set JPEG pixel format");
                }

                winrt::com_ptr<IWICFormatConverter> converter;
                IWICBitmapSource* encodeSource = source;
                if (!IsEqualGUID(targetFormat, GUID_WICPixelFormat32bppBGRA)) {
                    encHr = wicFactory_->CreateFormatConverter(converter.put());
                    if (FAILED(encHr) || !converter) {
                        return makeErr("capture_failed", "failed to create pixel format converter");
                    }
                    encHr = converter->Initialize(
                        source,
                        targetFormat,
                        WICBitmapDitherTypeNone,
                        nullptr,
                        0.0,
                        WICBitmapPaletteTypeCustom);
                    if (FAILED(encHr)) {
                        return makeErr("capture_failed", "failed to initialize pixel format converter");
                    }
                    encodeSource = converter.get();
                }

                encHr = frameEncode->WriteSource(encodeSource, nullptr);
                if (FAILED(encHr)) {
                    return makeErr("capture_failed", "failed to encode JPEG frame");
                }
                encHr = frameEncode->Commit();
                if (FAILED(encHr)) {
                    return makeErr("capture_failed", "failed to commit JPEG frame");
                }
                encHr = encoder->Commit();
                if (FAILED(encHr)) {
                    return makeErr("capture_failed", "failed to commit JPEG stream");
                }
            }

            STATSTG stat{};
            if (FAILED(stream->Stat(&stat, STATFLAG_NONAME))) {
                return makeErr("capture_failed", "failed to read encoded JPEG size");
            }
            const uint64_t jpegSize = stat.cbSize.QuadPart;
            if (jpegSize < 1ULL || jpegSize > kMaxJpegBytes) {
                return makeErr("capture_failed", "encoded JPEG size is out of bounds");
            }

            std::string hash;
            auto wipeHash = makeScopeExit([&]() noexcept { wipeString(hash); });
            std::string base64;
            auto wipeBase64 = makeScopeExit([&]() noexcept { wipeString(base64); });
            bool unchanged = false;

            {
                HGLOBAL handle = nullptr;
                if (FAILED(GetHGlobalFromStream(stream.get(), &handle)) || handle == nullptr) {
                    return makeErr("capture_failed", "failed to access encoded JPEG memory");
                }
                const SIZE_T globalSize = GlobalSize(handle);
                if (static_cast<uint64_t>(globalSize) < jpegSize) {
                    return makeErr("capture_failed", "encoded JPEG buffer is truncated");
                }
                void* locked = GlobalLock(handle);
                if (locked == nullptr) {
                    return makeErr("capture_failed", "failed to lock encoded JPEG memory");
                }
                auto unlockGlobal = makeScopeExit([&]() noexcept {
                    GlobalUnlock(handle);
                });

                auto* jpegBytes = static_cast<uint8_t*>(locked);
                if (!computeSha256Prefix12Hex(jpegBytes, static_cast<size_t>(jpegSize), hash)) {
                    return makeErr("capture_failed", "failed to hash encoded JPEG");
                }

                unchanged = canDedup && !req.previousHash.empty() && hash == req.previousHash;
                if (isCancelled()) {
                    resetSession();
                    return makeErr("user_aborted", "capture cancelled");
                }

                if (!unchanged) {
                    DWORD encodedLen = 0;
                    const DWORD flags = CRYPT_STRING_BASE64 | CRYPT_STRING_NOCRLF;
                    if (!CryptBinaryToStringA(jpegBytes, static_cast<DWORD>(jpegSize), flags, nullptr, &encodedLen) ||
                        encodedLen == 0) {
                        return makeErr("capture_failed", "failed to size base64 output");
                    }
                    base64.assign(static_cast<size_t>(encodedLen), '\0');
                    if (!CryptBinaryToStringA(jpegBytes, static_cast<DWORD>(jpegSize), flags, base64.data(), &encodedLen)) {
                        return makeErr("capture_failed", "failed to base64-encode JPEG");
                    }
                    if (static_cast<size_t>(encodedLen) <= base64.size()) {
                        base64.resize(static_cast<size_t>(encodedLen));
                    }
                    while (!base64.empty() && base64.back() == '\0') {
                        base64.pop_back();
                    }
                    if (base64.empty()) {
                        return makeErr("capture_failed", "encoded base64 JPEG is empty");
                    }
                }
            }

            if (isCancelled()) {
                resetSession();
                return makeErr("user_aborted", "capture cancelled");
            }
            if (!sessionState_.signals || sessionState_.signals->closed.load(std::memory_order_acquire)) {
                invalidateForCapture(req.generation);
                return makeErr("window_gone", "window closed during capture");
            }

            hasCompletedCapture_ = true;
            lastCompletedGeneration_ = req.generation;

            const int64_t capturedAtMs = std::chrono::duration_cast<std::chrono::milliseconds>(
                                             std::chrono::system_clock::now().time_since_epoch())
                                             .count();
            const RECT& bounds = postIdentity.bounds;
            const int64_t frameW = static_cast<int64_t>(bounds.right) - static_cast<int64_t>(bounds.left);
            const int64_t frameH = static_cast<int64_t>(bounds.bottom) - static_cast<int64_t>(bounds.top);

            CaptureResponse response;
            response.containsImageData = !unchanged;
            response.isFrameResult = true;
            response.verifiedIdentity = postIdentity;
            response.sessionSignals = sessionState_.signals;
            response.line.reserve(512u + (unchanged ? 0u : base64.size()));
            appendIdPrefix(response.line, req.id);
            response.line.append(",\"result\":{\"hash\":");
            appendJsonString(response.line, hash);
            response.line.append(",\"unchanged\":");
            response.line.append(unchanged ? "true" : "false");
            response.line.append(",\"width\":");
            response.line.append(std::to_string(outW));
            response.line.append(",\"height\":");
            response.line.append(std::to_string(outH));
            response.line.append(",\"frame\":{\"x\":");
            response.line.append(std::to_string(static_cast<int64_t>(bounds.left)));
            response.line.append(",\"y\":");
            response.line.append(std::to_string(static_cast<int64_t>(bounds.top)));
            response.line.append(",\"width\":");
            response.line.append(std::to_string(frameW));
            response.line.append(",\"height\":");
            response.line.append(std::to_string(frameH));
            response.line.append("},\"captured_at\":");
            response.line.append(std::to_string(capturedAtMs));
            if (!unchanged) {
                response.line.append(",\"mime_type\":\"image/jpeg\",\"jpeg\":\"");
                response.line.append(base64);
                response.line.push_back('"');
            }
            response.line.append("}}\n");
            return response;
        } catch (winrt::hresult_error const& err) {
            const HRESULT hr = err.code();
            if (hr == RO_E_CLOSED || hr == E_INVALIDARG || hr == HRESULT_FROM_WIN32(ERROR_INVALID_WINDOW_HANDLE)) {
                invalidateForCapture(req.generation);
                return makeErr("window_gone", "window cannot be captured");
            }
            if (isDeviceLost(hr)) {
                resetBackend(sharedState);
            } else {
                resetSession();
            }
            if (hr == E_ACCESSDENIED) {
                return makeErr("permission_denied", "capture permission denied");
            }
            return makeErr("capture_failed", "frame capture failed");
        } catch (...) {
            resetSession();
            return makeErr("capture_failed", "frame capture failed");
        }
    }

private:
    void invalidateCurrentGeneration() noexcept {
        if (highestGeneration_.has_value()) {
            currentGenerationInvalidated_ = true;
        }
        boundIdentity_.reset();
    }

    bool isCurrentGeneration(std::optional<uint64_t> generation) const noexcept {
        return generation.has_value() &&
               highestGeneration_.has_value() &&
               *generation == *highestGeneration_;
    }

    bool isBoundToGeneration(std::optional<uint64_t> generation) const noexcept {
        return generation.has_value() &&
               boundGeneration_.has_value() &&
               *boundGeneration_ == *generation;
    }

    void releaseStagingTexture() noexcept {
        if (d3dContext_ &&
            sessionState_.stagingTexture &&
            sessionState_.hasLatestTexture &&
            sessionState_.stagingWidth > 0u &&
            sessionState_.stagingHeight > 0u) {
            D3D11_MAPPED_SUBRESOURCE mapped{};
            if (SUCCEEDED(d3dContext_->Map(sessionState_.stagingTexture.get(), 0u, D3D11_MAP_WRITE, 0u, &mapped)) &&
                mapped.pData != nullptr) {
                const uint64_t rowBytes = static_cast<uint64_t>(sessionState_.stagingWidth) * 4ULL;
                const uint64_t pitch = static_cast<uint64_t>(mapped.RowPitch);
                if (pitch >= rowBytes) {
                    auto* dst = static_cast<uint8_t*>(mapped.pData);
                    for (uint32_t y = 0u; y < sessionState_.stagingHeight; ++y) {
                        wipeBytes(dst + static_cast<size_t>(y) * static_cast<size_t>(pitch), static_cast<size_t>(rowBytes));
                    }
                }
                d3dContext_->Unmap(sessionState_.stagingTexture.get(), 0u);
            }
        }
        sessionState_.stagingTexture = nullptr;
        sessionState_.stagingWidth = 0u;
        sessionState_.stagingHeight = 0u;
        sessionState_.hasLatestTexture = false;
    }

    void resetAll() noexcept {
        resetSession();
        winrtDevice_ = nullptr;
        d3dContext_ = nullptr;
        d3dDevice_ = nullptr;
        wicFactory_ = nullptr;
        if (sha256Alg_ != nullptr) {
            BCryptCloseAlgorithmProvider(sha256Alg_, 0);
            sha256Alg_ = nullptr;
        }
        sha256ObjectLength_ = 0;
    }

    bool startSession(
        TargetIdentity const& identity,
        std::optional<uint64_t> generation,
        std::string_view& errorCode,
        std::string_view& errorMessage) {
        releaseStagingTexture();
        sessionState_.reset();

        auto interop = winrt::get_activation_factory<wgc::GraphicsCaptureItem, IGraphicsCaptureItemInterop>();
        wgc::GraphicsCaptureItem item{ nullptr };
        const HRESULT hr = interop->CreateForWindow(
            identity.hwnd,
            winrt::guid_of<wgc::IGraphicsCaptureItem>(),
            winrt::put_abi(item));
        if (FAILED(hr) || !item) {
            if (hr == E_ACCESSDENIED) {
                errorCode = "permission_denied";
                errorMessage = "access denied creating capture item";
            } else if (hr == E_INVALIDARG || hr == HRESULT_FROM_WIN32(ERROR_INVALID_WINDOW_HANDLE)) {
                errorCode = "window_not_found";
                errorMessage = "window cannot be captured";
            } else {
                errorCode = "capture_failed";
                errorMessage = "failed to create capture item";
            }
            return false;
        }

        const wg::SizeInt32 size = item.Size();
        if (size.Width <= 0 || size.Height <= 0) {
            errorCode = "window_not_visible";
            errorMessage = "window has empty capture size";
            return false;
        }

        auto signals = std::make_shared<SessionSignals>();
        if (signals->frameEvent == nullptr) {
            errorCode = "capture_failed";
            errorMessage = "failed to create frame event";
            return false;
        }

        wgc::Direct3D11CaptureFramePool framePool = wgc::Direct3D11CaptureFramePool::CreateFreeThreaded(
            winrtDevice_,
            wgdx::DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size);
        wgc::GraphicsCaptureSession session = framePool.CreateCaptureSession(item);
        if (wfm::ApiInformation::IsPropertyPresent(
                L"Windows.Graphics.Capture.GraphicsCaptureSession",
                L"IsCursorCaptureEnabled")) {
            session.IsCursorCaptureEnabled(false);
        }

        sessionState_.hasIdentity = true;
        sessionState_.identity = identity;
        sessionState_.generation = generation;
        sessionState_.item = std::move(item);
        sessionState_.framePool = std::move(framePool);
        sessionState_.session = std::move(session);
        sessionState_.poolSize = size;
        sessionState_.signals = std::move(signals);

        auto closedSignals = sessionState_.signals;
        sessionState_.closedRevoker = sessionState_.item.Closed(
            winrt::auto_revoke,
            [closedSignals](wgc::GraphicsCaptureItem const&, wf::IInspectable const&) noexcept {
                closedSignals->signalClosed();
            });

        auto frameSignals = sessionState_.signals;
        sessionState_.frameArrivedRevoker = sessionState_.framePool.FrameArrived(
            winrt::auto_revoke,
            [frameSignals](wgc::Direct3D11CaptureFramePool const&, wf::IInspectable const&) noexcept {
                frameSignals->signalFrame();
            });

        sessionState_.session.StartCapture();
        return true;
    }

    HRESULT ensureStagingTexture(uint32_t width, uint32_t height) noexcept {
        if (width == 0 || height == 0 || width > kMaxTextureEdge || height > kMaxTextureEdge) {
            return E_INVALIDARG;
        }
        if (sessionState_.stagingTexture &&
            sessionState_.stagingWidth == width &&
            sessionState_.stagingHeight == height) {
            return S_OK;
        }
        releaseStagingTexture();

        D3D11_TEXTURE2D_DESC desc{};
        desc.Width = width;
        desc.Height = height;
        desc.MipLevels = 1u;
        desc.ArraySize = 1u;
        desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        desc.SampleDesc.Count = 1u;
        desc.SampleDesc.Quality = 0u;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0u;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ | D3D11_CPU_ACCESS_WRITE;
        desc.MiscFlags = 0u;

        const HRESULT hr = d3dDevice_->CreateTexture2D(&desc, nullptr, sessionState_.stagingTexture.put());
        if (SUCCEEDED(hr)) {
            sessionState_.stagingWidth = width;
            sessionState_.stagingHeight = height;
        }
        return hr;
    }

    bool ensureSha256() noexcept {
        if (sha256Alg_ != nullptr && sha256ObjectLength_ > 0) {
            return true;
        }
        if (sha256Alg_ != nullptr) {
            BCryptCloseAlgorithmProvider(sha256Alg_, 0);
            sha256Alg_ = nullptr;
        }
        if (!BCRYPT_SUCCESS(BCryptOpenAlgorithmProvider(&sha256Alg_, BCRYPT_SHA256_ALGORITHM, nullptr, 0))) {
            sha256Alg_ = nullptr;
            return false;
        }
        DWORD objectLen = 0;
        DWORD resultLen = 0;
        if (!BCRYPT_SUCCESS(BCryptGetProperty(
                sha256Alg_,
                BCRYPT_OBJECT_LENGTH,
                reinterpret_cast<PUCHAR>(&objectLen),
                sizeof(objectLen),
                &resultLen,
                0)) ||
            objectLen == 0) {
            BCryptCloseAlgorithmProvider(sha256Alg_, 0);
            sha256Alg_ = nullptr;
            return false;
        }
        DWORD hashLen = 0;
        if (!BCRYPT_SUCCESS(BCryptGetProperty(
                sha256Alg_,
                BCRYPT_HASH_LENGTH,
                reinterpret_cast<PUCHAR>(&hashLen),
                sizeof(hashLen),
                &resultLen,
                0)) ||
            hashLen != 32u) {
            BCryptCloseAlgorithmProvider(sha256Alg_, 0);
            sha256Alg_ = nullptr;
            return false;
        }
        sha256ObjectLength_ = objectLen;
        return true;
    }

    bool computeSha256Prefix12Hex(uint8_t* data, size_t size, std::string& outHex) {
        if (data == nullptr || size == 0 || size > static_cast<size_t>((std::numeric_limits<ULONG>::max)())) {
            return false;
        }
        if (!ensureSha256()) {
            return false;
        }
        std::vector<uint8_t> hashObject(sha256ObjectLength_, 0u);
        auto wipeHashObject = makeScopeExit([&]() noexcept {
            wipeBytes(hashObject.data(), hashObject.size());
        });

        BCRYPT_HASH_HANDLE hashHandle = nullptr;
        if (!BCRYPT_SUCCESS(BCryptCreateHash(
                sha256Alg_,
                &hashHandle,
                hashObject.data(),
                sha256ObjectLength_,
                nullptr,
                0u,
                0u))) {
            return false;
        }
        auto destroyHash = makeScopeExit([&]() noexcept {
            if (hashHandle != nullptr) {
                BCryptDestroyHash(hashHandle);
            }
        });

        if (!BCRYPT_SUCCESS(BCryptHashData(hashHandle, data, static_cast<ULONG>(size), 0u))) {
            return false;
        }

        std::array<uint8_t, 32> digest{};
        auto wipeDigest = makeScopeExit([&]() noexcept {
            wipeBytes(digest.data(), digest.size());
        });
        if (!BCRYPT_SUCCESS(BCryptFinishHash(hashHandle, digest.data(), static_cast<ULONG>(digest.size()), 0u))) {
            return false;
        }

        static constexpr char kHex[] = "0123456789abcdef";
        outHex.clear();
        outHex.reserve(kHashPrefixBytes * 2u);
        for (size_t i = 0; i < kHashPrefixBytes; ++i) {
            outHex.push_back(kHex[(digest[i] >> 4u) & 0x0Fu]);
            outHex.push_back(kHex[digest[i] & 0x0Fu]);
        }
        return true;
    }

    winrt::com_ptr<ID3D11Device> d3dDevice_{};
    winrt::com_ptr<ID3D11DeviceContext> d3dContext_{};
    wgd3d::IDirect3DDevice winrtDevice_{ nullptr };
    winrt::com_ptr<IWICImagingFactory> wicFactory_{};
    BCRYPT_ALG_HANDLE sha256Alg_{ nullptr };
    DWORD sha256ObjectLength_{ 0 };
    CaptureSessionState sessionState_{};
    bool hasCompletedCapture_{ false };
    std::optional<uint64_t> lastCompletedGeneration_{};
    std::optional<uint64_t> highestGeneration_{};
    bool currentGenerationInvalidated_{ false };
    std::optional<uint64_t> boundGeneration_{};
    std::optional<TargetIdentity> boundIdentity_{};
};

class StdoutWriter {
public:
    void write(std::string_view line) noexcept {
        std::lock_guard<std::mutex> lock(mutex_);
        if (broken_ || line.empty()) {
            return;
        }
        const size_t written = std::fwrite(line.data(), 1u, line.size(), stdout);
        if (written != line.size() || std::fflush(stdout) != 0) {
            broken_ = true;
        }
    }

private:
    std::mutex mutex_{};
    bool broken_{ false };
};

std::string_view trimAsciiWhitespace(std::string_view text) noexcept {
    while (!text.empty()) {
        const char ch = text.front();
        if (ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n') {
            text.remove_prefix(1u);
        } else {
            break;
        }
    }
    while (!text.empty()) {
        const char ch = text.back();
        if (ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n') {
            text.remove_suffix(1u);
        } else {
            break;
        }
    }
    return text;
}

class HelperServer {
public:
    HelperServer() = default;
    ~HelperServer() noexcept {
        stopWorker();
    }
    HelperServer(HelperServer const&) = delete;
    HelperServer& operator=(HelperServer const&) = delete;

    int run() {
        cancelEvent_.reset(CreateEventW(nullptr, TRUE, FALSE, nullptr));
        if (!cancelEvent_) {
            return 1;
        }

        worker_ = std::thread([this]() noexcept { workerMain(); });

        const int stdinFd = _fileno(stdin);
        if (stdinFd < 0) {
            stopWorker();
            return 0;
        }

        std::array<char, kReadChunkBytes> chunk{};
        std::string lineBuf;
        lineBuf.reserve(4096u);

        bool stopReading = false;
        while (!stopReading) {
            const int bytesRead = _read(stdinFd, chunk.data(), static_cast<unsigned int>(chunk.size()));
            if (bytesRead < 0) {
                if (errno == EINTR) {
                    continue;
                }
                break;
            }
            if (bytesRead == 0) {
                break;
            }

            for (int i = 0; i < bytesRead; ++i) {
                const char ch = chunk[static_cast<size_t>(i)];
                if (ch == '\n') {
                    const std::string_view trimmed = trimAsciiWhitespace(lineBuf);
                    if (!trimmed.empty()) {
                        if (!handleLine(trimmed)) {
                            stopReading = true;
                            break;
                        }
                    }
                    lineBuf.clear();
                } else {
                    if (lineBuf.size() >= kMaxLineBytes) {
                        wipeString(lineBuf);
                        lineBuf.clear();
                        stopReading = true;
                        break;
                    }
                    lineBuf.push_back(ch);
                }
            }
        }

        wipeString(lineBuf);
        stopWorker();
        if (shutdownResponseId_.has_value()) {
            stdoutWriter_.write(buildShutdownLine(*shutdownResponseId_));
        }
        return 0;
    }

private:
    void stopWorker() noexcept {
        {
            std::lock_guard<std::mutex> lock(stateMutex_);
            shuttingDown_.store(true, std::memory_order_release);
            cancelled_.store(true, std::memory_order_release);
            if (cancelEvent_) {
                SetEvent(cancelEvent_.get());
            }
        }
        cv_.notify_all();
        if (worker_.joinable()) {
            worker_.join();
        }
    }

    void workerMain() noexcept {
        auto markWorkerExited = makeScopeExit([&]() noexcept {
            {
                std::lock_guard<std::mutex> lock(stateMutex_);
                workerExited_ = true;
            }
            releaseCv_.notify_all();
        });

        try {
            ApartmentGuard apartment;
            CaptureEngine engine;
            auto lastCaptureActivity = std::chrono::steady_clock::now();

            for (;;) {
                std::optional<uint64_t> releaseSeq;
                std::optional<uint64_t> pingId;
                std::optional<CaptureRequest> captureReq;
                bool shouldExit = false;
                bool idleExpired = false;
                const bool sessionHeld = engine.hasActiveSession();

                {
                    std::unique_lock<std::mutex> lock(stateMutex_);
                    auto hasWork = [&]() noexcept {
                        return shuttingDown_.load(std::memory_order_acquire) ||
                               releaseRequestedSeq_ > releaseCompletedSeq_ ||
                               !pendingPings_.empty() ||
                               pendingCapture_.has_value();
                    };
                    if (sessionHeld) {
                        const auto idleDeadline =
                            lastCaptureActivity + std::chrono::milliseconds(kIdleSessionReleaseMs);
                        idleExpired = !cv_.wait_until(lock, idleDeadline, hasWork);
                    } else {
                        cv_.wait(lock, hasWork);
                    }

                    if (shuttingDown_.load(std::memory_order_acquire)) {
                        if (pendingCapture_.has_value()) {
                            captureReq = std::move(pendingCapture_);
                            pendingCapture_.reset();
                        } else {
                            shouldExit = true;
                        }
                    } else if (releaseRequestedSeq_ > releaseCompletedSeq_) {
                        if (pendingCapture_.has_value()) {
                            captureReq = std::move(pendingCapture_);
                            pendingCapture_.reset();
                        } else {
                            releaseSeq = releaseRequestedSeq_;
                        }
                    } else if (!pendingPings_.empty()) {
                        pingId = pendingPings_.front();
                        pendingPings_.erase(pendingPings_.begin());
                    } else if (pendingCapture_.has_value()) {
                        captureReq = std::move(pendingCapture_);
                        pendingCapture_.reset();
                    }
                }

                if (shouldExit) {
                    break;
                }

                if (idleExpired && !releaseSeq.has_value() && !pingId.has_value() && !captureReq.has_value()) {
                    engine.resetSession();
                    continue;
                }

                if (releaseSeq.has_value()) {
                    engine.resetSession();
                    const bool invalidated = engine.isCurrentGenerationInvalidated();
                    {
                        std::lock_guard<std::mutex> lock(stateMutex_);
                        if (*releaseSeq > releaseCompletedSeq_) {
                            releaseCompletedSeq_ = *releaseSeq;
                            lastReleaseInvalidated_ = invalidated;
                        }
                    }
                    releaseCv_.notify_all();
                    continue;
                }

                if (pingId.has_value()) {
                    const bool ready = engine.ensureBackend(backendState_);
                    stdoutWriter_.write(buildPingLine(*pingId, ready));
                    continue;
                }

                if (captureReq.has_value()) {
                    auto wipeReqHash = makeScopeExit([&]() noexcept {
                        wipeString(captureReq->previousHash);
                    });
                    CaptureResponse response;
                    auto wipeResponse = makeScopeExit([&]() noexcept {
                        if (response.containsImageData) {
                            wipeString(response.line);
                        }
                    });
                    auto replaceWithError = [&](std::string_view code, std::string_view message) {
                        if (response.containsImageData) {
                            wipeString(response.line);
                            response.containsImageData = false;
                        }
                        response.isFrameResult = false;
                        response.line = buildErrorLine(captureReq->id, code, message);
                    };

                    if (shuttingDown_.load(std::memory_order_acquire) || cancelled_.load(std::memory_order_acquire)) {
                        engine.resetSession();
                        response.line = buildErrorLine(captureReq->id, "user_aborted", "capture cancelled");
                    } else {
                        response = engine.capture(*captureReq, cancelled_, cancelEvent_.get(), backendState_);
                    }

                    // Re-verify lock state, target identity, and WGC item closure after encoding,
                    // immediately before taking stateMutex_ to write the response.
                    if (response.isFrameResult) {
                        TargetIdentity finalIdentity{};
                        std::string_view errCode;
                        std::string_view errMsg;
                        if (shuttingDown_.load(std::memory_order_acquire) ||
                            cancelled_.load(std::memory_order_acquire)) {
                            replaceWithError("user_aborted", "capture cancelled");
                            engine.resetSession();
                        } else if (!checkSessionUnlocked()) {
                            replaceWithError("screen_locked", "the Windows session is locked");
                            engine.resetSession();
                        } else if (!validateTargetWindow(captureReq->pid, captureReq->hwnd, finalIdentity, errCode, errMsg)) {
                            const bool invalidated = engine.onValidationFailure(captureReq->generation, errCode);
                            replaceWithError(invalidated ? "window_gone" : errCode, errMsg);
                        } else if (!finalIdentity.sameOwner(response.verifiedIdentity) ||
                                   !engine.matchesBoundIdentity(captureReq->generation, finalIdentity)) {
                            replaceWithError("window_gone", "window identity changed during capture");
                            engine.invalidateForCapture(captureReq->generation);
                        } else if (!response.sessionSignals ||
                                   response.sessionSignals->closed.load(std::memory_order_acquire)) {
                            replaceWithError("window_gone", "window closed during capture");
                            engine.invalidateForCapture(captureReq->generation);
                        }
                    }

                    bool needResetSession = false;
                    bool needInvalidateGeneration = false;
                    {
                        std::lock_guard<std::mutex> lock(stateMutex_);
                        if (response.isFrameResult) {
                            const bool isAborted =
                                shuttingDown_.load(std::memory_order_acquire) ||
                                releaseRequestedSeq_ > releaseCompletedSeq_ ||
                                cancelled_.load(std::memory_order_acquire);
                            const bool isClosed =
                                !response.sessionSignals ||
                                response.sessionSignals->closed.load(std::memory_order_acquire);
                            if (isAborted) {
                                replaceWithError("user_aborted", "capture cancelled");
                                needResetSession = true;
                            } else if (isClosed) {
                                replaceWithError("window_gone", "window closed during capture");
                                needInvalidateGeneration = true;
                                needResetSession = true;
                            } else {
                                const FastWindowCheck quick = fastCheckWindowStillValid(response.verifiedIdentity);
                                if (quick == FastWindowCheck::Gone) {
                                    replaceWithError("window_gone", "window is no longer valid");
                                    needInvalidateGeneration = true;
                                    needResetSession = true;
                                } else if (quick == FastWindowCheck::NotVisible) {
                                    replaceWithError("window_not_visible", "window is no longer visible");
                                    needResetSession = true;
                                }
                            }
                        }
                        // Strict lock order: stateMutex_ -> stdoutWriter_.mutex_ (never reversed).
                        stdoutWriter_.write(response.line);
                        activeCaptureId_ = 0;
                    }

                    if (needInvalidateGeneration) {
                        engine.invalidateForCapture(captureReq->generation);
                    } else if (needResetSession) {
                        engine.resetSession();
                    }
                    lastCaptureActivity = std::chrono::steady_clock::now();
                }
            }
        } catch (...) {
            backendState_.store(BackendState::Unsupported, std::memory_order_release);
            std::optional<uint64_t> abortedId;
            std::vector<uint64_t> droppedPings;
            {
                std::lock_guard<std::mutex> lock(stateMutex_);
                workerExited_ = true;
                if (activeCaptureId_ != 0) {
                    abortedId = activeCaptureId_;
                    activeCaptureId_ = 0;
                }
                pendingCapture_.reset();
                droppedPings.swap(pendingPings_);
            }
            releaseCv_.notify_all();
            for (uint64_t id : droppedPings) {
                stdoutWriter_.write(buildPingLine(id, false));
            }
            if (abortedId.has_value()) {
                stdoutWriter_.write(buildErrorLine(*abortedId, "capture_failed", "capture worker terminated"));
            }
        }
    }

    // Returns false when shutdown has been requested and the reader loop should exit.
    bool handleLine(std::string_view line) {
        std::optional<uint64_t> parsedId;
        try {
            winrt::hstring wideLine;
            if (!utf8ToHstring(line, wideLine)) {
                stdoutWriter_.write(buildErrorLine(std::nullopt, "parse_error", "request is not valid UTF-8 JSON"));
                return true;
            }

            wdj::JsonValue root{ nullptr };
            if (!wdj::JsonValue::TryParse(wideLine, root) || !root) {
                stdoutWriter_.write(buildErrorLine(std::nullopt, "parse_error", "request is not valid JSON"));
                return true;
            }
            if (root.ValueType() != wdj::JsonValueType::Object) {
                stdoutWriter_.write(buildErrorLine(std::nullopt, "invalid_request", "request must be a JSON object"));
                return true;
            }

            wdj::JsonObject obj = root.GetObject();
            uint64_t reqId = 0;
            if (!tryGetSafePositiveInt(tryGetNamed(obj, L"id"), reqId)) {
                stdoutWriter_.write(buildErrorLine(std::nullopt, "invalid_request", "id must be a positive safe integer"));
                return true;
            }
            parsedId = reqId;

            wdj::IJsonValue methodVal = tryGetNamed(obj, L"method");
            if (!methodVal) {
                stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "method is required"));
                return true;
            }
            if (methodVal.ValueType() != wdj::JsonValueType::String) {
                stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "method must be a string"));
                return true;
            }
            const winrt::hstring methodHstr = methodVal.GetString();
            const std::wstring_view method(methodHstr.data(), methodHstr.size());

            if (method == L"ping") {
                handlePing(reqId);
                return true;
            }
            if (method == L"frame/capture") {
                handleFrameCapture(reqId, obj);
                return true;
            }
            if (method == L"release") {
                handleRelease(reqId, obj);
                return true;
            }
            if (method == L"cancel") {
                handleCancel(reqId, obj);
                return true;
            }
            if (method == L"shutdown") {
                shutdownResponseId_ = reqId;
                return false;
            }

            stdoutWriter_.write(buildErrorLine(reqId, "method_not_found", "unknown method"));
            return true;
        } catch (...) {
            if (parsedId.has_value()) {
                stdoutWriter_.write(buildErrorLine(parsedId, "internal_error", "failed to handle request"));
            } else {
                stdoutWriter_.write(buildErrorLine(std::nullopt, "parse_error", "failed to parse request"));
            }
            return true;
        }
    }

    void handlePing(uint64_t reqId) {
        std::optional<bool> fastReady;
        bool queueFull = false;
        {
            std::lock_guard<std::mutex> lock(stateMutex_);
            const BackendState state = backendState_.load(std::memory_order_acquire);
            if (workerExited_) {
                fastReady = false;
            } else if (activeCaptureId_ != 0 && state != BackendState::Unknown) {
                fastReady = (state == BackendState::Ready);
            } else if (pendingPings_.size() >= 64u) {
                queueFull = true;
            } else {
                pendingPings_.push_back(reqId);
            }
        }
        if (queueFull) {
            stdoutWriter_.write(buildErrorLine(reqId, "too_many_requests", "too many pending ping requests"));
        } else if (fastReady.has_value()) {
            stdoutWriter_.write(buildPingLine(reqId, *fastReady));
        } else {
            cv_.notify_one();
        }
    }

    void handleFrameCapture(uint64_t reqId, wdj::JsonObject const& obj) {
        bool busy = false;
        bool workerDead = false;
        {
            std::lock_guard<std::mutex> lock(stateMutex_);
            workerDead = workerExited_;
            busy = (activeCaptureId_ != 0 || pendingCapture_.has_value() || releaseRequestedSeq_ > releaseCompletedSeq_);
        }
        if (workerDead) {
            stdoutWriter_.write(buildErrorLine(reqId, "capture_failed", "capture worker is unavailable"));
            return;
        }
        if (busy) {
            stdoutWriter_.write(buildErrorLine(reqId, "too_many_requests", "a frame capture is already in flight"));
            return;
        }

        wdj::IJsonValue paramsVal = tryGetNamed(obj, L"params");
        if (!paramsVal) {
            stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "params object is required"));
            return;
        }
        if (paramsVal.ValueType() != wdj::JsonValueType::Object) {
            stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "params must be a JSON object"));
            return;
        }
        wdj::JsonObject params = paramsVal.GetObject();

        uint64_t pidU64 = 0;
        if (!tryGetSafePositiveInt(tryGetNamed(params, L"pid"), pidU64) ||
            pidU64 > 0xFFFFFFFFULL) {
            stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "pid must be a positive 32-bit integer"));
            return;
        }

        uint64_t windowIdU64 = 0;
        if (!tryGetSafePositiveInt(tryGetNamed(params, L"window_id"), windowIdU64) ||
            windowIdU64 > kMaxSafeIntU64) {
            stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "window_id must be a positive safe integer"));
            return;
        }

        uint32_t maxDimension = kDefaultMaxDimension;
        if (wdj::IJsonValue dimVal = tryGetNamed(params, L"max_dimension")) {
            int64_t rawDim = 0;
            if (!tryGetSafeInt(dimVal, rawDim)) {
                stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "max_dimension must be a safe integer"));
                return;
            }
            maxDimension = static_cast<uint32_t>(
                std::clamp<int64_t>(rawDim, static_cast<int64_t>(kMinMaxDimension), static_cast<int64_t>(kMaxMaxDimension)));
        }

        double quality = kDefaultQuality;
        if (wdj::IJsonValue qVal = tryGetNamed(params, L"quality")) {
            if (qVal.ValueType() != wdj::JsonValueType::Number) {
                stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "quality must be a finite number"));
                return;
            }
            const double rawQ = qVal.GetNumber();
            if (!std::isfinite(rawQ)) {
                stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "quality must be a finite number"));
                return;
            }
            quality = std::clamp(rawQ, kMinQuality, kMaxQuality);
        }

        std::string previousHash;
        if (wdj::IJsonValue hVal = tryGetNamed(params, L"previous_hash")) {
            if (hVal.ValueType() != wdj::JsonValueType::String) {
                stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "previous_hash must be a string"));
                return;
            }
            const winrt::hstring hashHstr = hVal.GetString();
            if (!wideToUtf8(std::wstring_view(hashHstr.data(), hashHstr.size()), previousHash) ||
                previousHash.size() > kMaxPreviousHashBytes ||
                previousHash.find('\0') != std::string::npos) {
                stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "previous_hash is invalid"));
                return;
            }
        }

        std::optional<uint64_t> generation;
        if (wdj::IJsonValue genJson = tryGetNamed(params, L"generation")) {
            uint64_t genVal = 0;
            if (!tryGetSafeNonNegativeInt(genJson, genVal)) {
                stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "generation must be a non-negative safe integer"));
                return;
            }
            generation = genVal;
        }

        CaptureRequest req;
        req.id = reqId;
        req.pid = static_cast<DWORD>(pidU64);
        req.hwnd = reinterpret_cast<HWND>(static_cast<uintptr_t>(windowIdU64));
        req.maxDimension = maxDimension;
        req.quality = quality;
        req.previousHash = std::move(previousHash);
        req.generation = generation;

        {
            std::lock_guard<std::mutex> lock(stateMutex_);
            workerDead = workerExited_;
            busy = (activeCaptureId_ != 0 || pendingCapture_.has_value() || releaseRequestedSeq_ > releaseCompletedSeq_);
            if (!workerDead && !busy) {
                activeCaptureId_ = reqId;
                cancelled_.store(false, std::memory_order_release);
                ResetEvent(cancelEvent_.get());
                pendingCapture_ = std::move(req);
            }
        }
        if (workerDead) {
            stdoutWriter_.write(buildErrorLine(reqId, "capture_failed", "capture worker is unavailable"));
            return;
        }
        if (busy) {
            stdoutWriter_.write(buildErrorLine(reqId, "too_many_requests", "a frame capture is already in flight"));
            return;
        }
        cv_.notify_one();
    }

    void handleRelease(uint64_t reqId, wdj::JsonObject const& obj) {
        if (wdj::IJsonValue paramsVal = tryGetNamed(obj, L"params")) {
            if (paramsVal.ValueType() != wdj::JsonValueType::Object ||
                paramsVal.GetObject().Size() != 0u) {
                stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "release params must be an empty object"));
                return;
            }
        }

        uint64_t targetSeq = 0;
        bool alreadyExited = false;
        bool invalidated = false;
        {
            std::lock_guard<std::mutex> lock(stateMutex_);
            if (workerExited_) {
                alreadyExited = true;
                invalidated = true;
            } else {
                cancelled_.store(true, std::memory_order_release);
                SetEvent(cancelEvent_.get());
                targetSeq = ++releaseRequestedSeq_;
            }
        }
        if (!alreadyExited) {
            cv_.notify_all();
            std::unique_lock<std::mutex> lock(stateMutex_);
            releaseCv_.wait(lock, [&]() noexcept {
                return workerExited_ || releaseCompletedSeq_ >= targetSeq;
            });
            invalidated = workerExited_ || lastReleaseInvalidated_;
        }
        stdoutWriter_.write(buildReleaseLine(reqId, invalidated));
    }

    void handleCancel(uint64_t reqId, wdj::JsonObject const& obj) {
        wdj::IJsonValue paramsVal = tryGetNamed(obj, L"params");
        if (!paramsVal) {
            stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "params object is required"));
            return;
        }
        if (paramsVal.ValueType() != wdj::JsonValueType::Object) {
            stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "params must be a JSON object"));
            return;
        }
        wdj::JsonObject params = paramsVal.GetObject();

        uint64_t targetId = 0;
        if (!tryGetSafePositiveInt(tryGetNamed(params, L"id"), targetId)) {
            stdoutWriter_.write(buildErrorLine(reqId, "invalid_request", "params.id must be a positive safe integer"));
            return;
        }

        bool didCancel = false;
        {
            std::lock_guard<std::mutex> lock(stateMutex_);
            if (activeCaptureId_ != 0 &&
                activeCaptureId_ == targetId &&
                !cancelled_.load(std::memory_order_acquire)) {
                cancelled_.store(true, std::memory_order_release);
                SetEvent(cancelEvent_.get());
                didCancel = true;
            }
        }
        stdoutWriter_.write(buildCancelLine(reqId, didCancel));
    }

    StdoutWriter stdoutWriter_{};
    HandleGuard cancelEvent_{};
    std::mutex stateMutex_{};
    std::condition_variable cv_{};
    std::condition_variable releaseCv_{};
    std::atomic<bool> shuttingDown_{ false };
    std::atomic<bool> cancelled_{ false };
    std::atomic<BackendState> backendState_{ BackendState::Unknown };
    bool workerExited_{ false };
    uint64_t activeCaptureId_{ 0 };
    uint64_t releaseRequestedSeq_{ 0 };
    uint64_t releaseCompletedSeq_{ 0 };
    bool lastReleaseInvalidated_{ false };
    std::optional<CaptureRequest> pendingCapture_{};
    std::vector<uint64_t> pendingPings_{};
    std::optional<uint64_t> shutdownResponseId_{};
    std::thread worker_{};
};

} // namespace

int main() {
    (void)SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    (void)_setmode(_fileno(stdin), _O_BINARY);
    (void)_setmode(_fileno(stdout), _O_BINARY);
    (void)std::setvbuf(stdout, nullptr, _IONBF, 0);

    try {
        ApartmentGuard apartment;
        HelperServer server;
        return server.run();
    } catch (...) {
        return 1;
    }
}
