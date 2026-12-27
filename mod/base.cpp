// What Riptide's Hulk files call from the rest of Riptide, in the small: excerpts of its game.cpp, hero.cpp, sh_powers.cpp,
// hitbox.cpp and bodyshape.cpp (MIT, Dev-gu, ACDevkit and the Kerosene contributors), on PengVIn's shared detours.
#include "sh_powers.h"
#include "superhuman.h"
#include "../upstream/src/version.h"

#include <atomic>
#include <cstring>
#include <map>

extern "C" void hulk_sound(int which, float volume, float rate);  // src/sound.rs

namespace {
Vector3 vec(float x, float y, float z) { return game::vec(x, y, z); }
float dist2(Vector3 a, Vector3 b) { const float d = game::dist(a, b); return d * d; }
}  // namespace

// ---- game.cpp -----------------------------------------------------------------------------------------------------
namespace game {
namespace {
struct NoBody { Entity e; uint64_t until; };
std::vector<NoBody> g_noBody;
bool someplace(const Vector3& v) { return std::isfinite(v.x) && std::isfinite(v.y) && std::isfinite(v.z) && (v.x != 0.f || v.y != 0.f || v.z != 0.f); }
}  // namespace
// GET_PED_BONE_COORDS faults on everyone the game keeps without a drawable (Riptide 1.21.1): they are never asked.
Vector3 bone(const Entity& p, int tag) {
    const uint64_t now = GetTickCount64();
    static Entity last;
    static uint64_t lastAt = 0;
    if (!(p == last) || now != lastAt) {
        for (size_t i = 0; i < g_noBody.size();) {
            if (now >= g_noBody[i].until) { g_noBody.erase(g_noBody.begin() + long(i)); continue; }
            if (g_noBody[i].e == p) return {};
            ++i;
        }
        if (!exists(p) || !ENTITY::IS_ENTITY_A_PED(p) || !ENTITY::DOES_ENTITY_HAVE_DRAWABLE(p)) {
            g_noBody.push_back({p, now + 2000});
            return {};
        }
        last = p, lastAt = now;
    }
    const Vector3 v = PED::GET_PED_BONE_COORDS(p, tag, Vector3{});
    return someplace(v) ? v : Vector3{};
}
bool rayHit(Vector3 from, Vector3 to, int flags, const Entity& ignore, Entity* hitEnt, Vector3* hitAt, Vector3* normal) {
    const int h = SHAPETEST::START_EXPENSIVE_SYNCHRONOUS_SHAPE_TEST_LOS_PROBE(from, to, flags, ignore, 7);
    alignas(16) uint64_t hit[2] = {}, end[2] = {}, nrm[2] = {}, ent[2] = {};
    const uint32_t st = vh::invoke<uint32_t>(0xAEF704E212175383ull, h, hit, end, nrm, ent, FALSE);
    if (st != 2 || !(hit[0] & 0xFF)) return false;
    if (hitAt) memcpy(hitAt, end, sizeof(Vector3));
    if (normal) memcpy(normal, nrm, sizeof(Vector3));
    if (hitEnt) hitEnt->a = ent[0], hitEnt->b = ent[1];
    return true;
}
}  // namespace game

namespace world { float speed() { return 1.f; } }
// No Restricted Areas of its own to tell: Kerosene's, if on, is another mod.
namespace restricted { void ownInputs(bool, bool) {} }
namespace fun {
bool fairTarget(const Entity& e) {
    // your own character, hidden next to you while you are the Hulk: thrown, they die and so do you
    return game::exists(e) && !(e == game::me()) && !(e == game::vehicle()) && !(e == game::basePed());
}
}  // namespace fun

