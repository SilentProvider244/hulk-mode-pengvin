// Hulk Mode (Riptide 1.26.1's hulk.cpp, MIT, (c) 2026 Dev-gu, ACDevkit and the Kerosene contributors): turning into Kyle's
// monster (the story's cs_kyle_monster) and back, his buttons, and the cap that comes off. hulkfight.cpp has his moves.
// PengVIn: without Riptide's menu. Keys and switches are in hulk-mode.ini. The key that turns you into him is a PengVIn
// hotkey (src/turn.rs), Ctrl+Shift+G unless changed there; on a pad it is L3 + the d-pad's right.
#include <cstdlib>
#include "hulkfight.h"
#include "kerosene.h"
#include "sh_powers.h"
#include "superhuman.h"

extern "C" bool hulk_key_down(int vk);  // src/api.rs
extern "C" bool hulk_turn_asked();
extern "C" int hulk_turn_key(char* out, int cap);

namespace hulk {
namespace {
using namespace hulkfight;
// ---- settings (saved in options.ini) ---------------------------------------------------------------------------
struct Opts {
    bool anyone = false;        // the powers work as anyone, not only as the Hulk
    bool tough = true;          // the Hulk can't be hurt or knocked down
    bool transformWave = true;  // turning into him sends a shockwave out
    bool noHat = true;
    bool run = true;            // the stick pushed all the way runs: A is his jump
};
Opts g_o;

enum { aTransform = hulkfight::Count, aCount };
struct Bind { const char* ini; int defKey, defPad; };
const Bind kBinds[aCount] = {
    {"schlagen", 'X', VK_GAMEPAD_X}, {"sprung", VK_SPACE, VK_GAMEPAD_A}, {"schleudern", 'Y', VK_GAMEPAD_Y}, {"schaedel", 'B', VK_GAMEPAD_B},
    {"boden", 'Z', VK_GAMEPAD_DPAD_DOWN}, {"werfen", 'T', VK_GAMEPAD_DPAD_RIGHT}, {"klatschen", 'G', VK_GAMEPAD_DPAD_LEFT}, {"bruellen", 'U', VK_GAMEPAD_DPAD_UP},
    {"verwandeln", 0, VK_GAMEPAD_DPAD_RIGHT},  // on a pad together with L3; the key is PengVIn's hotkey
};
int g_key[aCount], g_pad[aCount];
bool g_was[aCount];
const bool g_defaultsSet = [] {
    for (int a = 0; a < aCount; ++a) g_key[a] = kBinds[a].defKey, g_pad[a] = kBinds[a].defPad;
    return true;
}();

// ---- state -----------------------------------------------------------------------------------------------------
uint64_t g_kyleKey = 0;
bool g_lastHulk = false;
bool g_on = false;         // his powers are on: worked out once a frame, as the whole menu asks (active())
util::Pad g_padNow{};      // the controller as this frame found it
bool g_padThere = false;
uint32_t g_hide = 0;       // the controller buttons that are his now
float g_stand = 1.7f;      // how high the game keeps him over the ground, standing (Kyle's body about 1.7 m, a person's 1.0)
std::string g_hat = "-";   // for the lab

uint64_t kyleKey() {
    if (!g_kyleKey) g_kyleKey = util::modelKey("cs_kyle_monster");
    return g_kyleKey;
}
bool isHulk() { return game::exists(game::me()) && game::modelOf(game::me()) == kyleKey(); }
bool powersOn() { return isHulk() || g_o.anyone; }

// ---- buttons ----------------------------------------------------------------------------------------------------
bool isPad(int vk) { return vk >= VK_GAMEPAD_A && vk <= VK_GAMEPAD_RIGHT_THUMBSTICK_LEFT; }
uint32_t bitOf(int vk) {
    static const struct { int vk; uint32_t bit; } kPad[] = {{VK_GAMEPAD_A, 0x1000}, {VK_GAMEPAD_B, 0x2000}, {VK_GAMEPAD_X, 0x4000}, {VK_GAMEPAD_Y, 0x8000}, {VK_GAMEPAD_LEFT_SHOULDER, 0x0100},
        {VK_GAMEPAD_RIGHT_SHOULDER, 0x0200}, {VK_GAMEPAD_DPAD_UP, 0x0001}, {VK_GAMEPAD_DPAD_DOWN, 0x0002}, {VK_GAMEPAD_DPAD_LEFT, 0x0004}, {VK_GAMEPAD_DPAD_RIGHT, 0x0008},
        {VK_GAMEPAD_MENU, 0x0010}, {VK_GAMEPAD_VIEW, 0x0020}, {VK_GAMEPAD_LEFT_THUMBSTICK_BUTTON, 0x0040}, {VK_GAMEPAD_RIGHT_THUMBSTICK_BUTTON, 0x0080}};
    for (const auto& p : kPad) if (p.vk == vk) return p.bit;
    return 0;
}
bool padHeld(int vk) {
    if (!vk) return false;
    const util::Pad& p = g_padNow;
    if (!g_padThere) return false;
    if (vk == VK_GAMEPAD_LEFT_TRIGGER) return p.leftTrigger > 80;
    if (vk == VK_GAMEPAD_RIGHT_TRIGGER) return p.rightTrigger > 80;
    const uint32_t bit = bitOf(vk);
    if ((bit & 0xF) && (p.buttons & 0x0240)) return false;  // with RB or L3 the d-pad is a menu's, a suit's or the way back
    return (p.buttons & bit) != 0;
}
bool keyHeld(int vk) { return vk && hulk_key_down(vk); }
// L3 + the d-pad's right (or another button, hulk-mode.ini) turns him.
bool turnHeld() {
    if (keyHeld(g_key[aTransform])) return true;
    const uint32_t bit = bitOf(g_pad[aTransform]);
    return g_padThere && bit && (g_padNow.buttons & (0x0040 | bit)) == (0x0040 | bit) && !(g_padNow.buttons & 0x0200);
}
// Which of the two was used last.
bool usingPad() {
    static bool pad = false;
    const util::Pad& p = g_padNow;
    if (g_padThere && (p.buttons || std::abs(int(p.lx)) > 9000 || std::abs(int(p.ly)) > 9000 || std::abs(int(p.rx)) > 9000 || std::abs(int(p.ry)) > 9000)) pad = true;
    else if (keyHeld('W') || keyHeld('A') || keyHeld('S') || keyHeld('D') || keyHeld(VK_LBUTTON) || keyHeld(VK_SPACE)) pad = false;
    return pad && g_padThere;
}
bool held(int a) {
    if (a == aTransform) return turnHeld(); 
    return keyHeld(g_key[a]) || padHeld(g_pad[a]) || (a == Hit && keyHeld(VK_LBUTTON));
}

// ---- the hat ----------------------------------------------------------------------------------------------------
void hatOff(const Ped& me, double now) {
    static Ped who;
    static double next = 0;
    static int tries = 0, logs = 0;
    if (!(who == me)) who = me, next = 0, tries = 0;
    if (!g_o.noHat || now < next) return;
    next = now + (tries < 8 ? .25 : 2);  // at once as he appears, then now and then: the game may dress him again
    ++tries;
    static const std::vector<uint32_t> kHats = [] {
        std::vector<uint32_t> v;
        for (const char* n : {"hats", "helmets"}) for (const char* pre : {"", "alt", "proxy"}) v.push_back(util::joaat((std::string(pre) + n).c_str()));
        return v;
    }();
    std::vector<metaped::Worn> on;
    std::string why;
    if (!metaped::worn(me, &on, &why)) {
        g_hat = "can't read what he wears: " + why;
        if (tries <= 3) metaped::remove(me, kHats);  // unseen, but off all the same
        if (logs < 3) ++logs, util::log("hulk: hat: %s", g_hat.c_str());
        return;
    }
    int n = 0;
    for (const metaped::Worn& w : on) {
        if (std::find(kHats.begin(), kHats.end(), w.cat) == kHats.end()) continue;
        ++n;
        std::string no;
        const bool ok = tries % 2 ? metaped::remove(me, {w.cat}, &no) : metaped::removeItem(me, w.item, &no);
        if (logs < 12) ++logs, util::log("hulk: hat off: item %08X (%08X)%s%s", w.item, w.cat, ok ? "" : ", refused: ", no.c_str());
    }
    g_hat = n ? "took one off" : "none on";
    if (tries == 1 && !n) util::log("hulk: no hat on him (%zu pieces)", on.size());
}

// The key that turns him, as PengVIn has it now, and the pad's way.
std::string turnWords(bool german) {
    char key[64] = {};
    const std::string k = hulk_turn_key(key, sizeof key) > 0 ? key : "";
    return (k.empty() ? "" : k + (german ? " oder " : " or ")) + (german ? "L3 + Steuerkreuz rechts" : "L3 + D-pad right");
}
// A message in German on a German system, else in English.
void say(const char* en, const char* de) {
    const char* l = nullptr;
    for (const char* v : {"LC_ALL", "LC_MESSAGES", "LANG"})
        if ((l = std::getenv(v)) && *l) break;
    util::notify("%s", l && l[0] == 'd' && l[1] == 'e' ? de : en);
}

// The model swaps themselves (on a job's thread: loading the model waits).
void becomeNow() {
    const uint64_t k = kyleKey();
    if (!game::modelValid(k) || !game::setPlayerModel(k)) {
        say("The change didn't work (model not loaded)", "Verwandlung hat nicht geklappt (Modell nicht geladen)");
        return;
    }
    say(("HULK! " + turnWords(false) + ": back").c_str(), ("HULK! " + turnWords(true) + ": zurück").c_str());
}
// The way back and in again, as doing it by hand: a new body.
bool g_again = false;
void againNow() {
    const uint64_t k = kyleKey();
    if (game::restoreOriginal()) {
        WAIT(250);
        if (game::setPlayerModel(k)) util::log("hulk: body made anew");
        else util::log("hulk: body couldn't be made anew");
    }
    g_again = false;
}
void normalNow() {
    if (game::restoreOriginal()) say("Yourself again", "Wieder du selbst");
}

void turnInto(bool hulk) {
    if (jobs::busy()) { return; }
    if (hulk) {
        if (isHulk()) return;
        if (game::vehicle().valid()) { say("Get out of the vehicle first", "Erst aus dem Fahrzeug aussteigen"); return; }
        // Another mod's suit hides the body: it would stay on him.
        if (!ENTITY::IS_ENTITY_VISIBLE(game::me()) || ENTITY::GET_ENTITY_ALPHA(game::me()) < 40) { say("Take the suit off first", "Erst den Anzug ausziehen"); return; }
        jobs::post("Turning into the Hulk", becomeNow);
    } else {
        if (!game::transformed()) return;
        jobs::post("Back to normal", normalNow);
    }
}

// ---- is he there to see? ----------------------------------------------------------------------------------------
// He went out of sight now and then and stayed so until he was changed back and again. Looked at four times a second:
// hidden or see-through is put right at once, a pose that carries the body off is ended, and a body that isn't there is
// made anew. What was wrong is in the log.
struct Look { bool vis, ready, drawn, screen, pose; int alpha; float off; };
Look look(const Ped& me) {
    Look l{};
    l.vis = ENTITY::IS_ENTITY_VISIBLE(me), l.alpha = ENTITY::GET_ENTITY_ALPHA(me);
    l.ready = PED::IS_PED_READY_TO_RENDER(me), l.drawn = ENTITY::DOES_ENTITY_HAVE_DRAWABLE(me), l.screen = ENTITY::IS_ENTITY_ON_SCREEN(me);
    static const int kHips = hero::boneTag("SKEL_Pelvis"), kHead = hero::boneTag("SKEL_Head");
    const Vector3 at = game::coords(me), a = game::bone(me, kHips), b = game::bone(me, kHead);
    const auto far = [&](const Vector3& p) { const float d = std::hypot(std::hypot(p.x - at.x, p.y - at.y), p.z - at.z); return std::isfinite(d) ? d : 999.f; };
    l.off = std::max(far(a), far(b)), l.pose = hulkfight::busy();
    return l;
}
std::string words(const Look& l) {
    return util::fmt("visible %d, alpha %d, ready %d, drawable %d, on screen %d, bones %.1f m off, in a move %d", l.vis, l.alpha, l.ready, l.drawn, l.screen, l.off, l.pose);
}
void keepInSight(const Ped& me, double now) {
    static Ped who;
    static double next = 0, since = 0, goneSince = 0, farSince = 0, lastAgain = -100, told = 0;
    static int fixes = 0, agains = 0;
    static std::string last;
    if (!(who == me)) who = me, since = now, goneSince = farSince = 0, fixes = 0, next = now + 2.5;  // (he is still being made)
    if (now < next || g_again || jobs::busy()) return;
    next = now + .25;
    if (CAM::IS_SCREEN_FADED_OUT() || STREAMING::IS_PLAYER_SWITCH_IN_PROGRESS() || vh::invoke<BOOL>(0x5729033625EDA6F2ull)) return;
    const Look l = look(me);
    const bool hidden = !l.vis || l.alpha < 250, gone = !l.ready || !l.drawn, far = l.off > 5;
    const std::string kind = util::fmt("%d%d%d", hidden, gone, far);
    if (kind != last || now - told > 15) last = kind, told = now, util::log("hulk: sight: %s", words(l).c_str());
    if (hidden && fixes < 40) {
        ++fixes;
        if (!l.vis) ENTITY::SET_ENTITY_VISIBLE(me, TRUE);
        if (l.alpha < 250) ENTITY::RESET_ENTITY_ALPHA(me);
    }
    if (!far) farSince = 0;
    else if (!farSince) farSince = now;
    else if (now - farSince > .7) util::log("hulk: the pose carried his body off: ended"), hulkfight::reset(), farSince = now + 1;
    if (!gone) goneSince = 0;
    else if (!goneSince) goneSince = now;
    if (now - since > 60) agains = 0;
    if (gone && goneSince && now - goneSince > 1.5 && now - lastAgain > 6 && agains < 3 && !hulkfight::airborne() && !PED::IS_PED_IN_ANY_VEHICLE(me, FALSE, FALSE, FALSE)) {
        ++agains, lastAgain = now, goneSince = 0, g_again = true;
        util::log("hulk: his body is gone: made anew (%d)", agains);
        hulkfight::reset();
        jobs::post("The Hulk's body again", againNow);
    }
}

// ---- hulk-mode.ini -----------------------------------------------------------------------------------------------
int number(const std::string& v, int def, int mn, int mx) {
    char* end = nullptr;
    const long n = std::strtol(v.c_str(), &end, 0);
    return end == v.c_str() || *end || n < mn || n > mx ? def : int(n);
}
}  // namespace

void loadSettings() {
    const std::wstring path = util::dataDir() + L"hulk-mode.ini";
    util::Ini ini;
    ini.load(path);
    hulkfight::Options& f = hulkfight::options();
    // Written back with everything in it, so what can be set is there to be seen.
    const auto num = [&](const std::string& k, int* v, int mn, int mx) { *v = number(ini.get(k, ""), *v, mn, mx), ini.seti(k, *v); };
    const auto on = [&](const char* k, bool* v) { int n = *v; num(k, &n, 0, 1), *v = n != 0; };
    for (int a = 0; a < aCount; ++a) num(std::string("taste_") + kBinds[a].ini, &g_key[a], 0, 255), num(std::string("pad_") + kBinds[a].ini, &g_pad[a], 0, 255);
    if (g_key[aTransform] == 0x2D) g_key[aTransform] = 0, ini.seti("taste_verwandeln", 0);  // the old default, Insert: it is VISE's
    on("polizei_reagiert", &superhuman::g_police);
    on("unverwundbar", &g_o.tough), on("druckwelle_beim_verwandeln", &g_o.transformWave), on("ohne_muetze", &g_o.noHat), on("stick_rennt", &g_o.run);
    on("autos", &f.cars), on("ansturm", &f.ram), on("koepfe", &f.heads), on("toedlich", &f.kills), on("dellen", &f.dents), on("blut", &f.blood);
    on("kamerawackeln", &f.shake), on("landung_wirft_um", &f.landing), on("risse", &f.cracks);
    num("kraft_prozent", &f.force, 25, 400), num("sprung_prozent", &f.jump, 25, 300), num("sturz_meter_pro_sekunde", &f.slam, 20, 90), num("reichweite_prozent", &f.radius, 50, 400);
    ini.save(path, "# Hulk Mode. Tasten: Windows-Tastencodes (0 = keine), 1 = an, 0 = aus. Wird beim Start des Spiels gelesen.\n");
}

bool active() { return g_on; }
uint32_t hiddenButtons() { return g_hide; }

void tick(double now, float dt) {
    g_hide = 0;
    const Ped me = game::me();
    if (!game::exists(me)) return (void)(g_on = false);
    const bool hulk = game::modelOf(me) == kyleKey(), on = hulk || g_o.anyone;
    g_on = on;
    static bool seen = false, wasOn = false;  // the first look after loading isn't a change (a hot reload finds you the Hulk)
    if (!seen) seen = true, g_lastHulk = hulk;
    if (hulk != g_lastHulk) {
        g_lastHulk = hulk;
        g_stand = hulk ? 1.7f : 1.f;  // (he appears a little over the ground)
        util::log("hulk: %s", hulk ? "turned into the Hulk" : "back to normal");
        if (hulk && g_o.transformWave && !g_again) {
            superhuman::guardFor(1.5);
            hulkfight::wave(me, "Transformed", 9, 1.4f, false, false);
        }
    }
    if (hulk) hatOff(me, now), keepInSight(me, now);
    const bool typing = !gameInView();
    // While he isn't there only the button that turns you into him is looked at, if it has one: nothing else runs.
    hulkfight::In in;
    bool edge[aCount] = {};
    if (!on) for (bool& w : g_was) w = true;  // a button held as he appears has to be let go first
    const bool asked = hulk_turn_asked();
    if (!on && !asked && !g_key[aTransform] && !g_pad[aTransform]) {
        if (wasOn) hulkfight::reset(), restricted::ownInputs(false, false);
        wasOn = false;
        return;
    }
    g_padThere = util::padState(&g_padNow);
    if (g_padThere && (g_padNow.buttons & 0x0040)) g_hide = bitOf(g_pad[aTransform]);  // L3 is down: that button is the other half
    static bool transformWas = true;
    g_was[aTransform] = transformWas;
    for (int a = on ? 0 : int(aTransform); a < aCount; ++a) {
        const bool down = held(a);
        edge[a] = down && !g_was[a] && !typing;
        g_was[a] = down || typing;  // held as the menu closes: let go first
    }
    transformWas = g_was[aTransform];
    if (asked && !typing) edge[aTransform] = true;
    if (edge[aTransform]) {
        if (hulk) util::log("hulk: sight as you turn back: %s", words(look(me)).c_str());
        turnInto(!hulk);
    }
    if (!on) {
        if (wasOn) hulkfight::reset(), restricted::ownInputs(false, false);
        wasOn = false;
        return;
    }
    wasOn = true;
    if (g_o.tough) superhuman::guardFor(.5);

    // His body's height over the ground, learnt while he stands still.
    if (!hulkfight::busy() && !hulkfight::airborne() && PED::IS_PED_ON_FOOT(me) && !ENTITY::IS_ENTITY_IN_AIR(me) && !PED::IS_PED_FALLING(me) && !PED::IS_PED_JUMPING(me) && !PED::IS_PED_RAGDOLL(me) &&
        ENTITY::GET_ENTITY_SPEED(me) < 3.f) {
        const float a = ENTITY::GET_ENTITY_HEIGHT_ABOVE_GROUND(me, FALSE);
        if (a > .5f && a < 2.2f) g_stand += (a - g_stand) * .2f;
    }

    const bool mine = hulkfight::busy() || hulkfight::airborne() || hulkfight::can(me);
    restricted::ownInputs(mine, mine);
    in.blocked = typing;
    if (mine) {
        // The game's own punches, jump and holster stay out of it, with the menu open too.
        for (const char* c : {"INPUT_ATTACK", "INPUT_ATTACK2", "INPUT_MELEE_ATTACK", "INPUT_MELEE_ATTACK_LIGHT", "INPUT_MELEE_ATTACK_HEAVY", "INPUT_MELEE_GRAPPLE", "INPUT_MELEE_GRAPPLE_ATTACK",
                              "INPUT_MELEE_COUNTER", "INPUT_MELEE_BLOCK", "INPUT_JUMP", "INPUT_DIVE", "INPUT_TOGGLE_HOLSTER"})
            PAD::DISABLE_CONTROL_ACTION(0, util::joaat(c), TRUE);
        if (!typing) {
            const hulkfight::Options& f = hulkfight::options();
            g_hide |= bitOf(VK_GAMEPAD_X);  // the game's jump, and its punch next to somebody (Space and X on a keyboard too)
            if (usingPad()) for (int a = 0; a < hulkfight::Count; ++a) {
                // With nobody to take hold of, those two stay the game's (Y gets into a car).
                if (f.on[a] && ((a != RagDoll && a != Crush) || hulkfight::busy() || hulkfight::personNear(me))) g_hide |= bitOf(g_pad[a]);
            }
            for (int a = 0; a < hulkfight::Count; ++a) in.pressed[a] = edge[a];
            in.held = held(Hit);
            const auto k = [](int vk) { return float(keyHeld(vk)); };
            const util::Pad p = g_padThere ? g_padNow : util::Pad{};
            const float sx = p.lx / 32767.f, sy = p.ly / 32767.f, l = std::hypot(sx, sy);
            in.x = k('D') - k('A') + (l > .25f ? sx : 0), in.y = k('W') - k('S') + (l > .25f ? sy : 0);
            // A is his jump, so on a controller the stick alone makes him run.
            if (g_o.run && usingPad() && l > .92f && !hulkfight::busy()) PAD::SET_CONTROL_VALUE_NEXT_FRAME(0, util::joaat("INPUT_SPRINT"), 1.f);
        }
    }
    hulkfight::tick(me, now, dt, g_stand, in);
}

void reset() {
    hulkfight::reset();
    restricted::ownInputs(false, false);
}

}  // namespace hulk
