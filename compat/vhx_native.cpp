// SPDX-License-Identifier: GPL-3.0-or-later
// Native Linux implementations of optional ViceHook exports Kerosene looks up via GetProcAddress:
//   - unloadHandlerRegister (invoked before plugin detach/teardown)
//   - patternFind (over HostApi::natives_ext.find_pattern_all)
//   - audioPlay / audioPlayAt / audioMove / audioVolume / audioStop / audioPlaying (streaming via HostApi::audio)
//   - radioStationAdd / radioStationRemove / radioStationIcon / radioStationTune / radioStationNow (title 1.0.2.1)
//   - vehicleHandlingGet / vehicleHandlingSet / vehicleHandlingReset + per-tick hold/prune (title 1.0.2.1)
//   - vehicleSirenTraffic (native 0x313396396BBC68B5)
//   - getHookFeature (honest runtime readiness)
#include <windows.h>
#include <main.h>
#include <vhshim.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <cctype>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <map>
#include <mutex>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

extern "C" {
uintptr_t pv_find_pattern(const char *pattern, int *out_count);
int pv_detour_install(uintptr_t target, const uint8_t *expected, size_t expected_len, uintptr_t detour,
                      uintptr_t *out_original, uint64_t *out_handle, int *out_kind);
int pv_detour_remove(uintptr_t target, uint64_t handle, int kind);
int pv_audio_play(const char *path, float volume, int looping);
int pv_audio_play_at(const char *path, float x, float y, float z, float range, float volume, int looping);
int pv_audio_move(int id, float x, float y, float z);
int pv_audio_volume(int id, float volume);
int pv_audio_stop(int id);
int pv_audio_playing(int id);
void pv_audio_shutdown();
}

