//! Persistent Weapons (`viper_persistent_weapons` v0.1.0-beta.1):
//! Never lose picked-up or carried guns to a game crash or reload again!
//!
//! - Continuously watches **Jason** and **Lucia**'s inventories separately in free roam.
//! - Automatically persists newly picked-up ground/enemy weapons and ammo changes to clean
//!   per-protagonist TOML files (`mods/viper-persistent-weapons/jason_weapons.toml` and
//!   `lucia_weapons.toml`) using debounced atomic writes (zero disk spam, zero frame hitches).
//! - On game load / session start / character switch, waits until the player is safely spawned
//!   in free roam (not in a cutscene or dead) and restores any saved weapons missing from their
//!   inventory — handling asynchronous weapon model streaming cleanly across ticks.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(test, allow(dead_code))]

extern crate alloc;

mod model;
mod stash_bag;

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::events::GameEvent;
use viper::items::{Item, MAX_COUNT as MAX_ITEM_GIVE_COUNT};
use viper::menu::{Event, Menu, MenuHandler, Page, Row};
use viper::schedule::Flow;
use viper::weapons::{HANDS, UNARMED};
use viper::{Error, Game, Mod, Result, Weapon};

use model::{
    compute_bag_restore_diff, compute_restore_diff, is_persistable_weapon, parse_loadout_toml,
    serialize_loadout_toml, LoadoutBank, ModConfig, Protagonist, SavedWeapon,
};
use stash_bag::snapshot_carried_stash_bags;

#[cfg(not(test))]
viper::register!(register);

const POLL_MS: u64 = 500;
const BAG_SCAN_INTERVAL_MS: u64 = 3_000;
const AMMO_FIXUP_DELAY_MS: u64 = 700;
const BAG_SETTLE_DELAY_MS: u64 = 850;
/// Follow-up verification pass after a spawn/save-reload in case the game's save-load script
/// clears or re-hydrates the ped's inventory right after Pass 1.
const VERIFY_RESTORE_EXTRA_MS: u64 = 3_500;
const MAX_STREAM_RETRIES: u8 = 20;
const MAX_BAG_LOOT_RESTORE_PER_ITEM: u32 = 200_000;

const PAGE_MAIN: u32 = 0;

const ROW_AUTO_RESTORE: usize = 0;
const ROW_PERSIST_JASON: usize = 1;
const ROW_PERSIST_LUCIA: usize = 2;
const ROW_PERSIST_BAGS: usize = 3;
const ROW_RESTORE_AMMO: usize = 4;
const ROW_NOTIFY: usize = 5;
const ROW_SAVE_NOW: usize = 6;
const ROW_RESTORE_NOW: usize = 7;
const ROW_CLEAR_SAVED: usize = 8;
const ROW_STATUS: usize = 9;

/// One weapon waiting to be granted during a streaming-safe restore pass.
struct PendingGrant {
    weapon: Weapon,
    ammo: u32,
    retries: u8,
}

/// Active multi-tick restore job for one protagonist.
struct RestoreJob {
    protagonist: Protagonist,
    ped_addr: usize,
    ped_slot: u32,
    previously_held: Option<Weapon>,
    pending_grants: Vec<PendingGrant>,
    ammo_fixups: Vec<(Weapon, u32)>,
    granted_count: u32,
    topup_count: u32,
    manual: bool,
}

struct State {
    config: ModConfig,
    bank: LoadoutBank,
    disk_loaded: bool,
    tick_ms: u64,
    last_bag_scan_ms: u64,
    active_protagonist: Option<Protagonist>,
    /// Tracks `(ped_addr, ped_slot)` so in-game save reloads for the SAME protagonist
    /// immediately trigger a fresh post-reload restore pass.
    last_ped: Option<(usize, u32)>,
    /// Set to `Some(ready_at_ms)` when a protagonist needs a post-spawn/save-reload auto-restore check.
    pending_restore_jason: Option<u64>,
    pending_restore_lucia: Option<u64>,
    /// Optional second verification pass after save-reload in case save scripts overwrite Pass 1.
    verify_restore_jason: Option<u64>,
    verify_restore_lucia: Option<u64>,
    restore_job: Option<RestoreJob>,
    last_status: String,
}

impl State {
    fn new() -> Self {
        Self {
            config: ModConfig::default(),
            bank: LoadoutBank::new(),
            disk_loaded: false,
            tick_ms: 0,
            last_bag_scan_ms: 0,
            active_protagonist: None,
            last_ped: None,
            pending_restore_jason: None,
            pending_restore_lucia: None,
            verify_restore_jason: None,
            verify_restore_lucia: None,
            restore_job: None,
            last_status: String::from("Waiting for free roam"),
        }
    }

