// The parts of Riptide's Superhuman powers the Hulk uses (sh_powers.h, MIT); mod/base.cpp has them.
#pragma once
#include "kerosene.h"
namespace features {
bool burstHeadOf(const Ped& me, const Entity& e, int way = 2);
void dentCar(const Ped& me, const Entity& car, float force);
bool thrown(const Entity& e);
bool bareHanded(const Ped& me);
struct QuickLand { bool done = false; int mode = -1; };
bool quickLand(const Ped& p, QuickLand& q, float vx, float vy, float vz, float taller = 0.f);
void tick();
}  // namespace features