namespace {
constexpr uint32_t kBuild1021 = 1794606036u;
constexpr size_t kImage1021 = 0x0B06D000u;

constexpr uint64_t kDoesEntityExist = 0xD1F0E9882BD42914ull;
constexpr uint64_t kIsEntityAVehicle = 0xA03313B33C26950Bull;
constexpr uint64_t kSetVehicleActAsIfHasSirenOn = 0x313396396BBC68B5ull;

// Lowercase joaat, matching Kerosene's util::joaat / undo::station().
uint32_t joaat(const char *s) {
    uint32_t h = 0;
    if (!s)
        return 0;
    for (const auto *p = reinterpret_cast<const unsigned char *>(s); *p; ++p) {
        h += uint32_t(std::tolower(*p));
        h += h << 10;
        h ^= h >> 6;
    }
    h += h << 3;
    h ^= h >> 11;
    h += h << 15;
    return h;
}

std::string wideToUnixPath(const wchar_t *ws) {
    if (!ws || !*ws)
        return {};
    const int len = int(std::min<size_t>(wcslen(ws), 32767));
    const int need = vhshim_wide_to_utf8(ws, len, nullptr, 0);
    if (need <= 0)
        return {};
    std::string out(size_t(need), '\0');
    const int wrote = vhshim_wide_to_utf8(ws, len, out.data(), need);
    if (wrote <= 0)
        return {};
    out.resize(size_t(wrote));
    std::replace(out.begin(), out.end(), '\\', '/');
    return out;
}

uintptr_t titleBase() {
    uintptr_t base = 0;
    size_t size = 0;
    vhshim_image(&base, &size);
    return base;
}

bool isBuild1021() {
    uintptr_t base = 0;
    size_t size = 0;
    vhshim_image(&base, &size);
    return base != 0 && getGameVersion() == kBuild1021 && size >= kImage1021;
}

bool rdMem(uintptr_t addr, void *out, size_t n) {
    if (addr < 0x10000ull || n == 0 || addr + n < addr)
        return false;
    PV_TRY {
        std::memcpy(out, reinterpret_cast<const void *>(addr), n);
        return true;
    } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}

bool wrMem(uintptr_t addr, const void *src, size_t n) {
    if (addr < 0x10000ull || n == 0 || addr + n < addr)
        return false;
    PV_TRY {
        std::memcpy(reinterpret_cast<void *>(addr), src, n);
        return true;
    } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}

template <typename T>
bool rdVal(uintptr_t addr, T *out) {
    return rdMem(addr, out, sizeof(T));
}

bool matchBytes(uintptr_t addr, const uint8_t *sig, size_t len) {
    if (len > 128)
        return false;
    uint8_t buf[128];
    return rdMem(addr, buf, len) && std::memcmp(buf, sig, len) == 0;
}

bool matchBytesOrHooked(uintptr_t addr, const uint8_t *sig, size_t len) {
    if (matchBytes(addr, sig, len))
        return true;
    if (len > 128)
        return false;
    uint8_t buf[128];
    if (!rdMem(addr, buf, len))
        return false;
    if (buf[0] != 0xE9 && buf[0] != 0xFF)
        return false;
    // When another ABI 1.6 mod already placed a 5-byte JMP at `addr`, the tail after byte 5
    // still belongs to the original function prologue.
    return len <= 5 || std::memcmp(buf + 5, sig + 5, len - 5) == 0;
}

bool entityExistsNative(Entity e) {
    if (!e.valid() || !vhshim_in_script())
        return false;
    if (!nativeExists(kDoesEntityExist))
        return false;
    nativeInit(kDoesEntityExist);
    nativePush64(e.a);
    nativePush64(e.b);
    return (nativeCall()[0] & 0xFF) != 0;
}

bool isVehicleNative(Vehicle v) {
    if (!entityExistsNative(v))
        return false;
    if (!nativeExists(kIsEntityAVehicle))
        return false;
    nativeInit(kIsEntityAVehicle);
    nativePush64(v.a);
    nativePush64(v.b);
    return (nativeCall()[0] & 0xFF) != 0;
}

// ============================================================================================
//  unloadHandlerRegister
// ============================================================================================
namespace unload_handlers {
std::mutex g_mu;
std::vector<void (*)()> g_list;

void add(void (*handler)()) {
    if (!handler)
        return;
    std::lock_guard<std::mutex> lk(g_mu);
    if (std::find(g_list.begin(), g_list.end(), handler) == g_list.end())
        g_list.push_back(handler);
}

void runAll() {
    std::vector<void (*)()> copy;
    {
        std::lock_guard<std::mutex> lk(g_mu);
        copy.swap(g_list);
    }
    for (auto fn : copy) {
        if (!fn)
            continue;
        try {
            fn();
        } catch (const std::exception &e) {
            char msg[256];
            std::snprintf(msg, sizeof msg, "[Kerosene] unload handler threw: %s", e.what());
            logLine(msg);
        } catch (...) {
            logLine("[Kerosene] unload handler threw");
        }
    }
}
}  // namespace unload_handlers

void vhUnloadHandlerRegister(HMODULE, void (*handler)()) {
    unload_handlers::add(handler);
}

// ============================================================================================
//  patternFind & audio*
// ============================================================================================

void *vhPatternFind(const char *pattern, int *count) {
    if (count)
        *count = 0;
    if (!pattern || !*pattern)
        return nullptr;
    const uintptr_t found = pv_find_pattern(pattern, count);
    return found ? reinterpret_cast<void *>(found) : nullptr;
}

int vhAudioPlay(const wchar_t *path, float volume, BOOL loop) {
    const std::string p = wideToUnixPath(path);
    return p.empty() ? 0 : pv_audio_play(p.c_str(), volume, loop ? 1 : 0);
}

int vhAudioPlayAt(const wchar_t *path, Vector3 pos, float range, float volume, BOOL loop) {
    if (!(range > 0.0f))
        return 0;
    const std::string p = wideToUnixPath(path);
    return p.empty() ? 0 : pv_audio_play_at(p.c_str(), pos.x, pos.y, pos.z, range, volume, loop ? 1 : 0);
}

BOOL vhAudioStop(int id) {
    return pv_audio_stop(id) ? TRUE : FALSE;
}

BOOL vhAudioVolume(int id, float volume) {
    return pv_audio_volume(id, volume) ? TRUE : FALSE;
}

int vhAudioPlaying(int id) {
    return pv_audio_playing(id);
}

BOOL vhAudioMove(int id, Vector3 pos) {
    return pv_audio_move(id, pos.x, pos.y, pos.z) ? TRUE : FALSE;
}

// ============================================================================================
//  Radio stations (title 1.0.2.1; contracts verified in plaza-radio/src/title.rs)
// ============================================================================================
namespace radio {
constexpr uintptr_t kManagerGlobal = 0xAB5CDF8u;
constexpr uintptr_t kLockObj = 0xAAD44E0u;
constexpr uintptr_t kLockFn = 0x4B40u;
constexpr uintptr_t kUnlockFn = 0x4D9DAB0u;
constexpr uintptr_t kAllocFn = 0x4F97130u;
constexpr uintptr_t kCtorFn = 0x1984410u;
constexpr uintptr_t kInitFn = 0x242ECB0u;
constexpr uintptr_t kLabelLookupFn = 0x4FFE10u;

constexpr size_t kTableOff = 0x40u;
constexpr size_t kCountOff = 0x840u;
constexpr size_t kUnlockedOff = 0x964u;
constexpr size_t kChangedOff = 0x978u;
constexpr size_t kTableCap = 256u;
constexpr size_t kStockCount = 141u;
constexpr size_t kStockUnlocked = 22u;
constexpr uint32_t kWkttKey = 0x8AA15692u;
constexpr uint32_t kSilentTemplateKey = 0xC774FDE1u;

constexpr uint64_t kGetNumUnlocked = 0xAF1FE2180E9DF134ull;
constexpr uint64_t kGetPlayerIdx = 0x3F95236C1750883Bull;
constexpr uint64_t kGetStationName = 0xFB9357464D7135EAull;

constexpr uint8_t kSigLock[] = {0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x8B, 0x69, 0x1C, 0x48};
constexpr uint8_t kSigUnlock[] = {0x48, 0x8B, 0x01, 0xFF, 0x49, 0x10, 0x75, 0x2A, 0x49, 0xB8, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF};
constexpr uint8_t kSigAlloc[] = {0xBA, 0x10, 0x00, 0x00, 0x00, 0xE9, 0x36, 0x50, 0xE0, 0xFF};
constexpr uint8_t kSigCtor[] = {0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x38, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x20, 0x48, 0x89, 0xD7, 0x48, 0x89, 0xCE, 0xE8};
constexpr uint8_t kSigInit[] = {0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0x80, 0x00, 0x00, 0x00, 0xC5, 0xF9, 0x7F, 0x7C, 0x24, 0x70, 0xC5};
constexpr uint8_t kSigLabel[] = {0x56, 0x48, 0x83, 0xEC, 0x20, 0x89, 0xC8, 0xF7, 0xD0, 0xA9, 0xFF, 0xFF, 0x3F, 0x00};

using LockFn = void(__fastcall *)(uintptr_t);
using AllocFn = uintptr_t(__fastcall *)(size_t);
using CtorFn = void(__fastcall *)(uintptr_t, uintptr_t);
using InitFn = void(__fastcall *)(uintptr_t);
using LabelFn = uintptr_t(__fastcall *)(uintptr_t, uint32_t, uintptr_t, uintptr_t);

struct TextObj {
    uintptr_t vtable;
    uintptr_t text;
};

struct StationEntry {
    uint32_t hash = 0;
    uintptr_t manager = 0;
    uintptr_t stationPtr = 0;
    uint32_t slot = 0;
    uint32_t origTotal = 0;
    uint32_t origUnlocked = 0;
    std::vector<uint64_t> origTable;
    std::vector<uint64_t> pubTable;
    std::string utf8Name;
    std::u16string utf16Name;
    std::mutex labelMu;
    std::atomic<bool> hasLabel{false};
    bool isUtf16 = false;
    TextObj labelObj{};
    uint8_t desc[80]{};
};

struct BusyGuard {
    std::atomic<int> &n;
    explicit BusyGuard(std::atomic<int> &c) : n(c) { n.fetch_add(1, std::memory_order_acq_rel); }
    ~BusyGuard() { n.fetch_sub(1, std::memory_order_acq_rel); }
};

std::mutex g_mu;      // serializes add/remove/shutdown (may span RadioLock and detour install)
std::mutex g_listMu;  // leaf lock for g_stations only (never held across title/host calls)
std::vector<StationEntry *> g_stations;
std::atomic<bool> g_hasStation{false};
int g_supported = 0;  // 0 unchecked, 1 yes, -1 no

alignas(8) uintptr_t g_labelOrig = 0;
uint64_t g_labelHandle = 0;
int g_labelKind = 0;
bool g_labelInstalled = false;
std::atomic<bool> g_labelOn{false};
std::atomic<int> g_labelBusy{0};
std::atomic<bool> g_labelLogged{false};

std::u16string utf8ToUtf16(const std::string &s) {
    std::u16string out;
    size_t i = 0;
    while (i < s.size()) {
        uint32_t cp = 0;
        const uint8_t b0 = uint8_t(s[i]);
        if (b0 < 0x80) {
            cp = b0;
            i += 1;
        } else if ((b0 & 0xE0) == 0xC0 && i + 1 < s.size()) {
            cp = ((b0 & 0x1F) << 6) | (uint8_t(s[i + 1]) & 0x3F);
            i += 2;
        } else if ((b0 & 0xF0) == 0xE0 && i + 2 < s.size()) {
            cp = ((b0 & 0x0F) << 12) | ((uint8_t(s[i + 1]) & 0x3F) << 6) | (uint8_t(s[i + 2]) & 0x3F);
            i += 3;
        } else if ((b0 & 0xF8) == 0xF0 && i + 3 < s.size()) {
            cp = ((b0 & 0x07) << 18) | ((uint8_t(s[i + 1]) & 0x3F) << 12) | ((uint8_t(s[i + 2]) & 0x3F) << 6) |
                 (uint8_t(s[i + 3]) & 0x3F);
            i += 4;
        } else {
            cp = '?';
            i += 1;
        }
        if (cp <= 0xFFFF) {
            out.push_back(char16_t(cp));
        } else {
            cp -= 0x10000;
            out.push_back(char16_t(0xD800 + (cp >> 10)));
            out.push_back(char16_t(0xDC00 + (cp & 0x3FF)));
        }
    }
    return out;
}

// Validates the title's WKTT localized text object contract and detects UTF-8 vs UTF-16
// across all title locales (including CJK/Cyrillic/Korean), matching plaza-radio/src/station_label.rs.
// Kept free of C++ RAII locals because rdVal/rdMem run under PV_TRY.
bool probeWkttLabel(uintptr_t obj, uintptr_t *outVtable, bool *outIsUtf16) {
    const uintptr_t base = titleBase();
    if (!base || obj < 0x10000ull)
        return false;
    const uintptr_t end = base + kImage1021;
    uintptr_t vtable = 0, getter = 0, text = 0;
    if (!rdVal(obj, &vtable) || vtable < base || vtable + 16 > end)
        return false;
    if (!rdVal(vtable + 8, &getter) || getter < base || getter >= end)
        return false;
    if (!rdVal(obj + 8, &text) || text < 0x10000ull)
        return false;

    static constexpr std::string_view kUtf8Names[] = {
        "WKTT",
        "NSLV",
        "WKTT (Sabemos la verdad)",
        "~fo|FontName=$font7~WKTT~fo~",
        "\xE6\xB4\x9E\xE8\x8B\xA5\xE8\xA7\x82\xE7\x81\xAB",  // 洞若观火
        "\xE7\x9C\x9F\xE7\x9B\xB8\xE5\xA4\xA7\xE6\x8F\xAD\xE7\xA7\x98",  // 真相大揭秘
    };
    static constexpr std::u16string_view kUtf16Names[] = {
        u"WKTT",
        u"NSLV",
        u"WKTT (Sabemos la verdad)",
        u"~fo|FontName=$font7~WKTT~fo~",
        u"\u6D1E\u82E5\u89C2\u706B",
        u"\u771F\u76F8\u5927\u63ED\u79D8",
    };

    char utf8Buf[128];
    size_t utf8Len = 0;
    for (; utf8Len < sizeof utf8Buf; ++utf8Len) {
        uint8_t b = 0;
        if (!rdVal(text + utf8Len, &b))
            return false;
        if (b == 0)
            break;
        utf8Buf[utf8Len] = char(b);
    }
    const std::string_view utf8View(utf8Buf, utf8Len);
    for (std::string_view name : kUtf8Names) {
        if (utf8View == name) {
            *outVtable = vtable;
            *outIsUtf16 = false;
            return true;
        }
    }

    char16_t utf16Buf[128];
    size_t utf16Len = 0;
    for (; utf16Len < std::size(utf16Buf); ++utf16Len) {
        uint16_t w = 0;
        if (!rdVal(text + utf16Len * 2, &w))
            return false;
        if (w == 0)
            break;
        utf16Buf[utf16Len] = char16_t(w);
    }
    const std::u16string_view utf16View(utf16Buf, utf16Len);
    for (std::u16string_view name : kUtf16Names) {
        if (utf16View == name) {
            *outVtable = vtable;
            *outIsUtf16 = true;
            return true;
        }
    }
    return false;
}

uintptr_t applyLabel(StationEntry *matched, uintptr_t res) {
    if (matched->hasLabel.load(std::memory_order_acquire))
        return reinterpret_cast<uintptr_t>(&matched->labelObj);

    std::lock_guard<std::mutex> lk(matched->labelMu);
    if (matched->hasLabel.load(std::memory_order_relaxed))
        return reinterpret_cast<uintptr_t>(&matched->labelObj);

    uintptr_t vtable = 0;
    bool isUtf16 = false;
    if (!probeWkttLabel(res, &vtable, &isUtf16)) {
        if (!g_labelLogged.exchange(true, std::memory_order_acq_rel))
            logLine("[Kerosene] radio: label hook fired but WKTT text contract did not match");
        return res;
    }

    matched->isUtf16 = isUtf16;
    matched->labelObj.vtable = vtable;
    matched->labelObj.text = isUtf16
                                 ? reinterpret_cast<uintptr_t>(matched->utf16Name.c_str())
                                 : reinterpret_cast<uintptr_t>(matched->utf8Name.c_str());
    matched->hasLabel.store(true, std::memory_order_release);
    if (!g_labelLogged.exchange(true, std::memory_order_acq_rel))
        logLine(isUtf16 ? "[Kerosene] radio: label hook active (UTF-16)" : "[Kerosene] radio: label hook active (UTF-8)");
    return reinterpret_cast<uintptr_t>(&matched->labelObj);
}

uintptr_t __fastcall labelDetour(uintptr_t self, uint32_t key, uintptr_t a3, uintptr_t a4) {
    BusyGuard busy(g_labelBusy);
    const auto orig = reinterpret_cast<LabelFn>(__atomic_load_n(&g_labelOrig, __ATOMIC_ACQUIRE));
    if (!orig)
        return 0;
    if (!g_labelOn.load(std::memory_order_acquire))
        return orig(self, key, a3, a4);

    StationEntry *matched = nullptr;
    {
        std::lock_guard<std::mutex> lk(g_listMu);
        for (StationEntry *e : g_stations) {
            if (e && e->hash == key) {
                matched = e;
                break;
            }
        }
    }
    if (!matched)
        return orig(self, key, a3, a4);

    const uintptr_t res = orig(self, kWkttKey, a3, a4);
    if (!res)
        return 0;
    return applyLabel(matched, res);
}

bool supported() {
    if (g_supported)
        return g_supported > 0;
    const uintptr_t b = titleBase();
    const unsigned mask =
        (isBuild1021() ? 0u : 1u << 0) |
        (matchBytes(b + kLockFn, kSigLock, sizeof kSigLock) ? 0u : 1u << 1) |
        (matchBytes(b + kUnlockFn, kSigUnlock, sizeof kSigUnlock) ? 0u : 1u << 2) |
        (matchBytes(b + kAllocFn, kSigAlloc, sizeof kSigAlloc) ? 0u : 1u << 3) |
        (matchBytes(b + kCtorFn, kSigCtor, sizeof kSigCtor) ? 0u : 1u << 4) |
        (matchBytes(b + kInitFn, kSigInit, sizeof kSigInit) ? 0u : 1u << 5) |
        (matchBytesOrHooked(b + kLabelLookupFn, kSigLabel, sizeof kSigLabel) ? 0u : 1u << 6) |
        (nativeExists(kGetNumUnlocked) ? 0u : 1u << 7) |
        (nativeExists(kGetPlayerIdx) ? 0u : 1u << 8) |
        (nativeExists(kGetStationName) ? 0u : 1u << 9);
    const bool ok = mask == 0;
    g_supported = ok ? 1 : -1;
    if (!ok) {
        char msg[128];
        std::snprintf(msg, sizeof msg, "[Kerosene] radio: title 1.0.2.1 radio contracts did not match (mask=0x%X); disabled", mask);
        logLine(msg);
    }
    return ok;
}

bool ensureLabelHook() {
    if (g_labelInstalled) {
        g_labelOn.store(true, std::memory_order_release);
        return true;
    }
    const uintptr_t target = titleBase() + kLabelLookupFn;
    // Validate the full 14-byte function signature (or 5-byte hook + 9-byte original tail),
    // then pass expected_len = 5 to DetoursApi::install so we chain cleanly with other ABI 1.6 mods.
    if (!matchBytesOrHooked(target, kSigLabel, sizeof kSigLabel)) {
        logLine("[Kerosene] radio: label lookup signature mismatch; refusing to add station");
        return false;
    }
    uint64_t handle = 0;
    int kind = 0;
    const int rc = pv_detour_install(target, kSigLabel, 5,
                                     reinterpret_cast<uintptr_t>(&labelDetour),
                                     &g_labelOrig, &handle, &kind);
    if (rc != 0) {
        char msg[160];
        std::snprintf(msg, sizeof msg, "[Kerosene] radio: label hook install failed (rc=%d); refusing to add station", rc);
        logLine(msg);
        return false;
    }
    g_labelHandle = handle;
    g_labelKind = kind;
    g_labelInstalled = true;
    g_labelOn.store(true, std::memory_order_release);
    return true;
}

void removeLabelHook() {
    g_labelOn.store(false, std::memory_order_release);
    if (!g_labelInstalled)
        return;
    pv_detour_remove(titleBase() + kLabelLookupFn, g_labelHandle, g_labelKind);
    g_labelInstalled = false;
    g_labelHandle = 0;
    g_labelKind = 0;
    for (int i = 0; i < 500 && g_labelBusy.load(std::memory_order_acquire) > 0; ++i)
        Sleep(1);
}

// ---- Radio wheel icon & metadata UI binding (title 1.0.2.1; contracts from plaza-radio) ----
namespace wheel {
constexpr uintptr_t kLayoutFn = 0x530d5e0u;
constexpr uintptr_t kLayoutCallSite = 0x530d3f2u;
constexpr uintptr_t kLayoutRegistry = 0x530d61du;
constexpr uintptr_t kWidgetUpdateFn = 0x22b8850u;
constexpr uintptr_t kWidgetSetTextFn = 0xb84d20u;
constexpr uintptr_t kWheelOpenFn = 0x12ac20u;
constexpr uintptr_t kPauseMgrGlobal = 0x999abd8u;
constexpr uintptr_t kPauseVtableGetter = 0x4df8430u;

constexpr uintptr_t kTextVtable = 0x61a2c90u;
constexpr uintptr_t kImageVtable = 0x619dba0u;
constexpr uintptr_t kListVtable = 0x631b060u;
constexpr uintptr_t kViewportVtable = 0x6311690u;

constexpr uint32_t kScreenHash = 0x2c790e9cu;
constexpr uint32_t kMediaName = 0xf73ec61au;
constexpr uint32_t kSongName = 0x9809dd82u;
constexpr uint32_t kArtistName = 0x9cd9cb41u;
constexpr uint32_t kListName = 0x01d5b133u;
constexpr uint32_t kImageName = 0xfdfa48e7u;
constexpr uint32_t kPropText = 0xb5a7cd47u;
constexpr uint32_t kPropRaw = 0x6844ca32u;

constexpr uint8_t kSigLayout[] = {0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b};
constexpr uint8_t kSigLayoutCall[] = {0x48, 0x89, 0xf1, 0xe8, 0xe6, 0x01, 0x00, 0x00};
constexpr uint8_t kSigLayoutReg[] = {0x48, 0x8b, 0x86, 0xe8, 0x12, 0x00, 0x00, 0x48, 0x8b, 0x0c, 0xf8};
constexpr uint8_t kSigWidgetUpdate[] = {0x56, 0x48, 0x83, 0xec, 0x30, 0x8b, 0x02, 0x3d, 0x31, 0xca, 0x44, 0x68};
constexpr uint8_t kSigWidgetSetText[] = {0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0xe8, 0x23, 0x03, 0x00, 0x00};
constexpr uint8_t kSigWheelOpen[] = {
    0x48, 0x8b, 0x05, 0xb1, 0xff, 0x86, 0x09, 0x0f, 0xb7, 0x50, 0x28, 0x41, 0xb8,
    0x9c, 0x0e, 0x79, 0x2c, 0x48, 0x8b, 0x48, 0x20, 0xe9, 0x76, 0xdb, 0xfb, 0xff,
};
constexpr uint8_t kSigPauseGetter[] = {0x48, 0x8d, 0x41, 0x18, 0xc3};

using LayoutFn = uintptr_t(__fastcall *)(uintptr_t, uintptr_t, uintptr_t, uintptr_t);
using WidgetUpdateFn = void(__fastcall *)(uintptr_t, const uint32_t *);
using WidgetSetTextFn = void(__fastcall *)(uintptr_t, const char *);
using WheelOpenFn = uint64_t(__fastcall *)();

struct Rect {
    float x = 0, y = 0, w = 0, h = 0;
};
struct Tile {
    Rect rect{};
    Rect clip{};
    bool selected = false;
    bool visible = false;
    uint64_t atMs = 0;
};
struct Registry {
    uintptr_t context = 0;
    uintptr_t slots = 0;
    size_t count = 0;
    int fields[3] = {-1, -1, -1};  // MEDIA, SONG, ARTIST
    int list = -1;
    std::vector<int> images;
};
struct WrittenText {
    bool active = false;
    uintptr_t context = 0;
    uintptr_t slots = 0;
    size_t index = 0;
    uintptr_t widget = 0;
    std::string original;
    std::string value;
};

alignas(8) uintptr_t g_layoutOrig = 0;
uint64_t g_layoutHandle = 0;
int g_layoutKind = 0;
bool g_layoutInstalled = false;
std::atomic<bool> g_layoutOn{false};
std::atomic<int> g_layoutBusy{0};
int g_wheelSupported = 0;  // 0 unchecked, 1 yes, -1 no

std::atomic<size_t> g_ordinal{0};
std::atomic<bool> g_wheelOpen{false};
std::atomic<bool> g_paused{false};
std::atomic<bool> g_powered{false};

std::mutex g_uiMu;
std::string g_stationName = "KERO Radio";
std::string g_songTitle;

std::mutex g_regMu;
bool g_hasPublished = false;
Registry g_published;
Tile g_lastTile;

thread_local bool t_inLayout = false;
thread_local bool t_hasCache = false;
thread_local Registry t_cache;
thread_local WrittenText t_written[3];

struct ReentryGuard {
    bool &flag;
    explicit ReentryGuard(bool &f) : flag(f) { flag = true; }
    ~ReentryGuard() { flag = false; }
};

bool matchLayoutSite(uintptr_t addr) {
    uint8_t buf[8] = {};
    if (!rdMem(addr, buf, sizeof buf))
        return false;
    if (std::memcmp(buf, kSigLayout, sizeof kSigLayout) == 0)
        return true;
    // Another ABI 1.6 detour on this 7-byte prologue leaves byte 7 (0x8b) intact.
    return (buf[0] == 0xE9 || buf[0] == 0xFF) && buf[7] == kSigLayout[7];
}

bool supported() {
    if (g_wheelSupported)
        return g_wheelSupported > 0;
    const uintptr_t b = titleBase();
    uintptr_t updateSlot = 0;
    const bool ok = isBuild1021() &&
                    matchLayoutSite(b + kLayoutFn) &&
                    matchBytes(b + kLayoutCallSite, kSigLayoutCall, sizeof kSigLayoutCall) &&
                    matchBytes(b + kLayoutRegistry, kSigLayoutReg, sizeof kSigLayoutReg) &&
                    matchBytesOrHooked(b + kWidgetUpdateFn, kSigWidgetUpdate, sizeof kSigWidgetUpdate) &&
                    matchBytes(b + kWidgetSetTextFn, kSigWidgetSetText, sizeof kSigWidgetSetText) &&
                    matchBytes(b + kWheelOpenFn, kSigWheelOpen, sizeof kSigWheelOpen) &&
                    matchBytes(b + kPauseVtableGetter, kSigPauseGetter, sizeof kSigPauseGetter) &&
                    rdVal(b + kTextVtable + 0x168, &updateSlot) && updateSlot == b + kWidgetUpdateFn;
    g_wheelSupported = ok ? 1 : -1;
    return ok;
}

bool readRect(uintptr_t widget, Rect *out) {
    float f[4] = {};
    if (!rdMem(widget + 0x118, f, sizeof f))
        return false;
    for (float v : f)
        if (!std::isfinite(v) || std::fabs(v) >= 100000.0f)
            return false;
    out->w = f[0];
    out->h = f[1];
    out->x = f[2];
    out->y = f[3];
    return true;
}

bool normalizeRect(const Rect &in, const Rect &root, Rect *out) {
    if (!(root.w > 0.0f && root.h > 0.0f && in.w > 0.0f && in.h > 0.0f))
        return false;
    out->x = in.x / root.w;
    out->y = in.y / root.h;
    out->w = in.w / root.w;
    out->h = in.h / root.h;
    return true;
}

uintptr_t getWidget(const Registry &r, int index, uintptr_t classRva, uint32_t expectedName) {
    if (index < 0 || size_t(index) >= r.count)
        return 0;
    uintptr_t w = 0, vt = 0;
    uint32_t screen = 0, idx = 0, name = 0;
    if (!rdVal(r.slots + size_t(index) * 8, &w) || w < 0x10000ull)
        return 0;
    if (!rdVal(w, &vt) || vt != titleBase() + classRva)
        return 0;
    if (!rdVal(w + 0x80, &screen) || screen != kScreenHash)
        return 0;
    if (!rdVal(w + 0x130, &idx) || idx != uint32_t(index))
        return 0;
    if (!rdVal(w + 0x134, &name) || name != expectedName)
        return 0;
    return w;
}

bool isVisible(uintptr_t w, uintptr_t root) {
    for (int i = 0; i < 64; ++i) {
        uint8_t vis = 0;
        if (!rdVal(w + 0x155, &vis) || vis != 1)
            return false;
        if (w == root)
            return true;
        uintptr_t parent = 0;
        if (!rdVal(w + 0x70, &parent) || parent < 0x10000ull)
            return false;
        w = parent;
    }
    return false;
}

bool computeTile(const Registry &r, Tile *out) {
    const uintptr_t list = getWidget(r, r.list, kListVtable, kListName);
    if (!list)
        return false;
    uint32_t cells = 0;
    if (!rdVal(list + 0x1c4, &cells) || cells < 25 || cells > 258)
        return false;
    uintptr_t viewport = 0, vpVt = 0;
    if (!rdVal(list + 0x70, &viewport) || viewport < 0x10000ull ||
        !rdVal(viewport, &vpVt) || vpVt != titleBase() + kViewportVtable)
        return false;
    Rect clip{}, scroll{}, root{};
    if (!readRect(viewport, &clip) || !readRect(list, &scroll) || !readRect(r.context + 0x18, &root))
        return false;
    const float center = clip.x + clip.w * 0.5f;
    std::vector<std::pair<float, Tile>> custom;
    custom.reserve(4);
    for (int index : r.images) {
        const uintptr_t w = getWidget(r, index, kImageVtable, kImageName);
        if (!w)
            continue;
        uint64_t tex = 0;
        if (!rdVal(w + 0x178, &tex) || tex != 0)
            continue;
        uintptr_t content = 0, cell = 0, cellParent = 0;
        if (!rdVal(w + 0x70, &content) || content < 0x10000ull ||
            !rdVal(content + 0x70, &cell) || cell < 0x10000ull ||
            !rdVal(cell + 0x70, &cellParent) || cellParent != list)
            continue;
        Rect raw{};
        if (!readRect(content, &raw))
            continue;
        Rect rect = raw;
        rect.x += scroll.x - clip.x;
        rect.y += scroll.y - clip.y;
        Tile t{};
        if (!normalizeRect(rect, root, &t.rect) || !normalizeRect(clip, root, &t.clip))
            continue;
        t.selected = std::fabs(rect.x + rect.w * 0.5f - center) < 2.0f;
        t.visible = isVisible(w, r.context + 0x18);
        t.atMs = GetTickCount64();
        custom.emplace_back(raw.x, t);
    }
    std::sort(custom.begin(), custom.end(), [](const auto &a, const auto &b) { return a.first < b.first; });
    const size_t ordinal = g_ordinal.load(std::memory_order_acquire);
    if (ordinal >= custom.size())
        return false;
    *out = custom[ordinal].second;
    return true;
}

bool readRegistryInfo(uintptr_t context, uintptr_t *outSlots, size_t *outCount) {
    uint32_t count = 0;
    uintptr_t slots = 0;
    if (!rdVal(context + 0x12e4, &count) || count == 0 || count > 4096 ||
        !rdVal(context + 0x12e8, &slots) || slots < 0x10000ull)
        return false;
    *outSlots = slots;
    *outCount = size_t(count);
    return true;
}

uintptr_t liveTextWidget(uintptr_t context, size_t index, uint32_t expectedName) {
    uintptr_t slots = 0;
    size_t count = 0;
    if (!readRegistryInfo(context, &slots, &count) || index >= count)
        return 0;
    uintptr_t w = 0, vt = 0;
    uint32_t screen = 0, idx = 0, name = 0;
    if (!rdVal(slots + index * 8, &w) || w < 0x10000ull)
        return 0;
    if (!rdVal(w, &vt) || vt != titleBase() + kTextVtable)
        return 0;
    if (!rdVal(w + 0x80, &screen) || screen != kScreenHash)
        return 0;
    if (!rdVal(w + 0x130, &idx) || idx != uint32_t(index))
        return 0;
    if (!rdVal(w + 0x134, &name) || name != expectedName)
        return 0;
    return w;
}

bool readWidgetText(uintptr_t widget, std::string *out) {
    uintptr_t p = 0;
    if (!rdVal(widget + 0x190, &p))
        return false;
    if (p == 0) {
        out->clear();
        return true;
    }
    if (p < 0x10000ull)
        return false;
    char buf[512];
    size_t n = 0;
    for (; n < sizeof buf - 1; ++n) {
        uint8_t b = 0;
        if (!rdVal(p + n, &b))
            return false;
        if (b == 0)
            break;
        buf[n] = char(b);
    }
    out->assign(buf, n);
    return true;
}

bool callWidgetUpdate(uintptr_t widget, uint32_t prop) {
    const uintptr_t fn = titleBase() + kWidgetUpdateFn;
    PV_TRY {
        reinterpret_cast<WidgetUpdateFn>(fn)(widget, &prop);
        return true;
    } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}

bool callWidgetSetText(uintptr_t widget, const char *utf8) {
    const uintptr_t fn = titleBase() + kWidgetSetTextFn;
    PV_TRY {
        reinterpret_cast<WidgetSetTextFn>(fn)(widget, utf8);
        return true;
    } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}

bool ensureFields(uintptr_t context, uintptr_t slots, size_t count) {
    uintptr_t first = 0;
    uint32_t screen = 0;
    if (!rdVal(slots, &first) || first < 0x10000ull || !rdVal(first + 0x80, &screen) || screen != kScreenHash)
        return false;
    static constexpr uint32_t kNames[3] = {kMediaName, kSongName, kArtistName};
    if (t_hasCache && t_cache.context == context && t_cache.slots == slots && t_cache.count == count) {
        bool valid = true;
        for (int i = 0; i < 3; ++i) {
            if (t_cache.fields[i] >= 0 && !getWidget(t_cache, t_cache.fields[i], kTextVtable, kNames[i])) {
                valid = false;
                break;
            }
        }
        if (valid && t_cache.fields[0] >= 0)
            return true;
    }
    Registry r{};
    r.context = context;
    r.slots = slots;
    r.count = count;
    const uintptr_t b = titleBase();
    for (size_t i = 0; i < count; ++i) {
        uintptr_t w = 0, vt = 0;
        uint32_t sc = 0, idx = 0, name = 0;
        if (!rdVal(slots + i * 8, &w) || w < 0x10000ull)
            continue;
        if (!rdVal(w + 0x80, &sc) || sc != kScreenHash || !rdVal(w + 0x130, &idx) || idx != uint32_t(i))
            continue;
        if (!rdVal(w, &vt) || !rdVal(w + 0x134, &name))
            continue;
        if (vt == b + kTextVtable) {
            for (int f = 0; f < 3; ++f) {
                if (name == kNames[f]) {
                    if (r.fields[f] >= 0)
                        return false;
                    r.fields[f] = int(i);
                }
            }
        } else if (vt == b + kListVtable && name == kListName) {
            r.list = int(i);
        } else if (vt == b + kImageVtable && name == kImageName) {
            r.images.push_back(int(i));
        }
    }
    if (r.fields[0] < 0)
        return false;
    t_cache = r;
    t_hasCache = true;
    if (g_regMu.try_lock()) {
        g_published = r;
        g_hasPublished = true;
        g_regMu.unlock();
    }
    return true;
}

bool bindField(uintptr_t context, int index, uint32_t expectedName, int slotIdx, const std::string &val) {
    if (index < 0)
        return false;
    const uintptr_t widget = liveTextWidget(context, size_t(index), expectedName);
    if (!widget)
        return false;
    std::string origText;
    if (!readWidgetText(widget, &origText))
        return false;
    if (origText == val)
        return true;
    if (!callWidgetUpdate(widget, kPropText) || liveTextWidget(context, size_t(index), expectedName) != widget)
        return false;
    if (!callWidgetSetText(widget, val.c_str()) || liveTextWidget(context, size_t(index), expectedName) != widget)
        return false;
    uintptr_t slots = 0;
    size_t count = 0;
    if (readRegistryInfo(context, &slots, &count)) {
        WrittenText &prev = t_written[slotIdx];
        std::string keepOrig = origText;
        if (prev.active && prev.context == context && prev.slots == slots &&
            prev.index == size_t(index) && prev.widget == widget && prev.value == origText) {
            keepOrig = prev.original;
        }
        prev = {true, context, slots, size_t(index), widget, std::move(keepOrig), val};
    }
    callWidgetUpdate(widget, kPropRaw);
    return true;
}

void clearWritten(uintptr_t context) {
    static constexpr uint32_t kNames[3] = {kMediaName, kSongName, kArtistName};
    uintptr_t curSlots = 0;
    size_t curCount = 0;
    const bool haveReg = readRegistryInfo(context, &curSlots, &curCount);
    for (int f = 0; f < 3; ++f) {
        WrittenText entry = std::move(t_written[f]);
        t_written[f] = {};
        if (!entry.active || !haveReg)
            continue;
        if (entry.context != context || curSlots != entry.slots ||
            liveTextWidget(context, entry.index, kNames[f]) != entry.widget)
            continue;
        std::string cur;
        if (!readWidgetText(entry.widget, &cur) || cur != entry.value)
            continue;
        if (kNames[f] == kSongName && entry.value == "OFF")
            continue;
        const char *restore = (kNames[f] == kMediaName) ? entry.original.c_str() : " ";
        if (callWidgetSetText(entry.widget, restore) && liveTextWidget(context, entry.index, kNames[f]) == entry.widget)
            callWidgetUpdate(entry.widget, kPropRaw);
    }
}

void refresh(uintptr_t context) {
    uintptr_t slots = 0;
    size_t count = 0;
    if (!readRegistryInfo(context, &slots, &count))
        return;
    if (!ensureFields(context, slots, count))
        return;
    Tile tile{};
    const bool gotTile = computeTile(t_cache, &tile);
    if (g_regMu.try_lock()) {
        g_lastTile = gotTile ? tile : Tile{};
        g_regMu.unlock();
    }
    if (!gotTile || !tile.selected) {
        clearWritten(context);
        return;
    }
    std::string stationName = "KERO Radio";
    std::string songTitle;
    if (g_uiMu.try_lock()) {
        stationName = g_stationName;
        songTitle = g_songTitle;
        g_uiMu.unlock();
    }
    const bool powered = g_powered.load(std::memory_order_acquire);
    if (!bindField(context, t_cache.fields[0], kMediaName, 0, stationName))
        return;
    if (t_cache.fields[1] >= 0) {
        const std::string line = powered ? (songTitle.empty() ? std::string(" ") : songTitle) : std::string("OFF");
        bindField(context, t_cache.fields[1], kSongName, 1, line);
    }
    if (t_cache.fields[2] >= 0)
        bindField(context, t_cache.fields[2], kArtistName, 2, " ");
}

uintptr_t __fastcall layoutDetour(uintptr_t context, uintptr_t a2, uintptr_t a3, uintptr_t a4) {
    BusyGuard busy(g_layoutBusy);
    const auto orig = reinterpret_cast<LayoutFn>(__atomic_load_n(&g_layoutOrig, __ATOMIC_ACQUIRE));
    if (!orig)
        return 0;
    if (g_layoutOn.load(std::memory_order_acquire) && !t_inLayout && context >= 0x10000ull) {
        ReentryGuard rg(t_inLayout);
        refresh(context);
    }
    return orig(context, a2, a3, a4);
}

bool ensureLayoutHook() {
    if (g_layoutInstalled) {
        g_layoutOn.store(true, std::memory_order_release);
        return true;
    }
    if (!supported())
        return false;
    const uintptr_t target = titleBase() + kLayoutFn;
    uint64_t handle = 0;
    int kind = 0;
    const int rc = pv_detour_install(target, kSigLayout, 7,
                                     reinterpret_cast<uintptr_t>(&layoutDetour),
                                     &g_layoutOrig, &handle, &kind);
    if (rc != 0) {
        char msg[160];
        std::snprintf(msg, sizeof msg, "[Kerosene] radio: wheel layout hook install failed (rc=%d); icon/track HUD disabled", rc);
        logLine(msg);
        return false;
    }
    g_layoutHandle = handle;
    g_layoutKind = kind;
    g_layoutInstalled = true;
    g_layoutOn.store(true, std::memory_order_release);
    logLine("[Kerosene] radio: wheel icon & track HUD hook installed");
    return true;
}

void removeLayoutHook() {
    g_layoutOn.store(false, std::memory_order_release);
    g_wheelOpen.store(false, std::memory_order_release);
    if (g_layoutInstalled) {
        pv_detour_remove(titleBase() + kLayoutFn, g_layoutHandle, g_layoutKind);
        g_layoutInstalled = false;
        g_layoutHandle = 0;
        g_layoutKind = 0;
        for (int i = 0; i < 500 && g_layoutBusy.load(std::memory_order_acquire) > 0; ++i)
            Sleep(1);
    }
    std::lock_guard<std::mutex> lk(g_regMu);
    g_hasPublished = false;
    g_published = {};
    g_lastTile = {};
}

bool callWheelOpenGuarded(uintptr_t fn) {
    PV_TRY {
        return (reinterpret_cast<WheelOpenFn>(fn)() & 0xFFu) != 0;
    } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}

bool readPaused() {
    const uintptr_t b = titleBase();
    uintptr_t mgr = 0, table = 0;
    uint16_t count = 0;
    if (!b || !rdVal(b + kPauseMgrGlobal, &mgr) || mgr < 0x10000ull ||
        !rdVal(mgr + 0x20, &table) || table < 0x10000ull ||
        !rdVal(mgr + 0x28, &count) || count == 0 || count > 1024)
        return false;
    bool paused = false;
    for (uint32_t key : {0x8646b488u, 0x01c46ad2u}) {
        size_t first = 0, end = count;
        while (first < end) {
            const size_t mid = first + (end - first) / 2;
            uint32_t k = 0;
            if (!rdVal(table + mid * 16, &k))
                return false;
            if (k < key)
                first = mid + 1;
            else
                end = mid;
        }
        uint32_t foundKey = 0;
        if (first == count || !rdVal(table + first * 16, &foundKey) || foundKey != key)
            continue;
        uintptr_t app = 0, vt = 0, getter = 0;
        uint8_t state = 0;
        if (!rdVal(table + first * 16 + 8, &app) || app < 0x10000ull ||
            !rdVal(app, &vt) || vt < 0x10000ull ||
            !rdVal(vt + 0x28, &getter) || getter != b + kPauseVtableGetter ||
            !rdVal(app + 0x3a, &state))
            return false;
        paused = paused || state >= 2;
    }
    return paused;
}

void tickState() {
    if (!g_layoutOn.load(std::memory_order_acquire))
        return;
    const uintptr_t b = titleBase();
    g_wheelOpen.store(b && callWheelOpenGuarded(b + kWheelOpenFn), std::memory_order_release);
    g_paused.store(readPaused(), std::memory_order_release);
}

void setStation(size_t ordinal, const std::string &name) {
    g_ordinal.store(ordinal, std::memory_order_release);
    std::lock_guard<std::mutex> lk(g_uiMu);
    g_stationName = name.empty() ? "KERO Radio" : name;
}

std::string formatSongTitle(const wchar_t *path) {
    std::string utf8 = wideToUnixPath(path);
    if (utf8.empty())
        return {};
    if (const size_t slash = utf8.rfind('/'); slash != std::string::npos)
        utf8.erase(0, slash + 1);
    if (const size_t dot = utf8.rfind('.'); dot != std::string::npos && dot > 0)
        utf8.erase(dot);
    // Truncate cleanly on a UTF-8 codepoint boundary to <= 191 bytes.
    if (utf8.size() > 191) {
        size_t end = 191;
        while (end > 0 && (uint8_t(utf8[end]) & 0xC0) == 0x80)
            --end;
        utf8.resize(end);
    }
    return utf8;
}

void setNowPlaying(uint32_t, const wchar_t *path, bool powered) {
    const bool prevPow = g_powered.exchange(powered, std::memory_order_acq_rel);
    if (!path && !prevPow && !powered)
        return;
    std::string title = path ? formatSongTitle(path) : std::string();
    std::lock_guard<std::mutex> lk(g_uiMu);
    if (g_songTitle != title)
        g_songTitle = std::move(title);
}

bool liveTileForOverlay(float *outRectClip) {
    if (!outRectClip || !g_layoutOn.load(std::memory_order_acquire) ||
        !g_wheelOpen.load(std::memory_order_acquire) || g_paused.load(std::memory_order_acquire))
        return false;
    Registry reg{};
    Tile fallback{};
    bool haveReg = false;
    if (g_regMu.try_lock()) {
        haveReg = g_hasPublished;
        if (haveReg)
            reg = g_published;
        fallback = g_lastTile;
        g_regMu.unlock();
    } else {
        return false;
    }
    Tile tile{};
    bool ok = haveReg && computeTile(reg, &tile);
    if (!ok && fallback.atMs != 0 && GetTickCount64() - fallback.atMs <= 200) {
        tile = fallback;
        ok = true;
    }
    if (!ok || !tile.visible)
        return false;
    outRectClip[0] = tile.rect.x;
    outRectClip[1] = tile.rect.y;
    outRectClip[2] = tile.rect.w;
    outRectClip[3] = tile.rect.h;
    outRectClip[4] = tile.clip.x;
    outRectClip[5] = tile.clip.y;
    outRectClip[6] = tile.clip.w;
    outRectClip[7] = tile.clip.h;
    return true;
}

// Decodes Kerosene's shipped 256x256 BC1 radio icon (mip 0 of kero_radio_icon.inl) into straight RGBA8.
void decodeIconRgba(uint8_t *outRgba) {
    if (!outRgba)
        return;
    static constexpr uint64_t kIcon[] = {
#include "kero_radio_icon.inl"
    };
    static_assert(std::size(kIcon) == 64 * 64 + 32 * 32, "256x256 + 128x128 BC1 blocks");
    auto unpack565 = [](uint32_t c, uint8_t rgb[3]) {
        const uint32_t r = (c >> 11) & 31u, g = (c >> 5) & 63u, b = c & 31u;
        rgb[0] = uint8_t((r << 3) | (r >> 2));
        rgb[1] = uint8_t((g << 2) | (g >> 4));
        rgb[2] = uint8_t((b << 3) | (b >> 2));
    };
    for (size_t by = 0; by < 64; ++by) {
        for (size_t bx = 0; bx < 64; ++bx) {
            const uint64_t blk = kIcon[by * 64 + bx];
            const uint32_t c0 = uint32_t(blk & 0xFFFFu);
            const uint32_t c1 = uint32_t((blk >> 16) & 0xFFFFu);
            const uint32_t idx = uint32_t(blk >> 32);
            uint8_t pal[4][4] = {};
            unpack565(c0, pal[0]);
            pal[0][3] = 255;
            unpack565(c1, pal[1]);
            pal[1][3] = 255;
            if (c0 > c1) {
                for (int k = 0; k < 3; ++k) {
                    pal[2][k] = uint8_t((2u * pal[0][k] + pal[1][k] + 1u) / 3u);
                    pal[3][k] = uint8_t((pal[0][k] + 2u * pal[1][k] + 1u) / 3u);
                }
                pal[2][3] = 255;
                pal[3][3] = 255;
            } else {
                for (int k = 0; k < 3; ++k) {
                    pal[2][k] = uint8_t((uint32_t(pal[0][k]) + pal[1][k]) / 2u);
                    pal[3][k] = 0;
                }
                pal[2][3] = 255;
                pal[3][3] = 0;
            }
            for (size_t p = 0; p < 16; ++p) {
                const uint32_t ci = (idx >> (2 * p)) & 3u;
                const size_t gx = bx * 4 + (p & 3u);
                const size_t gy = by * 4 + (p >> 2);
                std::memcpy(outRgba + (gy * 256 + gx) * 4, pal[ci], 4);
            }
        }
    }
}
}  // namespace wheel

struct RadioLock {
    uintptr_t base = 0;
    bool held = false;
    explicit RadioLock(uintptr_t b) : base(b) {
        PV_TRY {
            reinterpret_cast<LockFn>(base + kLockFn)(base + kLockObj);
            held = true;
        } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
            held = false;
        }
    }
    ~RadioLock() {
        if (!held)
            return;
        PV_TRY {
            reinterpret_cast<LockFn>(base + kUnlockFn)(base + kLockObj);
        } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        }
    }
};

