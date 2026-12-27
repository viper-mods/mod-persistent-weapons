# Persistent Weapons (`viper_persistent_weapons`)

A freestanding `#![no_std]` VIper mod for GTA VI that automatically persists Jason and Lucia's carried and picked-up weapons (and ammo) to disk so a game crash or reload never wipes out your guns.

## Features

- **Per-Protagonist Tracking**: Tracks **Jason** and **Lucia** independently in `mods/viper-persistent-weapons/jason_weapons.toml` and `lucia_weapons.toml`.
- **Automatic Pick-Up Detection & Debounced Atomic Saves**: Continuously watches your inventory in free roam and merges newly picked-up ground/enemy weapons and ammo updates to disk after a quiet debounce window (default 2 seconds) using atomic file writes — zero frame hitches, zero disk spam, and immune to temporary mission disarms.
- **Crash-Safe Free-Roam Auto-Restore**: On game load, session start, or character switch, waits until you are safely spawned in free roam (not in a cutscene or dead) and restores any saved weapons missing from your inventory, handling asynchronous weapon model streaming cleanly across frames.
- **Optional Ammo Top-Up**: Restores saved ammo counts (only topping up; never reduces ammo if you already carry more).
- **In-Game Menu & Launcher UI**:
  - Open the menu using the auto-assigned key in VIper Launcher → **Key Bindings** (`Persistent Weapons`).
  - Toggle **Auto-Restore**, **Persist Jason**, **Persist Lucia**, **Restore Ammo**, and **Notifications**.
  - Trigger **Save Current Loadout Now** (exact snapshot), **Restore Saved Loadout**, or **Clear Saved Loadout** anytime (also available as optional rebindable actions).
  - Live readout of saved weapon counts for Jason and Lucia.

## Building

```sh
rustup target add x86_64-pc-windows-msvc
cargo build --release --locked
```

The built DLL is `target/x86_64-pc-windows-msvc/release/viper_persistent_weapons.dll`.

## License

`GPL-3.0-or-later` — see [LICENSE](LICENSE).
