// SPDX-License-Identifier: GPL-3.0-or-later
// Hulk Mode as a PengVIn mod: the metadata, the start and the frame. The moves are Riptide's (MIT), the host layer is the
// one PengVIn's Kerosene port runs on.
#include "../riptide/kerosene.h"
#include "../upstream/src/version.h"
#include <vhshim.h>

#include <atomic>

HMODULE g_module = nullptr;
namespace bodyshape { void hookEarly(); }
namespace features { void tick(); }
namespace util { void finishWrites(); }

namespace {
constexpr char kJson[] = "{\"name\":\"Hulk Mode\",\"author\":\"Dev-gu (Riptide), ACDevkit\",\"version\":\"" HULK_VERSION
                         "\",\"description\":\"Turn into the Hulk: heavy hits, super jump, ground pound, thunderclap. Ctrl+Shift+G, or L3 + D-pad right.\"}";
struct Metadata { char bytes[sizeof kJson - 1]; };
constexpr Metadata metadata() {
    Metadata m{};
    for (size_t i = 0; i + 1 < sizeof kJson; ++i) m.bytes[i] = kJson[i];
    return m;
}
__attribute__((used, retain, section(".pengvin.mod"))) const Metadata kMetadata = metadata();
char g_self;

void uiMain() {
    static bool started = false;
    if (started) return;
    started = true;
    srand(GetTickCount());
    hulk::loadSettings();
    util::log("v%s ready: Ctrl+Shift+G (PengVIn's hotkeys), or L3 + d-pad right, turns you into the Hulk", HULK_VERSION);
    double last = util::now();
    for (;;) {
        const double now = util::now();
        const float dt = float(std::min(0.1, std::max(0.0, now - last)));
        last = now;
        if (game::exists(game::me())) {
            game::transformTick(now);
            hero::tick(now);
            hulk::tick(now, dt);
            features::tick();
            flightfx::tick(now);
            pfx::tick(now);
            vspawn::tickLate(now);
        }
        pv_guard_pad(hulk::hiddenButtons(), 0, 0);
        WAIT(0);
    }
}
int load(void* module) {
    g_module = static_cast<HMODULE>(module);
    scriptRegister(g_module, uiMain);
    scriptRegister(g_module, jobs::workerMain);
    bodyshape::hookEarly();
    return 1;
}
void unload(void*) {
    bodyshape::unhook();
    scriptUnregister(g_module);
    util::finishWrites();
}
}  // namespace

extern "C" bool hulk_start(const void* host, void* callbacks) {
    return vhshim_start(host, callbacks, KEROSENE_GAME_BUILD, &g_self, load, unload);
}

BOOL spawnObject(uint64_t key, Vector3 pos, Object* out) { std::string why; return out && vspawn::object(key, pos, out, &why); }
BOOL spawnVehicle(uint64_t key, Vector3 pos, float heading, Vehicle* out) { std::string why; return out && vspawn::vehicle(key, pos, heading, out, &why); }
BOOL spawnPed(uint64_t key, Vector3 pos, float heading, Ped* out) { std::string why; return out && vspawn::ped(key, pos, heading, out, &why); }