uint32_t stationNow() {
    if (!vhshim_in_script() || !nativeExists(kGetPlayerIdx) || !nativeExists(kGetStationName))
        return 0;
    nativeInit(kGetPlayerIdx);
    const int idx = int(nativeCall()[0]);
    if (idx < 0 || idx >= 255)
        return 0;
    nativeInit(kGetStationName);
    nativePush64(uint64_t(uint32_t(idx)));
    return uint32_t(nativeCall()[0]);
}

bool restoreOne(StationEntry *e) {
    if (!e || !e->manager || !e->stationPtr)
        return false;
    const uintptr_t b = titleBase();
    if (!b)
        return false;
    RadioLock lk(b);
    if (!lk.held)
        return false;
    uintptr_t curMgr = 0;
    uint32_t curTotal = 0, curUnlocked = 0;
    if (!rdVal(b + kManagerGlobal, &curMgr) || curMgr != e->manager ||
        !rdVal(curMgr + kCountOff, &curTotal) || !rdVal(curMgr + kUnlockedOff, &curUnlocked))
        return false;
    if (curTotal != e->origTotal + 1 || curUnlocked != e->origUnlocked + 1)
        return false;
    std::vector<uint64_t> curTable(e->pubTable.size(), 0);
    if (!rdMem(curMgr + kTableOff, curTable.data(), curTable.size() * 8) || curTable != e->pubTable)
        return false;
    const uint8_t one = 1;
    wrMem(curMgr + kTableOff, e->origTable.data(), e->origTable.size() * 8);
    wrMem(curMgr + kCountOff, &e->origTotal, 4);
    wrMem(curMgr + kUnlockedOff, &e->origUnlocked, 4);
    wrMem(curMgr + kChangedOff, &one, 1);
    return true;
}

