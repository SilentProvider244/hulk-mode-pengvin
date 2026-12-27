# Hulk Mode for PengVIn (a port)

**This is a port, not our own mod.** Hulk Mode is part of **Riptide by Dev-gu**: the moves, powers, poses and sounds are theirs. Riptide builds on **Kerosene by ACDevkit** and its contributors. This repository takes Hulk Mode out of Riptide 1.26.1 and makes it run on Linux with PengVIn, on its own and next to Kerosene.

English and German, following the language of the system.

| | Keyboard (US layout) | Controller |
|---|---|---|
| Change and back | Insert | L3 + D-pad right |
| Hit (hold: keep going) | Left mouse button or X | Square / X |
| Super jump | Space | Cross / A |
| Grab and fling | Y | Triangle / Y |
| Finisher | B | Circle / B |
| Ground pound, in the air a dive | Z | D-pad down |
| Hurl a person or a car | T | D-pad right |
| Thunderclap | G | D-pad left |
| Roar | U | D-pad up |

The powers work on foot with no weapon in hand. You cannot be hurt as the Hulk. You cannot change in a vehicle, and you should not change in the middle of a mission: it expects its own character.

Keys and strength are in `hulk-mode.ini` in the mod's data folder (`mods/.pengvin/data/hulk-mode`), read when the game starts.

The police react to the Hulk: people and cars he hits count as his doing. `polizei_reagiert = 0` in `hulk-mode.ini` leaves cars out of it, as in the original.

> **This mod is designed to work on a NON-OFFICIAL port of GTA VI on PC.**
> It may be unstable or not work properly.
>
> This mod contains no files belonging to Rockstar Games, no port or files required for a port, and no bypassing of anti-piracy protections.

## What the port changes

- Only Hulk Mode, without Riptide's menu and its other powers.
- A Linux library for PengVIn, for title build 1.0.2.1. VISE is not needed.
- Hits on cars carry your name, so the police can react.
- If the body goes missing or see-through, the mod brings it back by itself.

## Install

Download the zip from [Releases](https://github.com/SilentProvider244/hulk-mode-pengvin/releases), unpack it into PengVIn's `mods` folder and switch the mod on.

## Build

    ./build.sh

You need Rust and GCC. `cargo test --release` runs the tests.

## Credits and licences

- **Riptide** by Dev-gu, MIT: Hulk Mode itself, `riptide/` and `sounds/` ([licence](licenses/LICENSE-Riptide.txt)).
- **Kerosene** by ACDevkit and contributors, MIT: `upstream/`, and the PengVIn port of Kerosene that `compat/` and `src/` come from ([licence](licenses/LICENSE-Kerosene.txt)).
- **VI Emotes** contributors, MIT: the pose engine, notice kept in `riptide/vip_pose_core.hpp`.
- **Sounds:** CC0 recordings mixed by Riptide, listed in [sounds/SOURCES.txt](sounds/SOURCES.txt).
- **Port:** SilentProvider244.

`compat/` is GPL-3.0-or-later, so the built library as a whole is too, see [LICENSE](LICENSE). The parts above stay under their own licences. Not affiliated with or endorsed by Marvel, Rockstar Games or Take-Two Interactive.