    fn pending_restore_mut(&mut self, who: Protagonist) -> &mut Option<u64> {
        match who {
            Protagonist::Jason => &mut self.pending_restore_jason,
            Protagonist::Lucia => &mut self.pending_restore_lucia,
        }
    }

    fn verify_restore_mut(&mut self, who: Protagonist) -> &mut Option<u64> {
        match who {
            Protagonist::Jason => &mut self.verify_restore_jason,
            Protagonist::Lucia => &mut self.verify_restore_lucia,
        }
    }

    fn schedule_restore(&mut self, who: Protagonist, delay_ms: u64) {
        let at = self.tick_ms.saturating_add(delay_ms);
        *self.pending_restore_mut(who) = Some(at);
        *self.verify_restore_mut(who) = Some(at.saturating_add(VERIFY_RESTORE_EXTRA_MS));
    }

    fn load_settings(&mut self, g: &Game<'_>) {
        let s = g.settings();
        let mut cfg = ModConfig::default();
        if let Some(v) = s.get_bool("auto_restore") {
            cfg.auto_restore = v;
        }
        if let Some(v) = s.get_bool("persist_jason") {
            cfg.persist_jason = v;
        }
        if let Some(v) = s.get_bool("persist_lucia") {
            cfg.persist_lucia = v;
        }
        if let Some(v) = s.get_bool("persist_stash_bags") {
            cfg.persist_stash_bags = v;
        }
        if let Some(v) = s.get_bool("restore_ammo") {
            cfg.restore_ammo = v;
        }
        if let Some(v) = s.get_bool("notify") {
            cfg.notify = v;
        }
        if let Some(v) = s.get_u64("debounce_ms") {
            cfg.debounce_ms = v;
        }
        if let Some(v) = s.get_u64("restore_delay_ms") {
            cfg.restore_delay_ms = v;
        }
        cfg.clamp_timings();
        self.config = cfg;
    }

    fn save_settings(&self, g: &Game<'_>) {
        let s = g.settings();
        let _ = s.set("auto_restore", self.config.auto_restore);
        let _ = s.set("persist_jason", self.config.persist_jason);
        let _ = s.set("persist_lucia", self.config.persist_lucia);
        let _ = s.set("persist_stash_bags", self.config.persist_stash_bags);
        let _ = s.set("restore_ammo", self.config.restore_ammo);
        let _ = s.set("notify", self.config.notify);
        let _ = s.set("debounce_ms", self.config.debounce_ms);
        let _ = s.set("restore_delay_ms", self.config.restore_delay_ms);
        let _ = s.save();
    }

    fn ensure_disk_loaded(&mut self, g: &Game<'_>) {
        if self.disk_loaded {
            return;
        }
        self.disk_loaded = true;
        for who in [Protagonist::Jason, Protagonist::Lucia] {
            if let Ok(text) = g.read_mod_text(who.file_name()) {
                let parsed = parse_loadout_toml(who, &text);
                let w_count = parsed.len();
                let b_count = parsed.bag_len();
                *self.bank.get_mut(who) = parsed;
                viper::log!(
                    "persistent-weapons: loaded {} weapon(s) and {} stash bag(s) for {}",
                    w_count,
                    b_count,
                    who.display_name()
                );
            }
        }
    }

    fn flush_protagonist(&mut self, g: &Game<'_>, who: Protagonist) -> Result<()> {
        let (w_count, b_count, toml) = {
            let loadout = self.bank.get(who);
            (
                loadout.len(),
                loadout.bag_len(),
                serialize_loadout_toml(loadout),
            )
        };
        g.write_mod_file(who.file_name(), toml.as_bytes())?;
        self.bank.clear_dirty(who);
        viper::log!(
            "persistent-weapons: saved {} weapon(s), {} stash bag(s) for {} -> {}",
            w_count,
            b_count,
            who.display_name(),
            who.file_name()
        );
        Ok(())
    }

    fn flush_all_dirty(&mut self, g: &Game<'_>) {
        for who in [Protagonist::Jason, Protagonist::Lucia] {
            if self.bank.is_dirty(who) {
                if let Err(e) = self.flush_protagonist(g, who) {
                    viper::log!(
                        "persistent-weapons: failed to flush {} loadout: {e}",
                        who.display_name()
                    );
                }
            }
        }
    }
}

/// Identifies the current player protagonist if they are alive and safely in free roam.
fn detect_safe_free_roam(g: &Game<'_>) -> Option<(Protagonist, usize, u32)> {
    if g.cutscene_active() {
        return None;
    }
    let me = g.player().ok()?;
    if me.death_state().ok().is_some_and(|d| d.is_dead()) {
        return None;
    }
    if me.health().unwrap_or(0) <= 0 {
        return None;
    }
    let model = me.model().ok()?;
    let who = Protagonist::from_model_hash(model.hash())?;
    Some((who, me.entity().address(), me.entity().slot()))
}