uintptr_t buildStationGuarded(uintptr_t b, uintptr_t descPtr) {
    PV_TRY {
        const uintptr_t stPtr = reinterpret_cast<AllocFn>(b + kAllocFn)(0x660);
        if (!stPtr)
            return 0;
        reinterpret_cast<CtorFn>(b + kCtorFn)(stPtr, descPtr);
        reinterpret_cast<InitFn>(b + kInitFn)(stPtr);
        return stPtr;
    } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        return 0;
    }
}

uint32_t add(const char *id, const char *name, const wchar_t *) {
    if (!id || !*id || !name || !*name || !vhshim_in_script() || !supported())
        return 0;
    const uint32_t hash = joaat(id);
    if (!hash)
        return 0;

    std::lock_guard<std::mutex> mu(g_mu);
    for (StationEntry *existing : g_stations)
        if (existing && existing->hash == hash)
            return hash;

    const uintptr_t b = titleBase();
    uintptr_t mgr = 0;
    if (!rdVal(b + kManagerGlobal, &mgr) || mgr < 0x10000ull)
        return 0;
    uint32_t total = 0, unlocked = 0;
    if (!rdVal(mgr + kCountOff, &total) || !rdVal(mgr + kUnlockedOff, &unlocked))
        return 0;
    if (total < kStockCount || unlocked < kStockUnlocked || unlocked > total || total + 1 > kTableCap)
        return 0;

    nativeInit(kGetNumUnlocked);
    if (int(nativeCall()[0]) != int(unlocked))
        return 0;
    nativeInit(kGetPlayerIdx);
    const int curIdx = int(nativeCall()[0]);
    if (curIdx >= int(unlocked) && curIdx != 255)
        return 0;

    // Install the label detour BEFORE publishing the station so we never expose an unnamed
    // station on the wheel if hooking is refused.
    const bool hookExisted = g_labelInstalled;
    if (!ensureLabelHook())
        return 0;
    auto rollbackHook = [&] {
        if (!hookExisted && g_stations.empty())
            removeLabelHook();
    };

    auto *entry = new StationEntry();
    entry->hash = hash;
    entry->utf8Name = name;
    entry->utf16Name = utf8ToUtf16(entry->utf8Name);
    bool haveTemplate = false;
    uint32_t maxOrder = 0;

    {
        RadioLock lk(b);
        if (!lk.held) {
            delete entry;
            rollbackHook();
            return 0;
        }
        uintptr_t mgr2 = 0;
        uint32_t t2 = 0, u2 = 0;
        if (!rdVal(b + kManagerGlobal, &mgr2) || mgr2 != mgr ||
            !rdVal(mgr + kCountOff, &t2) || t2 != total ||
            !rdVal(mgr + kUnlockedOff, &u2) || u2 != unlocked) {
            delete entry;
            rollbackHook();
            return 0;
        }
        entry->origTotal = total;
        entry->origUnlocked = unlocked;
        entry->origTable.assign(size_t(total) + 1, 0);
        if (!rdMem(mgr + kTableOff, entry->origTable.data(), entry->origTable.size() * 8)) {
            delete entry;
            rollbackHook();
            return 0;
        }
        for (uint32_t i = 0; i < total; ++i) {
            const uintptr_t st = uintptr_t(entry->origTable[i]);
            uintptr_t data = 0;
            uint8_t tag = 0;
            uint32_t flags = 0, key = 0, order = 0, tail = 0;
            if (!st || !rdVal(st + 0x360, &data) || !data ||
                !rdVal(data, &tag) || tag != 0x10 ||
                !rdVal(data + 1, &flags) || !rdVal(data + 8, &key) ||
                !rdVal(data + 12, &order)) {
                delete entry;
                rollbackHook();
                return 0;
            }
            if ((key == kWkttKey) != (i == 20) || (i == 20 && order != 22000)) {
                delete entry;
                rollbackHook();
                return 0;
            }
            if (key == hash) {
                delete entry;
                rollbackHook();
                return 0;
            }
            if (i < kStockUnlocked && (flags & 0x3C) != 0) {
                delete entry;
                rollbackHook();
                return 0;
            }
            if (i < unlocked && order > maxOrder)
                maxOrder = order;
            if (key == kSilentTemplateKey && (flags & 0x3C) == 0x10 && rdVal(data + 0x3C, &tail) && tail == 0) {
                if (rdMem(data, entry->desc, sizeof entry->desc)) {
                    const uint32_t newFlags = flags & ~0x3Cu;
                    std::memcpy(entry->desc + 1, &newFlags, 4);
                    std::memcpy(entry->desc + 8, &hash, 4);
                    haveTemplate = true;
                }
            }
        }
        if (!haveTemplate || maxOrder > UINT32_MAX - 1000u) {
            delete entry;
            rollbackHook();
            return 0;
        }
        const uint32_t newOrder = maxOrder + 1000u;
        std::memcpy(entry->desc + 12, &newOrder, 4);

        const uintptr_t stPtr = buildStationGuarded(b, reinterpret_cast<uintptr_t>(entry->desc));
        if (!stPtr) {
            // Note: kCtorFn may already have stored `entry->desc` inside a constructed object if
            // kInitFn faulted, so intentionally keep `entry` alive rather than freeing it.
            rollbackHook();
            return 0;
        }

        // Verify the table didn't move while constructing. `entry` is intentionally never freed
        // after `buildStationGuarded` because the constructed title station holds `&entry->desc`.
        std::vector<uint64_t> check(entry->origTable.size(), 0);
        if (!rdMem(mgr + kTableOff, check.data(), check.size() * 8) || check != entry->origTable) {
            rollbackHook();
            return 0;
        }

        entry->pubTable = entry->origTable;
        for (uint32_t i = total; i > unlocked; --i)
            entry->pubTable[i] = entry->pubTable[i - 1];
        entry->pubTable[unlocked] = uint64_t(stPtr);

        // Register before publishing into the title's table so the very first label lookup
        // sees `entry`. `entry` is intentionally kept leaked after `buildStationGuarded` so
        // concurrent title threads never dereference freed desc/label memory.
        {
            std::lock_guard<std::mutex> lk(g_listMu);
            g_stations.push_back(entry);
        }

        const uint32_t newTotal = total + 1;
        const uint32_t newUnlocked = unlocked + 1;
        const uint8_t one = 1;
        if (!wrMem(mgr + kTableOff, entry->pubTable.data(), entry->pubTable.size() * 8) ||
            !wrMem(mgr + kCountOff, &newTotal, 4) ||
            !wrMem(mgr + kUnlockedOff, &newUnlocked, 4)) {
            wrMem(mgr + kTableOff, entry->origTable.data(), entry->origTable.size() * 8);
            wrMem(mgr + kCountOff, &total, 4);
            wrMem(mgr + kUnlockedOff, &unlocked, 4);
            {
                std::lock_guard<std::mutex> lk(g_listMu);
                g_stations.erase(std::remove(g_stations.begin(), g_stations.end(), entry), g_stations.end());
            }
            rollbackHook();
            return 0;
        }
        wrMem(mgr + kChangedOff, &one, 1);
        entry->manager = mgr;
        entry->stationPtr = stPtr;
        entry->slot = unlocked;
    }

    g_hasStation.store(true, std::memory_order_release);
    wheel::setStation(entry->slot >= kStockUnlocked ? size_t(entry->slot - kStockUnlocked) : 0u, entry->utf8Name);
    wheel::ensureLayoutHook();
    logLine("[Kerosene] radio: added station onto the radio wheel");
    return hash;
}

