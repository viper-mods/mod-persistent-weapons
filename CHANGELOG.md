# Changelog

## v0.1.0-beta.1

- Initial beta release of **Persistent Weapons** (`viper_persistent_weapons.dll`).
- Continuous background inventory watcher for **Jason** and **Lucia** separately (detects newly picked-up ground/enemy weapons and ammo changes).
- Debounced, atomic per-protagonist TOML persistence (`mods/viper-persistent-weapons/jason_weapons.toml` and `lucia_weapons.toml`) with zero disk spam and forward-compatible schema.
- Crash-safe, streaming-aware auto-restore in free roam (waits for spawn settle, skips cutscenes and death states, never strips existing weapons, restores missing guns and optionally tops up ammo).
- Standardized in-game VIper Mod Menu (`Key Bindings` auto-assigned) with toggles for Auto-Restore, Persist Jason, Persist Lucia, Restore Ammo, and Notifications, plus manual **Save Current Loadout Now**, **Restore Saved Loadout**, **Clear Saved Loadout**, and live saved-weapon counts.
- Custom VIper Launcher HTML settings UI (`viper_persistent_weapons.ui.html`).