// ---- hitbox.cpp ---------------------------------------------------------------------------------------------------
namespace hitbox {
bool bounds(uint64_t model, engine::Vec3* mn, engine::Vec3* mx) {
    struct Box { float mn[4], mx[4]; bool ok; };
    static std::map<uint64_t, Box> known;
    if (!model) return false;
    auto it = known.find(model);
    if (it == known.end()) {
        alignas(16) float a[8] = {}, b[8] = {};
        vh::invoke<void>(0x2FAB58182347222Aull, model, &a[0], &b[0]);  // GET_MODEL_DIMENSIONS
        Box x{};
        memcpy(x.mn, a, sizeof x.mn), memcpy(x.mx, b, sizeof x.mx);
        x.ok = b[0] > a[0] && b[1] > a[1] && b[2] > a[2] && b[0] - a[0] < 200.f && b[1] - a[1] < 200.f && b[2] - a[2] < 200.f;
        if (!x.ok) return false;  // not loaded yet: asked again
        if (known.size() > 2048) known.clear();
        it = known.emplace(model, x).first;
    }
    const Box& x = it->second;
    if (mn) mn->x = x.mn[0], mn->y = x.mn[1], mn->z = x.mn[2];
    if (mx) mx->x = x.mx[0], mx->y = x.mx[1], mx->z = x.mx[2];
    return true;
}
}  // namespace hitbox

// ---- hero.cpp: throwing -------------------------------------------------------------------------------------------
namespace hero {
namespace {
constexpr uint64_t kTaskKnockedOut = 0xF5B6A5D706FBD80Full;   // (ped, float, BOOL permanently)
constexpr uint64_t kActivatePhysics = 0x0F1DF8CF8EFCEE52ull;  // (entity)
constexpr uint64_t kSetEntityDynamic = 0x09931CBB0403BB8Cull; // (entity, BOOL)
struct Launch { Entity e; Vector3 v; double until; bool ped; int frames; Vector3 turn; int age = 0; float best = 0; };
std::vector<Launch> g_launches;
double g_now = 0;
}  // namespace
// GTA VI's bone tags: (ElfHash of the upper-case name % 0xFE8F) + 0x170.
int boneTag(const std::string& name) {
    uint32_t h = 0;
    for (char c : name) {
        h = (h << 4) + uint8_t(std::toupper(uint8_t(c)));
        const uint32_t g = h & 0xF0000000u;
        if (g) h ^= g >> 24;
        h &= ~g;
    }
    return int(h % 0xFE8Fu) + 0x170;
}
void throwAt(const Entity& e, Vector3 v, Vector3 turn) {
    if (!game::exists(e)) return;
    const bool ped = ENTITY::IS_ENTITY_A_PED(e) != FALSE;
    if (ped && PED::IS_PED_IN_ANY_VEHICLE(e, FALSE, FALSE, FALSE)) return;
    for (const Launch& l : g_launches) if (l.e == e) return;
    if (g_launches.size() >= 64) return;
    if (ped) {
        PED::SET_PED_CAN_RAGDOLL(e, TRUE);
        if (PED::IS_PED_HUMAN(e) && !ENTITY::IS_ENTITY_DEAD(e)) {
            TASK::CLEAR_PED_TASKS_IMMEDIATELY(e, FALSE, FALSE);
            vh::invoke<void>(kTaskKnockedOut, e, 1.0f, FALSE);
        }
    } else {
        vh::invoke<void>(kSetEntityDynamic, e, TRUE);
        vh::invoke<void>(kActivatePhysics, e);
    }
    g_launches.push_back({e, v, g_now + 0.6, ped, 0, turn});
}
void tick(double now) {
    g_now = now;
    for (size_t i = 0; i < g_launches.size();) {
        Launch& l = g_launches[i];
        const bool turns = l.turn.x || l.turn.y || l.turn.z, there = game::exists(l.e);
        const float asked = std::sqrt(l.v.x * l.v.x + l.v.y * l.v.y + l.v.z * l.v.z);
        if (there) l.best = std::max(l.best, ENTITY::GET_ENTITY_SPEED(l.e));
        if (now > l.until || l.frames >= (turns && l.ped ? 10 : 3) || !there) {
            g_launches.erase(g_launches.begin() + long(i));
            continue;
        }
        if (!l.ped || PED::IS_PED_RAGDOLL(l.e) || ENTITY::IS_ENTITY_DEAD(l.e) || !PED::IS_PED_HUMAN(l.e)) {
            if (!l.ped) vh::invoke<void>(kActivatePhysics, l.e);
            // A body that has only just gone limp can shrug the first pushes off: they go on until it flies.
            const bool flies = l.best > asked * .5f;
            if (l.ped && !flies) l.frames = 0;
            if (l.frames < 3 && !(l.ped && flies && l.frames > 0)) ENTITY::SET_ENTITY_VELOCITY(l.e, l.v);
            if (turns) ENTITY::SET_ENTITY_ANGULAR_VELOCITY(l.e, l.turn);  // or a limp body glides off standing up
            ++l.frames;
        } else if (l.age == 3) {  // still on their feet: once more, from a clean slate
            TASK::CLEAR_PED_TASKS_IMMEDIATELY(l.e, FALSE, FALSE);
            vh::invoke<void>(kTaskKnockedOut, l.e, 1.0f, FALSE);
        }
        ++l.age, ++i;
    }
}
}  // namespace hero