BOOL remove(uint32_t hash) {
    if (!hash)
        return FALSE;
    std::lock_guard<std::mutex> mu(g_mu);
    auto it = std::find_if(g_stations.begin(), g_stations.end(),
                           [hash](const StationEntry *e) { return e && e->hash == hash; });
    if (it == g_stations.end())
        return FALSE;
    if (vhshim_stopping()) {
        // Never acquire the title's RadioLock during host teardown (a title thread may hold it).
        bool empty = false;
        {
            std::lock_guard<std::mutex> lk(g_listMu);
            g_stations.erase(it);
            empty = g_stations.empty();
        }
        if (empty) {
            g_hasStation.store(false, std::memory_order_release);
            wheel::removeLayoutHook();
            removeLabelHook();
        }
        return TRUE;
    }
    if (!restoreOne(*it)) {
        // Another mod modified the radio table after us: keep tracking the entry and keep the
        // label hook live so the station stays named on the wheel and can be reused if re-enabled.
        logLine("[Kerosene] radio: station table changed by another mod; keeping label active");
        return FALSE;
    }
    bool empty = false;
    {
        std::lock_guard<std::mutex> lk(g_listMu);
        g_stations.erase(it);
        empty = g_stations.empty();
    }
    if (empty) {
        g_hasStation.store(false, std::memory_order_release);
        wheel::removeLayoutHook();
        removeLabelHook();
    }
    return TRUE;
}