/// Reads all carried weapons (and ammo) from the active player's RAGE9 inventory.
///
/// Walks `me.items()` directly so newly picked-up ground/enemy weapons are always caught,
/// and also checks `me.weapon_in_hand()` as a fallback.
fn snapshot_live_weapons(g: &Game<'_>) -> Result<Vec<SavedWeapon>> {
    let me = g.player()?;
    let mut out: Vec<SavedWeapon> = Vec::new();

    if let Ok(items) = me.items() {
        for (item, count) in items {
            if count == 0 {
                continue;
            }
            let hash = item.hash();
            if !is_persistable_weapon(hash) {
                continue;
            }
            let Some(info) = g.item_info(item) else {
                continue;
            };
            if !info.is_weapon {
                continue;
            }
            let w = Weapon::from_hash(hash);
            if !me.has_weapon(w).unwrap_or(false) {
                continue;
            }
            let ammo = if me.ammo_type(w).ok().flatten().is_some() {
                me.ammo(w).unwrap_or(0)
            } else {
                0
            };
            let name = info.name.unwrap_or_default();
            out.push(SavedWeapon::new(hash, ammo, name));
        }
    }

    // Fallback: include the weapon in hand if it wasn't returned by `items()`.
    if let Ok(Some(held)) = me.weapon_in_hand() {
        let hash = held.hash();
        if is_persistable_weapon(hash) && !out.iter().any(|w| w.hash == hash) {
            let ammo = if me.ammo_type(held).ok().flatten().is_some() {
                me.ammo(held).unwrap_or(0)
            } else {
                0
            };
            let name = g
                .item_info(viper::items::Item::from_hash(hash))
                .and_then(|i| i.name)
                .unwrap_or_default();
            out.push(SavedWeapon::new(hash, ammo, name));
        }
    }

    Ok(out)
}

/// Restores missing carried stash bags and verified `BAG_LOOT_SLOT` loot stacks via safe
/// one-shot `Ped::give_item` transactions (strictly excluding `CURRENCY_CASH` `0x7C407083`).
///
/// Returns `(bags_requested, loot_items_scheduled)`.
fn restore_stash_bags_for(
    g: &Game<'_>,
    st: &State,
    who: Protagonist,
    ped_addr: usize,
    ped_slot: u32,
) -> (u32, u32) {
    if !st.config.persist_stash_bags {
        return (0, 0);
    }
    let saved = st.bank.get(who);
    if saved.stash_bags.is_empty() {
        return (0, 0);
    }
    let Ok(me) = g.player() else {
        return (0, 0);
    };

    let live_bags = snapshot_carried_stash_bags(g, who);
    let diff = compute_bag_restore_diff(saved, &live_bags);
    if diff.missing_bags.is_empty() && diff.missing_loot.is_empty() {
        viper::log!(
            "persistent-weapons: {} already carries all {} saved stash bag(s)",
            who.display_name(),
            saved.stash_bags.len()
        );
        return (0, 0);
    }

    let mut bags_requested = 0u32;
    let mut requested_hashes: Vec<u32> = Vec::new();
    for bag in &diff.missing_bags {
        if bag.hash == 0 || bag.hash == model::CURRENCY_CASH_HASH {
            continue;
        }
        let item = Item::from_hash(bag.hash);
        let cur = me.item_count(item).unwrap_or(0);
        if cur > 0 {
            viper::log!(
                "persistent-weapons: stash bag 0x{:08X} already in inventory (count={cur})",
                bag.hash
            );
            continue;
        }
        match me.give_item(item, 1) {
            Ok(()) => {
                bags_requested += 1;
                requested_hashes.push(bag.hash);
                viper::log!(
                    "persistent-weapons: requested carried stash bag 0x{:08X} ('{}') for {}",
                    bag.hash,
                    bag.name,
                    who.display_name()
                );
            }
            Err(e) => {
                viper::log!(
                    "persistent-weapons: stash bag 0x{:08X} ('{}') refused by inventory: {e}",
                    bag.hash,
                    bag.name
                );
            }
        }
    }

    let loot_planned = diff.missing_loot.len() as u32;
    if !requested_hashes.is_empty() || !diff.missing_loot.is_empty() {
        let loot_items = diff.missing_loot;
        let who_name = who.display_name();
        let delay = if bags_requested > 0 {
            BAG_SETTLE_DELAY_MS
        } else {
            200
        };
        g.after(delay, move |g| {
            let Ok(me) = g.player() else {
                return Ok(());
            };
            if me.entity().address() != ped_addr || me.entity().slot() != ped_slot {
                return Ok(());
            }
            for &bag_hash in &requested_hashes {
                let settled = me.item_count(Item::from_hash(bag_hash)).unwrap_or(0);
                viper::log!(
                    "persistent-weapons: stash bag 0x{:08X} post-settle count={settled} for {who_name}",
                    bag_hash
                );
            }
            for &(hash, delta) in &loot_items {
                if !model::is_safe_bag_loot_item(hash) {
                    continue;
                }
                let mut remaining = delta.min(MAX_BAG_LOOT_RESTORE_PER_ITEM);
                while remaining > 0 {
                    let chunk = remaining.min(MAX_ITEM_GIVE_COUNT);
                    if let Err(e) = me.give_item(Item::from_hash(hash), chunk) {
                        viper::log!(
                            "persistent-weapons: stash bag loot 0x{:08X} x{chunk} skipped: {e}",
                            hash
                        );
                        break;
                    }
                    remaining -= chunk;
                }
            }
            Ok(())
        });
    }

    (bags_requested, loot_planned)
}