// ---- sh_powers.cpp ------------------------------------------------------------------------------------------------
namespace features {
namespace {
uint64_t g_guardUntil = 0;
Ped g_ped;            // who is guarded now
bool g_guarded = false;
int g_savedProofs = 0;
struct Shielded { Entity e; uint64_t until; int saved; };
std::vector<Shielded> g_shielded;
constexpr int kLiftedHealth = 100000;
constexpr float kDentSize = 0.85f, kDentShake = 0.6f;  // Riptide's Hulk strength
struct Protected { Entity car; uint64_t until; float engineKeep; int oldMax, oldHealth; };
std::vector<Protected> g_protected;

Hash fistHash(const Ped& me) {
    const Hash h = WEAPON::_GET_DEFAULT_UNARMED_WEAPON_HASH(me);
    return h ? h : 0x5595784Fu;  // "Unarmed"
}
void guard(const Ped& p, bool fresh) {
    if (fresh) g_savedProofs = int(ENTITY::GET_ENTITY_PROOFS(p));
    ENTITY::SET_ENTITY_PROOFS(p, 0xFFFF, FALSE);
    ENTITY::SET_ENTITY_INVINCIBLE(p, TRUE);
    ENTITY::SET_ENTITY_CAN_BE_DAMAGED(p, FALSE);
    // Never while already down: a ped that can't ragdoll can't get up from one either.
    PED::SET_PED_CAN_RAGDOLL(p, PED::IS_PED_RAGDOLL(p) ? TRUE : FALSE);
}
void unguard() {
    if (!g_guarded) return;
    g_guarded = false;
    if (!ENTITY::DOES_ENTITY_EXIST(g_ped)) return;
    ENTITY::SET_ENTITY_PROOFS(g_ped, g_savedProofs, FALSE);
    ENTITY::SET_ENTITY_INVINCIBLE(g_ped, FALSE);
    ENTITY::SET_ENTITY_CAN_BE_DAMAGED(g_ped, TRUE);
    PED::SET_PED_CAN_RAGDOLL(g_ped, TRUE);
}
// Everyone and everything else near a dent's blast is proof against it for a moment.
void shield(const Entity& e, uint64_t now) {
    if (!ENTITY::DOES_ENTITY_EXIST(e)) return;
    for (Shielded& s : g_shielded) if (s.e == e) return (void)(s.until = std::max(s.until, now + 1500));
    if (g_shielded.size() >= 32) return;
    g_shielded.push_back({e, now + 1500, int(ENTITY::GET_ENTITY_PROOFS(e))});
    ENTITY::SET_ENTITY_PROOFS(e, 0xFFFF, FALSE);
}
}  // namespace

bool thrown(const Entity& e) {
    for (const auto& l : hero::g_launches) if (l.e == e) return true;
    return false;
}
bool bareHanded(const Ped& me) {
    alignas(16) uint64_t cell[2] = {};
    WEAPON::GET_CURRENT_PED_WEAPON(me, reinterpret_cast<Any>(&cell[0]), 0, TRUE);
    const Hash h = Hash(cell[0] & 0xFFFFFFFFull);
    return h == 0 || h == 0x5595784Fu || h == fistHash(me);
}
// The round that takes a head off: a heavy sniper rifle's, silent, from close by (Riptide 1.18).
bool burstHeadOf(const Ped& me, const Entity& e, int way) {
    constexpr Hash kHeavySniperVI = 0xF6F083A9u;
    static const int kHeadBone = int(util::joaat("skel_head"));
    const Vector3 h = game::bone(e, kHeadBone), m = ENTITY::GET_ENTITY_COORDS(me, FALSE);
    float dx = h.x - m.x, dy = h.y - m.y;
    const float l = std::sqrt(dx * dx + dy * dy);
    if (l < 0.05f || dist2(h, ENTITY::GET_ENTITY_COORDS(e, FALSE)) > 2.5f * 2.5f) return false;
    dx /= l, dy /= l;
    Vector3 from, to;
    if (way > 1) from = vec(h.x - dx * .5f, h.y - dy * .5f, h.z), to = vec(h.x + dx * .2f, h.y + dy * .2f, h.z);
    else {
        const float s = way ? .5f : .12f, up = way ? .12f : .55f;
        from = vec(h.x + dx * s, h.y + dy * s, h.z + .06f + up), to = vec(h.x - dx * s * .3f, h.y - dy * s * .3f, h.z + .06f - up * .4f);
    }
    MISC::SHOOT_SINGLE_BULLET_BETWEEN_COORDS(from, to, 1000, TRUE, kHeavySniperVI, me, FALSE, 300.f, TRUE);
    return true;
}
// The dent a Hulk strength punch leaves: a small blast in the panel, with the car's health lifted out of its reach.
void dentCar(const Ped& me, const Entity& car, float force) {
    if (!ENTITY::DOES_ENTITY_EXIST(car)) return;
    const uint64_t now = GetTickCount64();
    VEHICLE::SET_VEHICLE_CAN_BE_VISIBLY_DAMAGED(car, TRUE);
    VEHICLE::SET_VEHICLE_EXPLODES_ON_HIGH_EXPLOSION_DAMAGE(car, FALSE);
    VEHICLE::SET_DISABLE_VEHICLE_PETROL_TANK_DAMAGE(car, TRUE);
    const float keep = std::max(150.f, VEHICLE::GET_VEHICLE_ENGINE_HEALTH(car) * 0.7f);
    bool heldUp = false;
    for (Protected& p : g_protected) if (p.car == car) p.until = now + 4000, heldUp = true;
    if (!heldUp && g_protected.size() < 16) {
        const int mx = ENTITY::GET_ENTITY_MAX_HEALTH(car, FALSE), hp = ENTITY::GET_ENTITY_HEALTH(car);
        g_protected.push_back({car, now + 4000, keep, mx > 0 ? mx : 1000, hp > 0 ? hp : 1000});
        ENTITY::SET_ENTITY_MAX_HEALTH(car, kLiftedHealth);
        ENTITY::SET_ENTITY_HEALTH(car, kLiftedHealth, Entity{}, FALSE, FALSE);
    }
    VEHICLE::SET_VEHICLE_PETROL_TANK_HEALTH(car, 1000.f);
    const Vector3 l = ENTITY::GET_OFFSET_FROM_ENTITY_GIVEN_WORLD_COORDS(car, ENTITY::GET_ENTITY_COORDS(me, FALSE));
    float bx0 = -0.95f, bx1 = 0.95f, by0 = -2.3f, by1 = 2.3f;
    engine::Vec3 mn, mx;
    if (hitbox::bounds(game::modelOf(car), &mn, &mx) && mx.x - mn.x > .8f && mx.x - mn.x < 6.f && mx.y - mn.y > 1.5f && mx.y - mn.y < 25.f && mn.x < 0 && mx.x > 0 && mn.y < 0 && mx.y > 0)
        bx0 = mn.x, bx1 = mx.x, by0 = mn.y, by1 = mx.y;
    Vector3 s = vec(std::clamp(l.x, bx0, bx1), std::clamp(l.y, by0, by1), std::clamp(l.z, -0.3f, 0.5f));
    const float ox = l.x - s.x, oy = l.y - s.y, ol = std::sqrt(ox * ox + oy * oy);
    if (ol > 0.01f) s.x -= ox / ol * 0.15f, s.y -= oy / ol * 0.15f;
    const Vector3 at = ENTITY::GET_OFFSET_FROM_ENTITY_IN_WORLD_COORDS(car, s);
    superhuman::guardFor(1.5);
    for (const Vehicle& o : game::nearbyVehicles(16.f, 12)) if (!(o == car)) shield(o, now);
    for (const Ped& o : game::nearbyPeds(6.f, 12)) shield(o, now);
    // PengVIn: the blast carries the Hulk's name, so the game can hold a wrecked car against him (hulk-mode.ini).
    if (superhuman::g_police) FIRE::ADD_OWNED_EXPLOSION(me, at, 0, kDentSize * force, FALSE, TRUE, kDentShake * force);
    else FIRE::ADD_EXPLOSION(at, 0, kDentSize * force, FALSE, TRUE, kDentShake * force);
    const bool right = l.x > 0, front = l.y > 0;
    const int corner = (front ? 0 : 2) + (right ? 1 : 0);  // 0 front left, 1 front right, 2 rear left, 3 rear right; 4 bonnet, 5 boot
    if (force > 0.9f) {
        VEHICLE::REMOVE_VEHICLE_WINDOW(car, corner);
        VEHICLE::SET_VEHICLE_DOOR_BROKEN(car, std::fabs(s.y) > by1 - 0.2f || s.y < by0 + 0.2f ? (front ? 4 : 5) : corner, FALSE);
    }
    const float body = VEHICLE::GET_VEHICLE_BODY_HEALTH(car);
    if (body > 0.f) VEHICLE::SET_VEHICLE_BODY_HEALTH(car, std::max(50.f, body - 750.f * force));
}
// A few metres up it ends the fall the game is tracking, so the game plays its ordinary landing instead of the curl-up one.
bool quickLand(const Ped& p, QuickLand& q, float vx, float vy, float vz, float taller) {
    if (q.done || vz > -9.f) return false;
    float above = ENTITY::GET_ENTITY_HEIGHT_ABOVE_GROUND(p, FALSE);
    if (above < 0.f) return false;
    above -= taller;
    if (above > 4.f + std::min(3.f, -vz / 30.f)) return false;
    q.done = true, q.mode = 1;
    if (above < 0.6f) return false;  // already touching down: too late to change the landing
    TASK::CLEAR_PED_TASKS_IMMEDIATELY(p, FALSE, FALSE);
    ENTITY::SET_ENTITY_VELOCITY(p, vec(vx, vy, vz));
    return true;
}
void tick() {
    const uint64_t now = GetTickCount64();
    static uint64_t slow = 0;
    const Ped me = game::me();
    if (g_guarded && !(g_ped == me)) unguard();
    if (now < g_guardUntil && game::exists(me)) {
        if (!g_guarded || now >= slow) guard(me, !g_guarded), slow = now + 500;
        g_guarded = true, g_ped = me;
    } else unguard();
    for (size_t i = 0; i < g_shielded.size();) {
        Shielded& s = g_shielded[i];
        const bool there = ENTITY::DOES_ENTITY_EXIST(s.e) != FALSE;
        if (there && now < s.until) { ++i; continue; }
        if (there) ENTITY::SET_ENTITY_PROOFS(s.e, s.saved, FALSE);
        g_shielded.erase(g_shielded.begin() + long(i));
    }
    for (size_t i = 0; i < g_protected.size();) {
        Protected& p = g_protected[i];
        const bool there = ENTITY::DOES_ENTITY_EXIST(p.car) != FALSE;
        if (there) {
            if (VEHICLE::GET_VEHICLE_ENGINE_HEALTH(p.car) < p.engineKeep) VEHICLE::SET_VEHICLE_ENGINE_HEALTH(p.car, p.engineKeep);
            if (VEHICLE::GET_VEHICLE_PETROL_TANK_HEALTH(p.car) < 600.f) VEHICLE::SET_VEHICLE_PETROL_TANK_HEALTH(p.car, 600.f);
            if (now < p.until) { ++i; continue; }
            // Back to its own health, less some of what the blast took, never down to a wreck.
            const int lost = std::max(0, kLiftedHealth - ENTITY::GET_ENTITY_HEALTH(p.car));
            ENTITY::SET_ENTITY_MAX_HEALTH(p.car, p.oldMax);
            ENTITY::SET_ENTITY_HEALTH(p.car, std::max(std::max(1, p.oldHealth * 4 / 10), p.oldHealth - lost), Entity{}, FALSE, FALSE);
            VEHICLE::SET_DISABLE_VEHICLE_PETROL_TANK_DAMAGE(p.car, FALSE);
            VEHICLE::SET_VEHICLE_EXPLODES_ON_HIGH_EXPLOSION_DAMAGE(p.car, TRUE);
        }
        g_protected.erase(g_protected.begin() + long(i));
    }
}
}  // namespace features
namespace superhuman {
bool g_police = true;
void guardFor(double secs) { features::g_guardUntil = std::max(features::g_guardUntil, GetTickCount64() + uint64_t(secs * 1000.0)); }
}  // namespace superhuman