void shutdown() {
    // Do not acquire the title's RadioLock during host teardown (risks exit hang if a title
    // thread holds it); just remove our label/layout detours and drop tracking.
    std::lock_guard<std::mutex> mu(g_mu);
    {
        std::lock_guard<std::mutex> lk(g_listMu);
        g_stations.clear();
    }
    g_hasStation.store(false, std::memory_order_release);
    wheel::removeLayoutHook();
    removeLabelHook();
}
}  // namespace radio

uint32_t vhRadioStationAdd(const char *id, const char *name, const wchar_t *folder) {
    return radio::add(id, name, folder);
}
BOOL vhRadioStationRemove(uint32_t station) {
    return radio::remove(station);
}
BOOL vhRadioStationIcon(uint32_t, uint64_t) {
    return FALSE;  // keeps Symphony FM's icon on the wheel
}
BOOL vhRadioStationTune(uint32_t) {
    return FALSE;  // programmatic retune not ported on 1.0.2.1; getHookFeature("radioStationTune") == 0
}
uint32_t vhRadioStationNow() {
    return radio::stationNow();
}

// ============================================================================================
//  vehicleHandlingGet / Set / Reset & vehicleSirenTraffic (title 1.0.2.1; from ViceHook port)
// ============================================================================================
namespace handling {
constexpr uintptr_t kVehicleResolveRva = 0x00D35050u;
constexpr uint8_t kSigVehicleResolve[] = {0x56, 0x48, 0x83, 0xEC, 0x20, 0xE8, 0x76, 0x22, 0x70, 0xFF, 0x48, 0x85, 0xC0};

constexpr char kPatVehTrans[] =
    "89 C8 25 00 00 3E 00 3D 00 00 04 00 75 3A 81 E1 FF FF 01 00 0F AF 0D ? ? ? ? 48 8B 05 ? ? ? ? 83 C1 10 0F B7 04 48 48 3D FF FF 00 00 74 17 48 8B 0D ? ? ? ? 48 0F AF 81 08 01 00 00 48 03 81 00 01 00 00 C3 31 C0 C3 CC CC CC";
constexpr char kPatVehStore[] =
    "89 C8 25 00 00 3E 00 3D 00 00 04 00 75 3A 81 E1 FF FF 01 00 0F AF 0D ? ? ? ? 48 8B 05 ? ? ? ? 83 C1 17 0F B7 04 48 48 3D FF FF 00 00 74 17 48 8B 0D ? ? ? ? 48 0F AF 81 78 01 00 00 48 03 81 70 01 00 00 C3 31 C0 C3 CC CC CC CC CC 56 57 53";
constexpr char kPatChassisDesc[] =
    "48 8B 05 ? ? ? ? 41 89 CF 4C 89 C3 4D 89 C8 49 89 D6 8B 48 68 E8";

constexpr uint32_t kChassisKind = 0xEDF48412u;
constexpr uint32_t kMaxGears = 16;
constexpr size_t kHandlingDataSize = 0x100u;

struct FieldOff {
    uint32_t hash;
    int off;
};
constexpr FieldOff kHandlingFields[] = {
    {0x6F4437ABu, 0x14}, {0x50FEE6C4u, 0x18}, {0x91EB9D8Bu, 0x1C}, {0x837AB9C8u, 0x20}, {0xCDB4D0B9u, 0x24}, {0x0D90486Eu, 0x28},
    {0x90B105F5u, 0x2C}, {0xDA10417Cu, 0x30}, {0x3E403B3Cu, 0x34}, {0x33C2204Fu, 0x38}, {0x116E4545u, 0x3C}, {0x94F73490u, 0x40},
    {0xA09AA589u, 0x44}, {0xF4825837u, 0x48}, {0xE3474432u, 0x4C}, {0x630D3AB6u, 0x50}, {0xCD3A36A5u, 0x54}, {0x45B3E19Eu, 0x58},
    {0x138D6563u, 0x5C}, {0x50A21068u, 0x60}, {0xF3882348u, 0x64}, {0xE04CCCD3u, 0x68}, {0x8714A694u, 0x6C}, {0x81F82D80u, 0x70},
    {0x97489747u, 0x74}, {0x7DA8B4B1u, 0x78}, {0x5C8717D7u, 0x7C}, {0xDFFF1519u, 0x80}, {0x70AC2122u, 0x84}, {0x2247B8D5u, 0x88},
    {0x9562EE7Au, 0x8C}, {0xEFAB750Cu, 0x90}, {0x6641AB8Bu, 0x94}, {0x3AEF1384u, 0x98}, {0xB52D7A76u, 0x9C}, {0x5C9AB192u, 0xA0},
    {0x156E7A10u, 0xA4}, {0x589D4EDBu, 0xA8},
};
struct ChassisSpec {
    uint32_t field, at;
};
constexpr ChassisSpec kChassisFields[] = {
    {VH_HANDLING_BRAKE_FORCE, 0xB4},
    {VH_HANDLING_TRACTION_BIAS, 0x100},
    {VH_HANDLING_LOW_SPEED_TRACTION_LOSS, 0x108},
    {VH_HANDLING_STEERING_LOCK, 0x8},
    {VH_HANDLING_HANDBRAKE_FORCE, 0xCC},
    {VH_HANDLING_WHEEL_MASS, 0x188},
};
constexpr int kChassisCount = int(std::size(kChassisFields));
constexpr int kChassisLockIdx = 3;
constexpr uint32_t kChassisLockInv = 0xC;

using ResolveFn = uintptr_t(__fastcall *)(const void *);
using CompFn = uintptr_t(__fastcall *)(uint32_t);

bool sameCar(const Vehicle &a, const Vehicle &b) {
    return a.a == b.a && a.b == b.b;
}

struct HandlingCopy {
    Vehicle car;
    uintptr_t model;
    uintptr_t mine;
};
struct HandlingHeld {
    Vehicle car;
    float value, stock;
};
struct HandlingGears {
    Vehicle car;
    uintptr_t at;
    uint32_t count;
    float stock[kMaxGears];
};
struct HandlingChassis {
    Vehicle car;
    uintptr_t vtable;
    float stock[kChassisCount];
};

std::mutex g_mu;
std::atomic<bool> g_hasActive{false};
uintptr_t g_transFn = 0, g_storeFn = 0, g_chassisDesc = 0;
int g_state = 0;  // 0 unchecked, 1 ok, -1 unavailable
int g_chassisState = 0;
std::map<uintptr_t, HandlingCopy> g_copies;
std::map<std::pair<uintptr_t, uint32_t>, HandlingHeld> g_held;
std::map<uintptr_t, HandlingGears> g_gears;
std::map<uintptr_t, HandlingChassis> g_chassis;
std::vector<Vehicle> g_sirenCars;

void updateActiveLocked() {
    const bool active = !g_copies.empty() || !g_held.empty() || !g_gears.empty() || !g_chassis.empty() || !g_sirenCars.empty();
    g_hasActive.store(active, std::memory_order_release);
}

void initChassisLocked() {
    if (g_chassisState)
        return;
    const uintptr_t store = pv_find_pattern(kPatVehStore, nullptr);
    const uintptr_t insn = pv_find_pattern(kPatChassisDesc, nullptr);
    uintptr_t descGlobal = 0;
    if (insn) {
        int32_t disp = 0;
        if (rdVal(insn + 3, &disp))
            descGlobal = insn + 7 + int64_t(disp);
    }
    uintptr_t desc = 0;
    uint32_t kind = 0;
    if (store && descGlobal && rdVal(descGlobal, &desc) && desc && rdVal(desc + 0x68, &kind) && kind == kChassisKind) {
        g_storeFn = store;
        g_chassisDesc = desc;
        g_chassisState = 1;
    } else {
        g_chassisState = -1;
    }
}

bool ready() {
    std::lock_guard<std::mutex> lk(g_mu);
    if (!g_state) {
        const uintptr_t b = titleBase();
        const bool ok = isBuild1021() &&
                        matchBytesOrHooked(b + kVehicleResolveRva, kSigVehicleResolve, sizeof kSigVehicleResolve) &&
                        (g_transFn = pv_find_pattern(kPatVehTrans, nullptr)) != 0;
        g_state = ok ? 1 : -1;
        if (ok)
            initChassisLocked();
    }
    return g_state > 0;
}

bool chassisReady() {
    return g_chassisState > 0;
}

std::atomic<int> g_resolveState{0};  // 0 unchecked, 1 ok, -1 unavailable

bool vehicleResolveReady() {
    int st = g_resolveState.load(std::memory_order_acquire);
    if (!st) {
        const uintptr_t b = titleBase();
        const bool ok = isBuild1021() &&
                        matchBytesOrHooked(b + kVehicleResolveRva, kSigVehicleResolve, sizeof kSigVehicleResolve);
        st = ok ? 1 : -1;
        g_resolveState.store(st, std::memory_order_release);
    }
    return st > 0;
}

uintptr_t vehicleObjOf(const Vehicle &v) {
    if (!v.valid() || !vehicleResolveReady())
        return 0;
    alignas(16) uint64_t guid[2] = {v.a, v.b};
    PV_TRY {
        const uintptr_t obj = reinterpret_cast<ResolveFn>(titleBase() + kVehicleResolveRva)(guid);
        return obj >= 0x10000ull ? obj : 0;
    } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        return 0;
    }
}

uintptr_t compOf(const Vehicle &v, uintptr_t fn) {
    if (!fn)
        return 0;
    const uintptr_t obj = vehicleObjOf(v);
    uint32_t oid = 0;
    if (!obj || !rdVal(obj + 0x9C, &oid) || !oid)
        return 0;
    PV_TRY {
        const uintptr_t comp = reinterpret_cast<CompFn>(fn)(oid);
        return comp >= 0x10000ull ? comp : 0;
    } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        return 0;
    }
}