/// Starts a streaming-safe restore job for `who` by diffing saved vs live inventory.
fn begin_restore_job(
    g: &Game<'_>,
    st: &mut State,
    who: Protagonist,
    ped_addr: usize,
    ped_slot: u32,
    manual: bool,
) -> Result<()> {
    let saved = st.bank.get(who).clone();
    if saved.is_empty() {
        if manual {
            let _ = g.notify(&format!(
                "No saved weapons or stash bags for {} yet",
                who.display_name()
            ));
        }
        st.last_status = format!("{}: no saved loadout", who.display_name());
        return Ok(());
    }

    let (bags_restored, loot_restored) = restore_stash_bags_for(g, st, who, ped_addr, ped_slot);

    let live = snapshot_live_weapons(g)?;
    let diff = compute_restore_diff(&saved, &live, st.config.restore_ammo);
    if diff.is_empty() {
        if bags_restored > 0 || loot_restored > 0 {
            if manual || st.config.notify {
                let _ = g.notify(&format!(
                    "Persistent Weapons: restored {} stash bag(s) (+{} loot stack(s)) for {}",
                    bags_restored,
                    loot_restored,
                    who.display_name()
                ));
            }
            st.last_status = format!(
                "{}: restored {} bag(s)",
                who.display_name(),
                bags_restored
            );
        } else {
            if manual {
                let _ = g.notify(&format!(
                    "{} already has all {} saved weapon(s) & {} bag(s)",
                    who.display_name(),
                    saved.len(),
                    saved.bag_len()
                ));
            }
            st.last_status = format!(
                "{}: synced ({}w/{}b)",
                who.display_name(),
                saved.len(),
                saved.bag_len()
            );
        }
        return Ok(());
    }

    let previously_held = g
        .player()
        .ok()
        .and_then(|me| me.weapon_in_hand().ok().flatten());

    let mut pending_grants: Vec<PendingGrant> = Vec::with_capacity(diff.missing_weapons.len());
    for sw in diff.missing_weapons {
        pending_grants.push(PendingGrant {
            weapon: Weapon::from_hash(sw.hash),
            ammo: sw.ammo,
            retries: 0,
        });
    }

    let mut ammo_fixups: Vec<(Weapon, u32)> = Vec::with_capacity(diff.ammo_topups.len());
    let mut immediate_topups = 0u32;
    if let Ok(me) = g.player() {
        for (hash, target_ammo) in diff.ammo_topups {
            let w = Weapon::from_hash(hash);
            if me.ammo_type(w).ok().flatten().is_some() && me.set_ammo(w, target_ammo).is_ok() {
                immediate_topups += 1;
            } else {
                ammo_fixups.push((w, target_ammo));
            }
        }
    }

    if pending_grants.is_empty() {
        if immediate_topups > 0 && (manual || st.config.notify) {
            let _ = g.notify(&format!(
                "Persistent Weapons: topped up ammo on {} weapon(s) for {}",
                immediate_topups,
                who.display_name()
            ));
        }
        st.last_status = format!(
            "{}: synced ({} saved)",
            who.display_name(),
            saved.len()
        );
        return Ok(());
    }

    st.last_status = format!(
        "Restoring {} weapon(s) for {}...",
        pending_grants.len(),
        who.display_name()
    );
    st.restore_job = Some(RestoreJob {
        protagonist: who,
        ped_addr,
        ped_slot,
        previously_held,
        pending_grants,
        ammo_fixups,
        granted_count: 0,
        topup_count: immediate_topups,
        manual,
    });
    Ok(())
}

