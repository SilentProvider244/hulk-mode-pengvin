// The declarations Riptide's Hulk files need on top of the Linux port's kerosene.h (Riptide's kerosene.h, core.h and
// superhuman.h, MIT). What stands behind them is in mod/base.cpp.
#pragma once
#include "../upstream/src/kerosene.h"

#include <mutex>
#include <vector>

namespace game {
Vector3 bone(const Entity& ped, int tag);  // where a bone is; 0,0,0: they have none like it, or no body right now
bool rayHit(Vector3 from, Vector3 to, int flags, const Entity& ignore, Entity* hitEnt, Vector3* hitAt, Vector3* normal);
}  // namespace game
namespace restricted { void ownInputs(bool melee, bool jump); }
namespace world { float speed(); }
namespace pfx {
bool ready();
int start(uint32_t fx, Vector3 at, float scale, Vector3 rot = Vector3{});
void once(uint32_t fx, Vector3 at, float scale, Vector3 rot = Vector3{});
void release(int& h);
void stop(int& h);
void tick(double now);
void timed(uint32_t fx, Vector3 at, float scale, double secs, Vector3 rot = Vector3{});
void stopAll();
}  // namespace pfx
namespace fun { bool fairTarget(const Entity& e); }
namespace hitbox { bool bounds(uint64_t model, engine::Vec3* mn, engine::Vec3* mx); }
namespace hulk {
void tick(double now, float dt);
bool active();
uint32_t hiddenButtons();
void reset();
void loadSettings();
}  // namespace hulk
namespace hero {
int boneTag(const std::string& name);
void throwAt(const Entity& e, Vector3 v, Vector3 turn = {});
void tick(double now);
}  // namespace hero
namespace flightfx {
struct Settings { bool boom = true, dust = true, cracks = true, rubble = true; bool spray = true; float dustAmount = 1.f; int crackLook = 0; };
Settings& settings();
void ready(Vector3 at);
void hit(Vector3 at, Vector3 normal, float k, bool landing, double now, float crack = -1);
void softly(Vector3 at, Vector3 normal, float k, double now);
void tick(double now);
void overWater(const Vector3& me, const Vector3& vel, float water, double now, float dt);
void clear();
int mark(uint32_t type, Vector3 at, Vector3 up, Vector3 along, float width, float height, float secs, float alpha);
void scorch(Vector3 at, Vector3 normal, Vector3 along, float size, float secs);
struct Look { int crackMode; uint32_t crackType; float crackWide; uint32_t roll, dirt; float dustSize; bool dustOnce; };
struct Ring { int waves = 6, puffs = 9; float first = .02f, last = .45f, lead = .3f, size = .3f, alpha = .45f, r = .9f, g = .78f, b = .62f; uint32_t type = 0; };
Ring& ring();
Look& look();
}  // namespace flightfx
namespace flightsound {
enum Sound { Whoosh, TakeOff, Land, Wall, Step, Punch, Car, Crash, Glass, Clap, Blast, Boom, kSounds };
void ready();
void play(Sound which, float volume, float rate = 1.f);
void playAt(Sound which, const Vector3& at, float volume = 1.f, float rate = 1.f);
}  // namespace flightsound
namespace bodyshape {
std::string useExtraPoseStage(void (*stage)(uintptr_t skel));
std::string useFrameStages(void (*built)(uintptr_t job), void (*beforeCloth)(uintptr_t job), void (*afterCloth)(uintptr_t job));
uintptr_t skeletonOf(uint64_t pedObj);
int boneIndexOf(uintptr_t skel, const char* name);
void rebuildSkeleton(uintptr_t skel);
void unhook();  // every detour out again, and nobody left inside one
}  // namespace bodyshape
namespace rflight { struct Body; }
namespace rfight { struct Rig; }
namespace flightpose {
// Riptide 1.19.0: whole-body flying animation, written into the skeleton like the game's own animation (not on top of
// it). Poses in flight_anims.ini. Script fiber only.
bool load(bool force = false);         // flight_anims.ini (written with the defaults when missing or older)
bool known(const std::string& pose);   // that pose is in flight_anims.ini
// weights per pose name (0..1, eased by the caller); master = how much of the whole body it takes (0 gives it back)
void mix(const Ped& me, const std::vector<std::pair<std::string, float>>& weights, float master, float speed);
// Riptide Flight: one ready-made body (rflight.h). false: the game's skeleton can't be posed (state() says why). The lean
// of the whole body (tilt and bank, degrees) is the caller's to put on the ped's own rotation; here it only tells how low
// the legs reach. fit: what this pose needs to stand right.
struct Fit {
    float low = -0.95f;                // the lowest point of the legs, from the hips (m, below is negative)
    float hipHeight = 0.95f;           // the hips over the soles, standing
    Vector3 hips{};                    // the hips from the ped's own position, in the body's own axes (right, ahead, up)
};
bool show(const Ped& me, const rflight::Body& body, double tilt, double bank, float master, Fit* fit);
// The whole skeleton moved as one from the ped's own place: leaned about the hips and set `up` metres higher. For the
// moment the game has the ped again and the pose is still easing out; zeros while flying.
void carry(double tilt, double bank, float up);
bool rig(const Ped& me, rfight::Rig* out);  // where this body's joints sit, for rfight.h; false: can't tell
void turnRound();                      // the body was seen facing backwards after all
void wind(bool on, Vector3 v);          // hair and clothes move as if the body went at v (m/s), whatever its real speed
void end();                            // given back at once
bool running();                        // the stage is in place and posing this ped
std::string state();                   // for the log
// Somebody else, posed the same way (1.23.0), one person at a time: a new `who` replaces the last one. Your own body's
// state is never touched. As show(who, body, 0, 0, master, fit) and rig(); endOther gives them back at once.
bool showOther(const Ped& who, const rflight::Body& body, float master, Fit* fit);
bool rigOther(const Ped& who, rfight::Rig* out);
void endOther();
}  // namespace flightpose