int handlingOffsetOf(uint32_t field) {
    for (const auto &f : kHandlingFields)
        if (f.hash == field)
            return f.off;
    return -1;
}

int chassisIndexOf(uint32_t field) {
    for (int i = 0; i < kChassisCount; ++i)
        if (kChassisFields[i].field == field)
            return i;
    return -1;
}

bool chassisValOk(int idx, float v) {
    if (!std::isfinite(v))
        return false;
    if (idx == 1)
        return v >= 0.0f && v <= 1.0f;
    if (idx == kChassisLockIdx)
        return v > 0.0f && v < 1.571f;
    if (idx == 5)
        return v > 0.0f && v < 1000.0f;
    return v > 0.0f && v < 10.0f;
}

bool chassisFieldsValid(uintptr_t r) {
    for (int k = 0; k < kChassisCount; ++k) {
        float val = 0.0f;
        if (!rdVal(r + kChassisFields[k].at, &val) || !chassisValOk(k, val))
            return false;
    }
    float lk = 0.0f, lkInv = 0.0f;
    return rdVal(r + kChassisFields[kChassisLockIdx].at, &lk) &&
           rdVal(r + kChassisLockInv, &lkInv) &&
           std::fabs(lk * lkInv - 1.0f) < 0.01f;
}

uintptr_t chassisRecordOf(const Vehicle &v) {
    if (!chassisReady())
        return 0;
    const uintptr_t obj = vehicleObjOf(v);
    if (!obj)
        return 0;
    const uintptr_t storeComp = compOf(v, g_storeFn);
    if (!storeComp)
        return 0;
    const uintptr_t store = storeComp + 0x10;
    uintptr_t back = 0;
    if (!rdVal(store - 8, &back) || (back & ~uintptr_t(0xF)) != (obj & ~uintptr_t(0xF)))
        return 0;
    int32_t n = 0;
    uintptr_t recs = 0;
    if (!rdVal(store + 0x14, &n) || !rdVal(store + 0x18, &recs) || n <= 0 || n > 64 || recs < 0x10000ull)
        return 0;
    for (int32_t i = 0; i < n; ++i) {
        uintptr_t r = 0, vt = 0, f = 0;
        if (!rdVal(recs + uintptr_t(i) * 8, &r) || r < 0x10000ull || !rdVal(r, &vt) || !vt || !rdVal(vt + 8, &f) || !f)
            continue;
        uint8_t insn[8] = {};
        if (!rdMem(f, insn, 8) || insn[0] != 0x48 || insn[1] != 0x8B || insn[2] != 0x05 || insn[7] != 0xC3)
            continue;
        int32_t disp = 0;
        std::memcpy(&disp, insn + 3, 4);
        uintptr_t descPtr = 0;
        if (!rdVal(f + 7 + int64_t(disp), &descPtr) || descPtr != g_chassisDesc)
            continue;
        return chassisFieldsValid(r) ? r : 0;
    }
    return 0;
}

bool isPhysicsField(uint32_t field) {
    return field == VH_HANDLING_MASS || field == VH_HANDLING_SPEED_CAP || field == VH_HANDLING_TURN_CAP;
}
bool physicsValOk(uint32_t field, float v) {
    if (!std::isfinite(v))
        return false;
    return field == VH_HANDLING_MASS ? (v > 1.0f && v < 1e6f) : (v > 0.0f && v < 1e4f);
}
uintptr_t physicsAddrOf(uintptr_t comp, uint32_t field, bool checkPair = true) {
    uintptr_t a = 0, b = 0;
    if (!comp || !rdVal(comp + 0x8, &a) || a < 0x10000ull || !rdVal(a + 0x38, &b) || b < 0x10000ull)
        return 0;
    float m0 = 0.0f, m4 = 0.0f;
    if (!rdVal(b + 0x22C, &m0) || !rdVal(b + 0x23C, &m4))
        return 0;
    if (!(m0 > 1.0f && m0 < 1e6f) || !(m4 > 0.0f && m4 < 1.0f) || (checkPair && std::fabs(m0 * m4 - 1.0f) >= 0.01f))
        return 0;
    if (field == VH_HANDLING_MASS)
        return b + 0x22C;
    const uintptr_t capAddr = b + (field == VH_HANDLING_TURN_CAP ? 0x248u : 0x244u);
    float cv = 0.0f;
    return rdVal(capAddr, &cv) && cv > 0.0f && cv < 1e4f ? capAddr : 0;
}
void writePhysicsAt(uintptr_t addr, uint32_t field, float v) {
    wrMem(addr, &v, 4);
    if (field == VH_HANDLING_MASS) {
        const float inv = 1.0f / v;
        wrMem(addr + 0x10, &inv, 4);
    }
}

bool isGearField(uint32_t field) {
    return field == VH_HANDLING_GEAR_COUNT || (field - VH_HANDLING_GEAR_RATIO(0)) < kMaxGears;
}
uintptr_t gearsAddrOf(uintptr_t comp, uint32_t *countOut) {
    uintptr_t g = 0;
    uint32_t n = 0;
    if (!comp || !rdVal(comp + 0x38, &g) || !rdVal(comp + 0x40, &n) || g < 0x10000ull || n < 2 || n > kMaxGears)
        return 0;
    float g0 = 0.0f, g1 = 0.0f;
    if (!rdVal(g, &g0) || !rdVal(g + 4, &g1) || !(g0 < 0.0f && g0 > -100.0f) || !(g1 > 0.0f && g1 < 100.0f))
        return 0;
    *countOut = n;
    return g;
}

void actAsSiren(Vehicle v, bool on) {
    if (!nativeExists(kSetVehicleActAsIfHasSirenOn))
        return;
    nativeInit(kSetVehicleActAsIfHasSirenOn);
    nativePush64(v.a);
    nativePush64(v.b);
    nativePush64(on ? 1ull : 0ull);
    nativeCall();
}

// Re-applies physics fields the title resets every frame while driving (VH_HANDLING_MASS,
// speed/turn caps) and prunes despawned vehicles so reused component pointers never restore
// stale stock values onto a different car.
void tick() {
    if (!g_hasActive.load(std::memory_order_acquire))
        return;
    if (!vhshim_in_script())
        return;
    std::lock_guard<std::mutex> lk(g_mu);
    if (g_state > 0) {
        for (auto it = g_chassis.begin(); it != g_chassis.end();) {
            it = (entityExistsNative(it->second.car) && chassisRecordOf(it->second.car) == it->first)
                     ? std::next(it)
                     : g_chassis.erase(it);
        }
        for (auto it = g_gears.begin(); it != g_gears.end();) {
            it = (entityExistsNative(it->second.car) && compOf(it->second.car, g_transFn) == it->first)
                     ? std::next(it)
                     : g_gears.erase(it);
        }
        for (auto it = g_copies.begin(); it != g_copies.end();) {
            it = (entityExistsNative(it->second.car) && compOf(it->second.car, g_transFn) == it->first)
                     ? std::next(it)
                     : g_copies.erase(it);
        }
        for (auto it = g_held.begin(); it != g_held.end();) {
            const bool same = entityExistsNative(it->second.car) && compOf(it->second.car, g_transFn) == it->first.first;
            const uintptr_t addr = same ? physicsAddrOf(it->first.first, it->first.second, false) : 0;
            if (!addr) {
                it = g_held.erase(it);
                continue;
            }
            float cur = 0.0f;
            if (rdVal(addr, &cur) && cur != it->second.value)
                writePhysicsAt(addr, it->first.second, it->second.value);
            ++it;
        }
    }
    g_sirenCars.erase(
        std::remove_if(g_sirenCars.begin(), g_sirenCars.end(),
                       [](const Vehicle &c) { return !entityExistsNative(c); }),
        g_sirenCars.end());
    updateActiveLocked();
}
}  // namespace handling

BOOL vhHandlingGet(Vehicle vehicle, uint32_t field, float *out) {
    if (!out || !vhshim_in_script() || !handling::ready())
        return FALSE;
    if (const int c = handling::chassisIndexOf(field); c >= 0) {
        const uintptr_t r = handling::chassisRecordOf(vehicle);
        return r && rdVal(r + handling::kChassisFields[c].at, out) ? TRUE : FALSE;
    }
    if (field == VH_HANDLING_GRIP)
        return FALSE;
    if (handling::isGearField(field)) {
        const uintptr_t comp = handling::compOf(vehicle, handling::g_transFn);
        uint32_t n = 0;
        const uintptr_t g = handling::gearsAddrOf(comp, &n);
        if (!g)
            return FALSE;
        if (field == VH_HANDLING_GEAR_COUNT) {
            *out = float(n);
            return TRUE;
        }
        const uint32_t idx = field - VH_HANDLING_GEAR_RATIO(0);
        return idx < n && rdVal(g + uintptr_t(idx) * 4, out) ? TRUE : FALSE;
    }
    if (handling::isPhysicsField(field)) {
        const uintptr_t comp = handling::compOf(vehicle, handling::g_transFn);
        const uintptr_t addr = handling::physicsAddrOf(comp, field);
        return addr && rdVal(addr, out) ? TRUE : FALSE;
    }
    const int at = handling::handlingOffsetOf(field);
    if (at < 0)
        return FALSE;
    const uintptr_t comp = handling::compOf(vehicle, handling::g_transFn);
    uintptr_t data = 0;
    return comp && rdVal(comp + 0x18, &data) && data >= 0x10000ull && rdVal(data + uintptr_t(at), out) ? TRUE : FALSE;
}

BOOL vhHandlingSet(Vehicle vehicle, uint32_t field, float value) {
    if (!vhshim_in_script() || !handling::ready())
        return FALSE;
    if (const int c = handling::chassisIndexOf(field); c >= 0) {
        if (!handling::chassisValOk(c, value))
            return FALSE;
        const uintptr_t r = handling::chassisRecordOf(vehicle);
        uintptr_t vt = 0;
        if (!r || !rdVal(r, &vt) || !vt)
            return FALSE;
        std::lock_guard<std::mutex> lk(handling::g_mu);
        auto it = handling::g_chassis.find(r);
        if (it == handling::g_chassis.end() || !handling::sameCar(it->second.car, vehicle)) {
            handling::HandlingChassis k{vehicle, vt, {}};
            for (int i = 0; i < handling::kChassisCount; ++i)
                rdVal(r + handling::kChassisFields[i].at, &k.stock[i]);
            handling::g_chassis[r] = k;
            handling::updateActiveLocked();
        }
        if (!wrMem(r + handling::kChassisFields[c].at, &value, 4))
            return FALSE;
        if (c == handling::kChassisLockIdx) {
            const float inv = 1.0f / value;
            wrMem(r + handling::kChassisLockInv, &inv, 4);
        }
        return TRUE;
    }
    if (field == VH_HANDLING_GRIP)
        return FALSE;
    if (handling::isGearField(field)) {
        if (field == VH_HANDLING_GEAR_COUNT || !std::isfinite(value) || !(std::fabs(value) > 0.0f && std::fabs(value) < 100.0f))
            return FALSE;
        const uintptr_t comp = handling::compOf(vehicle, handling::g_transFn);
        uint32_t n = 0;
        const uintptr_t g = handling::gearsAddrOf(comp, &n);
        const uint32_t idx = field - VH_HANDLING_GEAR_RATIO(0);
        if (!g || idx >= n)
            return FALSE;
        std::lock_guard<std::mutex> lk(handling::g_mu);
        auto it = handling::g_gears.find(comp);
        if (it == handling::g_gears.end() || it->second.at != g || !handling::sameCar(it->second.car, vehicle)) {
            handling::HandlingGears k{vehicle, g, n, {}};
            rdMem(g, k.stock, n * sizeof(float));
            handling::g_gears[comp] = k;
            handling::updateActiveLocked();
        }
        return wrMem(g + uintptr_t(idx) * 4, &value, 4) ? TRUE : FALSE;
    }
    if (handling::isPhysicsField(field)) {
        if (!handling::physicsValOk(field, value))
            return FALSE;
        const uintptr_t comp = handling::compOf(vehicle, handling::g_transFn);
        const uintptr_t addr = handling::physicsAddrOf(comp, field);
        float cur = 0.0f;
        if (!addr || !rdVal(addr, &cur))
            return FALSE;
        std::lock_guard<std::mutex> lk(handling::g_mu);
        auto it = handling::g_held.find({comp, field});
        const float stock = (it != handling::g_held.end() && handling::sameCar(it->second.car, vehicle))
                                ? it->second.stock
                                : cur;
        handling::g_held[{comp, field}] = {vehicle, value, stock};
        handling::updateActiveLocked();
        handling::writePhysicsAt(addr, field, value);
        return TRUE;
    }
    const int at = handling::handlingOffsetOf(field);
    if (at < 0 || !std::isfinite(value))
        return FALSE;
    const uintptr_t comp = handling::compOf(vehicle, handling::g_transFn);
    uintptr_t data = 0;
    if (!comp || !rdVal(comp + 0x18, &data) || data < 0x10000ull)
        return FALSE;
    std::lock_guard<std::mutex> lk(handling::g_mu);
    auto it = handling::g_copies.find(comp);
    if (it == handling::g_copies.end() || it->second.mine != data || !handling::sameCar(it->second.car, vehicle)) {
        void *raw = nullptr;
        if (posix_memalign(&raw, 16, handling::kHandlingDataSize) != 0 || !raw)
            return FALSE;
        if (!rdMem(data, raw, handling::kHandlingDataSize)) {
            std::free(raw);
            return FALSE;
        }
        const uintptr_t mine = reinterpret_cast<uintptr_t>(raw);
        if (!wrMem(comp + 0x18, &mine, 8)) {
            std::free(raw);
            return FALSE;
        }
        handling::g_copies[comp] = {vehicle, data, mine};
        handling::updateActiveLocked();
        data = mine;
    }
    return wrMem(data + uintptr_t(at), &value, 4) ? TRUE : FALSE;
}