/// Advances any in-progress streaming-safe restore job.
fn step_restore_job(g: &Game<'_>, st: &mut State, who: Protagonist, ped_addr: usize, ped_slot: u32) {
    let Some(mut job) = st.restore_job.take() else {
        return;
    };

    // Abort cleanly if player switched ped/protagonist mid-restore.
    if job.protagonist != who || job.ped_addr != ped_addr || job.ped_slot != ped_slot {
        viper::log!(
            "persistent-weapons: paused restore for {} (ped changed)",
            job.protagonist.display_name()
        );
        return;
    }

    let Ok(me) = g.player() else {
        st.restore_job = Some(job);
        return;
    };

    let restore_ammo = st.config.restore_ammo;
    let mut still_streaming: Vec<PendingGrant> = Vec::new();

    for mut grant in job.pending_grants.drain(..) {
        if grant.weapon == HANDS || grant.weapon == UNARMED {
            continue;
        }
        if me.has_weapon(grant.weapon).unwrap_or(false) {
            if restore_ammo && grant.ammo > 0 {
                job.ammo_fixups.push((grant.weapon, grant.ammo));
            }
            continue;
        }

        let initial_ammo = if restore_ammo { grant.ammo.max(1) } else { 1 };
        match me.give_weapon(grant.weapon, initial_ammo) {
            Ok(()) => {
                job.granted_count += 1;
                if restore_ammo && grant.ammo > 0 {
                    job.ammo_fixups.push((grant.weapon, grant.ammo));
                }
            }
            Err(Error::ModelStreaming) => {
                grant.retries = grant.retries.saturating_add(1);
                if grant.retries < MAX_STREAM_RETRIES {
                    still_streaming.push(grant);
                } else {
                    viper::log!(
                        "persistent-weapons: timed out streaming weapon 0x{:08X}",
                        grant.weapon.hash()
                    );
                }
            }
            Err(e) => {
                viper::log!(
                    "persistent-weapons: skipped weapon 0x{:08X}: {e}",
                    grant.weapon.hash()
                );
            }
        }
    }

    job.pending_grants = still_streaming;
    if !job.pending_grants.is_empty() {
        st.restore_job = Some(job);
        return;
    }

    // All missing weapons have been requested! Schedule one post-settle ammo & holster pass.
    let granted = job.granted_count;
    let topups = job.topup_count;
    let fixups = job.ammo_fixups;
    let prev_held = job.previously_held;
    let target_addr = job.ped_addr;
    let target_slot = job.ped_slot;

    if !fixups.is_empty() || granted > 0 {
        g.after(AMMO_FIXUP_DELAY_MS, move |g| {
            let Ok(me) = g.player() else {
                return Ok(());
            };
            if me.entity().address() != target_addr || me.entity().slot() != target_slot {
                return Ok(());
            }
            for &(w, ammo) in &fixups {
                if me.has_weapon(w).unwrap_or(false) && me.ammo_type(w).ok().flatten().is_some() {
                    let cur = me.ammo(w).unwrap_or(0);
                    if cur < ammo {
                        let _ = me.set_ammo(w, ammo);
                    }
                }
            }
            // Restore whatever the player was holding (or holster if unarmed) so auto-restore
            // doesn't unexpectedly leave them brandishing a newly granted rifle.
            if granted > 0 {
                match prev_held {
                    Some(w) if me.has_weapon(w).unwrap_or(false) => {
                        let _ = me.select_weapon(w);
                    }
                    _ => {
                        let _ = me.holster_weapon();
                    }
                }
            }
            Ok(())
        });
    }

    st.last_status = format!(
        "{}: restored {} weapon(s)",
        who.display_name(),
        granted
    );
    viper::log!(
        "persistent-weapons: restored {} missing weapon(s) (+{} ammo top-ups) for {}",
        granted,
        topups,
        who.display_name()
    );

    if (granted > 0 || topups > 0) && (job.manual || st.config.notify) {
        let _ = g.notify(&format!(
            "Persistent Weapons: restored {} weapon(s) for {}",
            granted,
            who.display_name()
        ));
    }
}

/// Manual action: exact snapshot of current protagonist's weapons & stash bags, flushed immediately.
fn action_save_now(g: &Game<'_>, state: &Rc<RefCell<State>>) -> Result<()> {
    let mut st = state.borrow_mut();
    st.ensure_disk_loaded(g);
    let Some((who, _, _)) = detect_safe_free_roam(g) else {
        let _ = g.notify("Persistent Weapons: switch to Jason or Lucia in free roam first");
        return Ok(());
    };
    let live = snapshot_live_weapons(g)?;
    let w_count = live.len();
    st.bank.get_mut(who).replace_from_snapshot(&live);
    let b_count = if st.config.persist_stash_bags {
        let live_bags = snapshot_carried_stash_bags(g, who);
        let n = live_bags.len();
        st.bank.get_mut(who).replace_bags_from_snapshot(&live_bags);
        n
    } else {
        st.bank.get(who).bag_len()
    };
    st.flush_protagonist(g, who)?;
    st.last_status = format!(
        "{}: saved {}w/{}b",
        who.display_name(),
        w_count,
        b_count
    );
    let _ = g.notify(&format!(
        "Persistent Weapons: saved {} weapon(s) & {} stash bag(s) for {}",
        w_count,
        b_count,
        who.display_name()
    ));
    Ok(())
}