// ---- flightsound --------------------------------------------------------------------------------------------------
namespace flightsound {
void ready() {}
void play(Sound which, float volume, float rate) { hulk_sound(int(which), volume, rate); }
void playAt(Sound which, const Vector3& at, float volume, float rate) {
    const float d = game::dist(at, CAM::GET_FINAL_RENDERED_CAM_COORD()) * (which == Blast ? .5f : 1.f);
    if (!(d < 500.f)) return;
    hulk_sound(int(which), std::fmin(volume, 1.f) * (d > 8.f ? std::pow(8.f / d, .85f) : 1.f), rate);
}
}  // namespace flightsound

// ---- bodyshape.cpp: the skeleton, and the three routines the poses ride on ---------------------------------------------
namespace bodyshape {
namespace {
constexpr uint64_t kSkelPose = 0x04DA5740u, kSkelUpdate = 0x04DA4DB0u, kBoneIndex = 0x000746E0u, kMotionJob = 0x0435EC20u, kClothJob = 0x048B0590u;
constexpr uint64_t kImageSize = 0x0B06D000u;
uintptr_t g_base = 0;
using Fn = uintptr_t(__fastcall*)(uintptr_t, uintptr_t, uintptr_t, uintptr_t);
using Stage = void (*)(uintptr_t);
struct Site {
    const char* what;
    uint64_t rva;
    uint8_t sig[24];
    size_t n;
    uintptr_t detour;
    alignas(8) uintptr_t original = 0;
    uint64_t handle = 0;
    int kind = 0;
    bool in = false;
    std::atomic<Stage> before{nullptr}, after{nullptr};
    std::atomic<int> busy{0};
    std::string why;
};
template <int I> uintptr_t __fastcall detour(uintptr_t a, uintptr_t b, uintptr_t c, uintptr_t d);
Site g_site[3] = {
    {"pose", kSkelPose, {0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0x28, 0x01, 0x00, 0x00}, 19, reinterpret_cast<uintptr_t>(&detour<0>)},
    {"motion job", kMotionJob, {0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x78}, 13, reinterpret_cast<uintptr_t>(&detour<1>)},
    {"cloth job", kClothJob, {0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0xB8, 0x38, 0x84, 0x00, 0x00}, 17, reinterpret_cast<uintptr_t>(&detour<2>)},
};
template <int I> uintptr_t __fastcall detour(uintptr_t a, uintptr_t b, uintptr_t c, uintptr_t d) {
    Site& s = g_site[I];
    s.busy.fetch_add(1, std::memory_order_acq_rel);
    // The stages guard themselves (flightpose.cpp): nothing leaves them but a return.
    if (I) if (const Stage f = s.before.load(std::memory_order_acquire)) f(a);
    const auto orig = reinterpret_cast<Fn>(__atomic_load_n(&s.original, __ATOMIC_ACQUIRE));
    const uintptr_t ret = orig ? orig(a, b, c, d) : 0;
    if (const Stage f = s.after.load(std::memory_order_acquire)) f(a);
    s.busy.fetch_sub(1, std::memory_order_acq_rel);
    return ret;
}
bool peek(uintptr_t a, void* out, size_t n) {
    PV_TRY {
        memcpy(out, reinterpret_cast<const void*>(a), n);
        return true;
    } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}
template <class T> bool rd(uintptr_t a, T& v) { return a > 0x10000 && peek(a, &v, sizeof(T)); }
bool inImage(uintptr_t a) { return a >= g_base && a < g_base + kImageSize; }
bool readable(uintptr_t a, size_t n) {
    MEMORY_BASIC_INFORMATION mi{};
    if (a < 0x10000 || !n || !VirtualQuery(reinterpret_cast<const void*>(a), &mi, sizeof mi) || mi.State != MEM_COMMIT || (mi.Protect & (PAGE_GUARD | PAGE_NOACCESS))) return false;
    return a + n <= reinterpret_cast<uintptr_t>(mi.BaseAddress) + mi.RegionSize;
}
uintptr_t getter(uintptr_t fn, uintptr_t ctx) {
    PV_TRY {
        return reinterpret_cast<uintptr_t (__fastcall*)(uintptr_t)>(fn)(ctx);
    } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        return 0;
    }
}
std::string install(Site& s) {
    if (s.in) return "";
    if (!s.why.empty()) return s.why;
    const int rc = pv_detour_install(g_base + s.rva, s.sig, s.n, s.detour, &s.original, &s.handle, &s.kind);
    s.in = rc == 0;
    if (!s.in) s.why = std::string("the game's ") + s.what + " routine can't be followed (" + std::to_string(rc) + ")";
    util::log("%s routine: %s", s.what, s.in ? "in place" : s.why.c_str());
    return s.why;
}
}  // namespace