void vhHandlingReset(Vehicle vehicle) {
    if (!vhshim_in_script() || !handling::ready())
        return;
    const uintptr_t only = vehicle.valid() ? handling::compOf(vehicle, handling::g_transFn) : 0;
    if (vehicle.valid() && !only)
        return;
    std::lock_guard<std::mutex> lk(handling::g_mu);
    for (auto it = handling::g_chassis.begin(); it != handling::g_chassis.end();) {
        if (vehicle.valid() && !handling::sameCar(it->second.car, vehicle)) {
            ++it;
            continue;
        }
        if (entityExistsNative(it->second.car) && handling::chassisRecordOf(it->second.car) == it->first) {
            for (int i = 0; i < handling::kChassisCount; ++i)
                wrMem(it->first + handling::kChassisFields[i].at, &it->second.stock[i], 4);
            if (it->second.stock[handling::kChassisLockIdx] > 0.0f) {
                const float inv = 1.0f / it->second.stock[handling::kChassisLockIdx];
                wrMem(it->first + handling::kChassisLockInv, &inv, 4);
            }
        }
        it = handling::g_chassis.erase(it);
    }
    for (auto it = handling::g_held.begin(); it != handling::g_held.end();) {
        if (only && (it->first.first != only || !handling::sameCar(it->second.car, vehicle))) {
            ++it;
            continue;
        }
        if (entityExistsNative(it->second.car) && handling::compOf(it->second.car, handling::g_transFn) == it->first.first) {
            if (const uintptr_t addr = handling::physicsAddrOf(it->first.first, it->first.second, false))
                handling::writePhysicsAt(addr, it->first.second, it->second.stock);
        }
        it = handling::g_held.erase(it);
    }
    for (auto it = handling::g_gears.begin(); it != handling::g_gears.end();) {
        if (only && (it->first != only || !handling::sameCar(it->second.car, vehicle))) {
            ++it;
            continue;
        }
        uint32_t n = 0;
        if (entityExistsNative(it->second.car) &&
            handling::compOf(it->second.car, handling::g_transFn) == it->first &&
            handling::gearsAddrOf(it->first, &n) == it->second.at && n == it->second.count) {
            wrMem(it->second.at, it->second.stock, n * sizeof(float));
        }
        it = handling::g_gears.erase(it);
    }
    for (auto it = handling::g_copies.begin(); it != handling::g_copies.end();) {
        if (only && (it->first != only || !handling::sameCar(it->second.car, vehicle))) {
            ++it;
            continue;
        }
        uintptr_t cur = 0;
        if (entityExistsNative(it->second.car) &&
            handling::compOf(it->second.car, handling::g_transFn) == it->first &&
            rdVal(it->first + 0x18, &cur) && cur == it->second.mine) {
            wrMem(it->first + 0x18, &it->second.model, 8);
        }
        it = handling::g_copies.erase(it);
    }
    handling::updateActiveLocked();
}

BOOL vhSirenTraffic(Vehicle vehicle, BOOL on) {
    if (!vhshim_in_script() || !isVehicleNative(vehicle))
        return FALSE;
    handling::actAsSiren(vehicle, on != FALSE);
    std::lock_guard<std::mutex> lk(handling::g_mu);
    auto it = std::find_if(handling::g_sirenCars.begin(), handling::g_sirenCars.end(),
                           [&vehicle](const Vehicle &c) { return handling::sameCar(c, vehicle); });
    if (on && it == handling::g_sirenCars.end())
        handling::g_sirenCars.push_back(vehicle);
    if (!on && it != handling::g_sirenCars.end())
        handling::g_sirenCars.erase(it);
    handling::updateActiveLocked();
    return TRUE;
}

int vhGetHookFeature(const char *name) {
    if (!name || !*name)
        return 0;
    if (!strcmp(name, "patternFind") ||
        !strcmp(name, "audioPlay") || !strcmp(name, "audioPlayAt") ||
        !strcmp(name, "audioMove") || !strcmp(name, "audioVolume") ||
        !strcmp(name, "audioStop") || !strcmp(name, "audioPlaying"))
        return 1;
    if (!strcmp(name, "radioStationTune"))
        return 0;
    if (!strcmp(name, "radioStationAdd") || !strcmp(name, "radioStationRemove") ||
        !strcmp(name, "radioStationNow") || !strcmp(name, "radioStationIcon"))
        return radio::supported() ? 1 : 0;
    if (!strcmp(name, "vehicleHandlingGet") || !strcmp(name, "vehicleHandlingSet") ||
        !strcmp(name, "vehicleHandlingReset"))
        return handling::ready() ? 1 : 0;
    if (!strcmp(name, "vehicleSirenTraffic")) {
        return (nativeExists(kSetVehicleActAsIfHasSirenOn) &&
                nativeExists(kDoesEntityExist) &&
                nativeExists(kIsEntityAVehicle))
                   ? 1
                   : 0;
    }
    return 0;
}
}  // namespace

extern "C" {
void *vhx_native_lookup(const char *name) {
    if (!name)
        return nullptr;
    struct Entry {
        const char *name;
        void *fn;
    };
    static const Entry kTable[] = {
        {"unloadHandlerRegister", reinterpret_cast<void *>(&vhUnloadHandlerRegister)},
        {"getHookFeature", reinterpret_cast<void *>(&vhGetHookFeature)},
        {"patternFind", reinterpret_cast<void *>(&vhPatternFind)},
        {"audioPlay", reinterpret_cast<void *>(&vhAudioPlay)},
        {"audioPlayAt", reinterpret_cast<void *>(&vhAudioPlayAt)},
        {"audioMove", reinterpret_cast<void *>(&vhAudioMove)},
        {"audioVolume", reinterpret_cast<void *>(&vhAudioVolume)},
        {"audioStop", reinterpret_cast<void *>(&vhAudioStop)},
        {"audioPlaying", reinterpret_cast<void *>(&vhAudioPlaying)},
        {"radioStationAdd", reinterpret_cast<void *>(&vhRadioStationAdd)},
        {"radioStationRemove", reinterpret_cast<void *>(&vhRadioStationRemove)},
        {"radioStationIcon", reinterpret_cast<void *>(&vhRadioStationIcon)},
        {"radioStationTune", reinterpret_cast<void *>(&vhRadioStationTune)},
        {"radioStationNow", reinterpret_cast<void *>(&vhRadioStationNow)},
        {"vehicleHandlingGet", reinterpret_cast<void *>(&vhHandlingGet)},
        {"vehicleHandlingSet", reinterpret_cast<void *>(&vhHandlingSet)},
        {"vehicleHandlingReset", reinterpret_cast<void *>(&vhHandlingReset)},
        {"vehicleSirenTraffic", reinterpret_cast<void *>(&vhSirenTraffic)},
    };
    for (const Entry &e : kTable)
        if (!strcmp(e.name, name))
            return e.fn;
    return nullptr;
}

void vhx_run_unload_handlers() {
    unload_handlers::runAll();
}

void vhx_native_tick() {
    if (radio::g_hasStation.load(std::memory_order_acquire))
        radio::wheel::tickState();
    handling::tick();
}

void vhx_radio_now_playing(uint32_t station, const wchar_t *path, int powered) {
    radio::wheel::setNowPlaying(station, path, powered != 0);
}

bool vhx_radio_wheel_tile(float *outRectClip) {
    return radio::wheel::liveTileForOverlay(outRectClip);
}

void vhx_radio_icon_rgba(uint8_t *outRgba) {
    radio::wheel::decodeIconRgba(outRgba);
}

uintptr_t vhx_vehicle_obj(uint64_t a, uint64_t b) {
    Vehicle v{};
    v.a = a;
    v.b = b;
    return handling::vehicleObjOf(v);
}

void vhx_native_shutdown() {
    radio::shutdown();
    pv_audio_shutdown();
    // Restore all tracked handling modifications via guarded pure memory reads/writes (no title
    // calls or script thread required).
    if (handling::g_state > 0) {
        std::lock_guard<std::mutex> lk(handling::g_mu);
        for (const auto &kv : handling::g_chassis) {
            uintptr_t vt = 0;
            if (rdVal(kv.first, &vt) && vt == kv.second.vtable && handling::chassisFieldsValid(kv.first)) {
                for (int i = 0; i < handling::kChassisCount; ++i)
                    wrMem(kv.first + handling::kChassisFields[i].at, &kv.second.stock[i], 4);
                if (kv.second.stock[handling::kChassisLockIdx] > 0.0f) {
                    const float inv = 1.0f / kv.second.stock[handling::kChassisLockIdx];
                    wrMem(kv.first + handling::kChassisLockInv, &inv, 4);
                }
            }
        }
        for (const auto &kv : handling::g_held) {
            if (const uintptr_t addr = handling::physicsAddrOf(kv.first.first, kv.first.second, false))
                handling::writePhysicsAt(addr, kv.first.second, kv.second.stock);
        }
        for (const auto &kv : handling::g_gears) {
            uint32_t n = 0;
            if (handling::gearsAddrOf(kv.first, &n) == kv.second.at && n == kv.second.count)
                wrMem(kv.second.at, kv.second.stock, n * sizeof(float));
        }
        for (const auto &kv : handling::g_copies) {
            uintptr_t cur = 0;
            if (rdVal(kv.first + 0x18, &cur) && cur == kv.second.mine)
                wrMem(kv.first + 0x18, &kv.second.model, 8);
        }
        handling::g_copies.clear();
        handling::g_held.clear();
        handling::g_gears.clear();
        handling::g_chassis.clear();
        handling::updateActiveLocked();
    }
    std::vector<Vehicle> cars;
    {
        std::lock_guard<std::mutex> lk(handling::g_mu);
        cars.swap(handling::g_sirenCars);
        handling::updateActiveLocked();
    }
    if (vhshim_in_script()) {
        for (const Vehicle &v : cars)
            if (isVehicleNative(v))
                handling::actAsSiren(v, false);
    }
}
}