/// Manual action: restore saved loadout for the active protagonist immediately.
fn action_restore_now(g: &Game<'_>, state: &Rc<RefCell<State>>) -> Result<()> {
    let mut st = state.borrow_mut();
    st.ensure_disk_loaded(g);
    let Some((who, ped_addr, ped_slot)) = detect_safe_free_roam(g) else {
        let _ = g.notify("Persistent Weapons: switch to Jason or Lucia in free roam first");
        return Ok(());
    };
    *st.pending_restore_mut(who) = None;
    begin_restore_job(g, &mut st, who, ped_addr, ped_slot, true)?;
    step_restore_job(g, &mut st, who, ped_addr, ped_slot);
    Ok(())
}

/// Manual action: clear saved loadout for the active protagonist and remove/reset its file.
fn action_clear_saved(g: &Game<'_>, state: &Rc<RefCell<State>>) -> Result<()> {
    let mut st = state.borrow_mut();
    st.ensure_disk_loaded(g);
    let who = detect_safe_free_roam(g)
        .map(|(w, _, _)| w)
        .or(st.active_protagonist)
        .unwrap_or(Protagonist::Jason);
    st.bank.get_mut(who).clear();
    st.bank.clear_dirty(who);
    let _ = g.delete_mod_file(who.file_name());
    st.last_status = format!("{}: cleared saved loadout", who.display_name());
    viper::log!(
        "persistent-weapons: cleared saved loadout for {}",
        who.display_name()
    );
    let _ = g.notify(&format!(
        "Persistent Weapons: cleared saved loadout for {}",
        who.display_name()
    ));
    Ok(())
}

/// Main 500ms background tick: drives restore queue, watches inventory, and flushes debounced saves.
fn tick(g: &Game<'_>, state: &Rc<RefCell<State>>) -> Result<Flow> {
    let mut st = state.borrow_mut();
    st.tick_ms = st.tick_ms.saturating_add(POLL_MS);
    st.ensure_disk_loaded(g);

    // 1. Flush any debounced dirty files even if player is momentarily in a cutscene.
    let now = st.tick_ms;
    let debounce = st.config.debounce_ms;
    for who in [Protagonist::Jason, Protagonist::Lucia] {
        if st.bank.should_flush(who, now, debounce) {
            if let Err(e) = st.flush_protagonist(g, who) {
                viper::log!(
                    "persistent-weapons: debounced save failed for {}: {e}",
                    who.display_name()
                );
            }
        }
    }

    // 2. Only inspect/mutate weapons when safely in free roam as Jason or Lucia.
    let Some((who, ped_addr, ped_slot)) = detect_safe_free_roam(g) else {
        return Ok(Flow::Continue);
    };

    // Detect protagonist change OR in-game save reload (same protagonist, new ped address/slot).
    let ped_id = (ped_addr, ped_slot);
    if st.active_protagonist != Some(who) || st.last_ped != Some(ped_id) {
        let reason = if st.active_protagonist != Some(who) {
            "protagonist change"
        } else {
            "save reload / ped respawn"
        };
        viper::log!(
            "persistent-weapons: detected {reason} -> {} (ped=0x{:X} slot={})",
            who.display_name(),
            ped_addr,
            ped_slot
        );
        st.active_protagonist = Some(who);
        st.last_ped = Some(ped_id);
        if st.config.auto_restore && st.config.persist_enabled_for(who) {
            let delay = st.config.restore_delay_ms;
            st.schedule_restore(who, delay);
        }
    }

    // 3. Advance active restore job if one is running.
    if st.restore_job.is_some() {
        step_restore_job(g, &mut st, who, ped_addr, ped_slot);
        return Ok(Flow::Continue);
    }

    // 4. Trigger pending post-load/post-spawn auto-restore (Pass 1) once settle delay elapses.
    if let Some(ready_at) = *st.pending_restore_mut(who) {
        if now >= ready_at {
            *st.pending_restore_mut(who) = None;
            if st.config.auto_restore && st.config.persist_enabled_for(who) {
                if let Err(e) = begin_restore_job(g, &mut st, who, ped_addr, ped_slot, false) {
                    viper::log!(
                        "persistent-weapons: auto-restore error for {}: {e}",
                        who.display_name()
                    );
                } else {
                    step_restore_job(g, &mut st, who, ped_addr, ped_slot);
                }
            }
        }
        // Do not overwrite saved loadout while Pass 1 auto-restore is still pending!
        return Ok(Flow::Continue);
    }

    // 4b. Post-reload verification pass (Pass 2): if save-load scripts cleared weapons/bags right
    // after Pass 1, this catches and restores them cleanly; if Pass 1 stuck, diff is empty (no-op).
    if let Some(verify_at) = *st.verify_restore_mut(who) {
        if now >= verify_at {
            *st.verify_restore_mut(who) = None;
            if st.config.auto_restore && st.config.persist_enabled_for(who) {
                if let Err(e) = begin_restore_job(g, &mut st, who, ped_addr, ped_slot, false) {
                    viper::log!(
                        "persistent-weapons: verify-restore error for {}: {e}",
                        who.display_name()
                    );
                } else {
                    step_restore_job(g, &mut st, who, ped_addr, ped_slot);
                }
            }
        }
    }

    // 5. Continuous watcher: merge any newly picked-up weapons, ammo changes, or carried stash bags.
    if st.config.persist_enabled_for(who) {
        let mut changed = false;
        if let Ok(live) = snapshot_live_weapons(g) {
            if st.bank.get_mut(who).merge_from_live(&live) {
                changed = true;
            }
        }
        if st.config.persist_stash_bags
            && now.saturating_sub(st.last_bag_scan_ms) >= BAG_SCAN_INTERVAL_MS
        {
            st.last_bag_scan_ms = now;
            let live_bags = snapshot_carried_stash_bags(g, who);
            if st.bank.get_mut(who).merge_bags_from_live(&live_bags) {
                changed = true;
            }
        }
        if changed {
            st.bank.mark_dirty(who, now);
            let l = st.bank.get(who);
            st.last_status = format!(
                "{}: {}w/{}b tracked",
                who.display_name(),
                l.len(),
                l.bag_len()
            );
        }
    }

    Ok(Flow::Continue)
}

