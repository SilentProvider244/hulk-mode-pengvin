// The parts of Kerosene its game.cpp, metaped.cpp, util.cpp and asplayer.cpp ask about that Hulk Mode doesn't have:
// no menu, addons, animals, free camera or list of its own creations.
#include "../riptide/kerosene.h"
#include "../upstream/src/entities.h"
#include "../upstream/src/undo.h"

namespace addons {
void entitySpawned(int, uint64_t, const Entity&) {}
void playerModelChanged(uint64_t, uint64_t) {}
}  // namespace addons
namespace animals { bool controlling() { return false; } }
namespace entities {
void mark(const Entity&, const char*) {}
const std::vector<Seen>* all(int) { return nullptr; }  // the player's own nearby lists then
float moved(int) { return 0; }
}  // namespace entities
namespace failsafe { void beforeChange(const char*) {} }
namespace freecam {
bool active() { return false; }
bool ghostOn() { return false; }
}  // namespace freecam
namespace i18n { std::string tr(std::string_view s) { return std::string(s); } }
namespace pads {
int connectedFamily() { return pv_pad_family() == 1 ? 1 : 0; }
bool enabled() { return true; }
void padSeen() {}
bool readHid(util::Pad*, int*) { return false; }
}  // namespace pads
namespace player { State& state() { static State s; return s; } }
namespace ui {
Settings settings;
void notice(const std::string& text, bool) { showNotification(text.c_str()); }
}  // namespace ui
namespace undo {
bool ownClothesBack(double) { return true; }
void ownClothes(const Ped&, std::vector<metaped::Worn>*) {}
}  // namespace undo
// He fights with bare hands: no weapons are carried over.
namespace weapons {
std::vector<uint32_t> carriedList(const Ped&) { return {}; }
bool giveTo(const Ped&, uint32_t) { return false; }
}  // namespace weapons
namespace wine { void noteToast() {} }
