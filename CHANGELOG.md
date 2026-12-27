# Changelog

## v0.1.0-beta.3

- **CRITICAL FIX (Pickup & Cash Transaction Safety)**:
  - Stopped calling `Ped::give_item` (`Inventory_AddItemsChecked`) on duffel/stash bag container hashes (`0x0F8B3AA4` / `0x8C703474`) and explicitly excluded `CURRENCY_CASH` (`0x7C407083`) from bag loot restoration — calling `Inventory_AddItemsChecked` on container entities or cash can wedge RAGE9 pickup transactions or cap wallet cash, preventing money/body pickups from registering.
  - Filtered bag-loot tree inspection strictly to verified loot slot `0xE2F17C38`, removed raw `HANDS` `ITEM_KEY` probing, and throttled optional bag-loot scans from 500ms to 5s.
  - Changed `persist_stash_bags` (**Stash Bag Loot Sync (Experimental)**) to **OFF by default** so default operation touches ONLY weapon & ammo SDK APIs with zero raw inventory-tree native calls or `give_item` transactions.

## v0.1.0-beta.2

- Added **Persist Carried Stash Bags** (`persist_stash_bags`, ON by default): inspects Jason and Lucia's verified GTA VI `1.0.2.1` carried-bag inventory tree (`0xADD53A2D` / slot `0x5E21B84F` -> slot `0x2A0DE6F6`, with fallback for verified bag hashes `0x0F8B3AA4` / `0x8C703474`), persists carried duffel/stash bags and their loot contents to `jason_weapons.toml` / `lucia_weapons.toml`, and restores missing stash bags and bag-loot stacks safely via RAGE9 inventory transactions after crashes/reloads.
- Added **Persist Carried Stash Bags** toggle to both the in-game VIper menu and the Launcher HTML settings UI, plus live weapon (`w`) & stash bag (`b`) counts in the menu status row.

## v0.1.0-beta.1

- Initial beta release of **Persistent Weapons** (`viper_persistent_weapons.dll`).
- Continuous background inventory watcher for **Jason** and **Lucia** separately (detects newly picked-up ground/enemy weapons and ammo changes).
- Debounced, atomic per-protagonist TOML persistence (`mods/viper-persistent-weapons/jason_weapons.toml` and `lucia_weapons.toml`) with zero disk spam and forward-compatible schema.
- Crash-safe, streaming-aware auto-restore in free roam (waits for spawn settle, skips cutscenes and death states, never strips existing weapons, restores missing guns and optionally tops up ammo).
- Standardized in-game VIper Mod Menu (`Key Bindings` auto-assigned) with toggles for Auto-Restore, Persist Jason, Persist Lucia, Restore Ammo, and Notifications, plus manual **Save Current Loadout Now**, **Restore Saved Loadout**, **Clear Saved Loadout**, and live saved-weapon counts.
- Custom VIper Launcher HTML settings UI (`viper_persistent_weapons.ui.html`).