struct PersistentWeaponsMenu {
    state: Rc<RefCell<State>>,
}

impl PersistentWeaponsMenu {
    fn build_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let mut st = self.state.borrow_mut();
        st.ensure_disk_loaded(g);

        let active_name = detect_safe_free_roam(g)
            .map(|(w, _, _)| w.display_name())
            .or_else(|| st.active_protagonist.map(|w| w.display_name()))
            .unwrap_or("None");
        let jason_w = st.bank.get(Protagonist::Jason).len();
        let jason_b = st.bank.get(Protagonist::Jason).bag_len();
        let lucia_w = st.bank.get(Protagonist::Lucia).len();
        let lucia_b = st.bank.get(Protagonist::Lucia).bag_len();
        let dirty_tag = if st.bank.is_dirty(Protagonist::Jason)
            || st.bank.is_dirty(Protagonist::Lucia)
        {
            " (saving...)"
        } else {
            ""
        };

        alloc::vec![
            Row::toggle("Auto-Restore on Load / Crash", st.config.auto_restore)
                .description("Automatically restores missing saved weapons & stash bags once safely spawned in free roam"),
            Row::toggle("Persist Jason's Weapons", st.config.persist_jason)
                .description("Track and persist Jason's picked-up and carried weapons (jason_weapons.toml)"),
            Row::toggle("Persist Lucia's Weapons", st.config.persist_lucia)
                .description("Track and persist Lucia's picked-up and carried weapons (lucia_weapons.toml)"),
            Row::toggle("Persist Carried Stash Bags", st.config.persist_stash_bags)
                .description("Track and restore carried duffel/stash bags & verified bag loot across save reloads/crashes (never touches cash)"),
            Row::toggle("Restore Ammo Counts", st.config.restore_ammo)
                .description("Top up restored weapons to their saved round count (never reduces ammo)"),
            Row::toggle("On-Screen Notifications", st.config.notify)
                .description("Show a brief notification when weapons or stash bags are restored"),
            Row::action("Save Current Loadout Now")
                .detail(active_name)
                .description("Immediately snapshot the active protagonist's exact current weapons & stash bags to disk"),
            Row::action("Restore Saved Loadout")
                .detail(active_name)
                .description("Immediately restore any missing saved weapons & stash bags for the active protagonist"),
            Row::action("Clear Saved Loadout")
                .detail(active_name)
                .description("Erase the saved weapon & stash bag loadout file for the active protagonist"),
            Row::action(format!(
                "Jason {jason_w}w/{jason_b}b | Lucia {lucia_w}w/{lucia_b}b{dirty_tag}"
            ))
            .detail(&st.last_status)
            .description("Live per-protagonist saved weapon (w) & stash bag (b) counts"),
        ]
    }

    fn build_main(&self, g: &Game<'_>) -> Page {
        Page::new(PAGE_MAIN, "Persistent Weapons", self.build_rows(g))
    }

    fn refresh_main(&self, g: &Game<'_>, menu: &mut Menu) {
        let rows = self.build_rows(g);
        if let Some(page) = menu.page_mut() {
            page.set_rows(rows);
        }
    }
}