// As the mod loads, before the game's threads run these: they only pass through until the Hulk's stages are set.
void hookEarly() {
    g_base = reinterpret_cast<uintptr_t>(getGameBase());
    if (!g_base) return;
    for (Site& s : g_site) install(s);
}
void unhook() {
    for (Site& s : g_site) s.before.store(nullptr), s.after.store(nullptr);
    for (int i = 2; i >= 0; --i)
        if (Site& s = g_site[i]; s.in) pv_detour_remove(g_base + s.rva, s.handle, s.kind), s.in = false;
    for (Site& s : g_site)
        for (int i = 0; i < 2000 && s.busy.load(std::memory_order_acquire) > 0; ++i) Sleep(1);
}
std::string useExtraPoseStage(void (*stage)(uintptr_t)) {
    if (!g_base) return "no game image";
    const std::string why = install(g_site[0]);
    if (why.empty()) g_site[0].after.store(stage, std::memory_order_release);
    return why;
}
std::string useFrameStages(void (*built)(uintptr_t), void (*beforeCloth)(uintptr_t), void (*afterCloth)(uintptr_t)) {
    for (int i : {1, 2}) if (const std::string why = install(g_site[i]); !why.empty()) return why;
    g_site[1].after.store(built, std::memory_order_release);
    g_site[2].before.store(beforeCloth, std::memory_order_release);
    g_site[2].after.store(afterCloth, std::memory_order_release);
    return "";
}
uintptr_t skeletonOf(uint64_t ped) {
    uintptr_t vt = 0, fn = 0, buf = 0;
    if (!g_base || !ped || !rd(ped, vt) || !inImage(vt) || !rd(vt + 0xA8, fn) || !inImage(fn)) return 0;
    const uintptr_t obj = getter(fn, ped);
    int32_t n = 0;
    uint32_t p = 0, n0 = 0, count = 0;
    if (obj < 0x10000 || !rd(obj, buf) || !rd(obj + 0x14, p) || !rd(obj + 0x1D0, n0) || !rd(obj + 0x1D4, count) || !rd(obj + 0x1D8, n)) return 0;
    if (n <= 0 || n > 2048 || !count || count > 4096 || !p || p > 48 || n0 > count) return 0;
    return readable(buf, size_t(2 * n + 1) * 48 + size_t(count) * 4) ? obj : 0;
}
int boneIndexOf(uintptr_t skel, const char* name) {
    if (!skel) return -1;
    int ix = -1;
    const uint32_t id = util::joaat(name);
    PV_TRY {
        if (!reinterpret_cast<bool (__fastcall*)(uintptr_t, uint32_t, int*)>(g_base + kBoneIndex)(skel, id, &ix)) ix = -1;
    } PV_EXCEPT (EXCEPTION_EXECUTE_HANDLER) {
        ix = -1;
    }
    return ix;
}
void rebuildSkeleton(uintptr_t skel) { reinterpret_cast<void (__fastcall*)(uintptr_t)>(g_base + kSkelUpdate)(skel); }
}  // namespace bodyshape