impl MenuHandler for PersistentWeaponsMenu {
    fn open(&mut self, g: &Game<'_>) -> Result<Page> {
        Ok(self.build_main(g))
    }

    fn event(&mut self, g: &Game<'_>, menu: &mut Menu, event: Event) -> Result<()> {
        match event {
            Event::Toggled {
                page: PAGE_MAIN,
                row,
                on,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    match row {
                        ROW_AUTO_RESTORE => st.config.auto_restore = on,
                        ROW_PERSIST_JASON => st.config.persist_jason = on,
                        ROW_PERSIST_LUCIA => st.config.persist_lucia = on,
                        ROW_PERSIST_BAGS => st.config.persist_stash_bags = on,
                        ROW_RESTORE_AMMO => st.config.restore_ammo = on,
                        ROW_NOTIFY => st.config.notify = on,
                        _ => {}
                    }
                    st.save_settings(g);
                }
                self.refresh_main(g, menu);
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_SAVE_NOW,
            } => {
                let _ = action_save_now(g, &self.state);
                self.refresh_main(g, menu);
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_RESTORE_NOW,
            } => {
                let _ = action_restore_now(g, &self.state);
                self.refresh_main(g, menu);
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_CLEAR_SAVED,
            } => {
                let _ = action_clear_saved(g, &self.state);
                self.refresh_main(g, menu);
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_STATUS,
            } => {
                self.refresh_main(g, menu);
            }
            _ => {}
        }
        Ok(())
    }
}

fn register(m: &mut Mod) {
    m.author("VIper").description(
        "Automatically persists Jason & Lucia's carried and picked-up weapons and ammo across game crashes and reloads.",
    );

    let state = Rc::new(RefCell::new(State::new()));

    // Standardized Mod Menu (auto-assigned in VIper Launcher -> Key Bindings; no hardcoded F-key).
    m.mod_menu(PersistentWeaponsMenu {
        state: state.clone(),
    });

    // Optional rebindable quick actions (unbound by default).
    let s_save = state.clone();
    m.unbound_action("save_loadout", move |g| action_save_now(g, &s_save));

    let s_restore = state.clone();
    m.unbound_action("restore_loadout", move |g| action_restore_now(g, &s_restore));

    // Startup: load settings + per-protagonist TOML files, schedule initial restore, start 500ms watcher.
    let s_start = state.clone();
    m.on_start(move |g| {
        {
            let mut st = s_start.borrow_mut();
            st.load_settings(g);
            st.ensure_disk_loaded(g);
            let delay = st.config.restore_delay_ms;
            if st.config.auto_restore {
                if st.config.persist_jason {
                    st.schedule_restore(Protagonist::Jason, delay);
                }
                if st.config.persist_lucia {
                    st.schedule_restore(Protagonist::Lucia, delay);
                }
            }
        }
        let s_tick = s_start.clone();
        g.every(POLL_MS, move |g| tick(g, &s_tick));
        Ok(())
    });

    // Game events: schedule restore on spawn or character switch.
    let s_evt = state.clone();
    m.on_game_event(move |g, ev| {
        let mut st = s_evt.borrow_mut();
        st.ensure_disk_loaded(g);
        let delay = st.config.restore_delay_ms;
        match ev {
            GameEvent::PlayerSpawned { ped } => {
                if let Ok(model) = ped.model() {
                    if let Some(who) = Protagonist::from_model_hash(model.hash()) {
                        st.active_protagonist = Some(who);
                        if st.config.auto_restore && st.config.persist_enabled_for(who) {
                            st.schedule_restore(who, delay);
                        }
                    }
                }
            }
            GameEvent::PlayerModelChanged { to, .. } => {
                if let Some(who) = Protagonist::from_model_hash(to.hash()) {
                    st.active_protagonist = Some(who);
                    if st.config.auto_restore && st.config.persist_enabled_for(who) {
                        st.schedule_restore(who, delay);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    });

    // Clean hot-reload / shutdown: flush any pending debounced changes to disk immediately.
    let s_unload = state.clone();
    m.on_unload(move |g| {
        s_unload.borrow_mut().flush_all_dirty(g);
        Ok(())
    });
}
