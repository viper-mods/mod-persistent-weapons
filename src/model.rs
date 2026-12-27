//! Pure `#![no_std]` data model, TOML serialization/deserialization, merge/dedup,
//! restore diff calculation, and debounce state machine for Persistent Weapons.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Built-in unarmed weapon hashes that must never be persisted or restored.
pub const WEAPON_UNARMED_HASH: u32 = 0xA271_9263;
pub const WEAPON_HANDS_HASH: u32 = 0x5595_784F;

/// Verified GTA VI 1.0.2.1 protagonist ped model hashes.
pub const JASON_MODEL_HASH: u64 = 0xFBF1_DAE4_1545_B75D;
pub const LUCIA_MODEL_HASH: u64 = 0x6B13_B6B4_3F95_9856;

/// Current on-disk TOML schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// Default timing bounds (milliseconds).
pub const DEFAULT_DEBOUNCE_MS: u64 = 2_000;
pub const MIN_DEBOUNCE_MS: u64 = 500;
pub const MAX_DEBOUNCE_MS: u64 = 15_000;

pub const DEFAULT_RESTORE_DELAY_MS: u64 = 2_500;
pub const MIN_RESTORE_DELAY_MS: u64 = 500;
pub const MAX_RESTORE_DELAY_MS: u64 = 15_000;

/// Returns `true` if `hash` is a valid persistable weapon (non-zero and not unarmed/hands).
#[inline]
pub const fn is_persistable_weapon(hash: u32) -> bool {
    hash != 0 && hash != WEAPON_UNARMED_HASH && hash != WEAPON_HANDS_HASH
}

/// Protagonist identity (Jason or Lucia).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Protagonist {
    Jason,
    Lucia,
}

impl Protagonist {
    /// Identifies Jason or Lucia from a ped model hash. Returns `None` for NPCs / swapped peds.
    #[inline]
    pub const fn from_model_hash(model_hash: u64) -> Option<Self> {
        match model_hash {
            JASON_MODEL_HASH => Some(Self::Jason),
            LUCIA_MODEL_HASH => Some(Self::Lucia),
            _ => None,
        }
    }

    #[inline]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Jason => "Jason",
            Self::Lucia => "Lucia",
        }
    }

    #[inline]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Jason => "jason",
            Self::Lucia => "lucia",
        }
    }

    #[inline]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Jason => "jason_weapons.toml",
            Self::Lucia => "lucia_weapons.toml",
        }
    }

    #[inline]
    pub fn from_slug(s: &str) -> Option<Self> {
        if s.eq_ignore_ascii_case("jason") {
            Some(Self::Jason)
        } else if s.eq_ignore_ascii_case("lucia") {
            Some(Self::Lucia)
        } else {
            None
        }
    }
}

/// User-configurable mod settings (synced with `settings.toml` and `<mod>.ui.html`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModConfig {
    pub auto_restore: bool,
    pub persist_jason: bool,
    pub persist_lucia: bool,
    pub restore_ammo: bool,
    pub notify: bool,
    pub debounce_ms: u64,
    pub restore_delay_ms: u64,
}

impl Default for ModConfig {
    fn default() -> Self {
        Self {
            auto_restore: true,
            persist_jason: true,
            persist_lucia: true,
            restore_ammo: true,
            notify: true,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            restore_delay_ms: DEFAULT_RESTORE_DELAY_MS,
        }
    }
}

impl ModConfig {
    #[inline]
    pub const fn persist_enabled_for(&self, who: Protagonist) -> bool {
        match who {
            Protagonist::Jason => self.persist_jason,
            Protagonist::Lucia => self.persist_lucia,
        }
    }

    #[inline]
    pub fn clamp_timings(&mut self) {
        self.debounce_ms = self.debounce_ms.clamp(MIN_DEBOUNCE_MS, MAX_DEBOUNCE_MS);
        self.restore_delay_ms = self
            .restore_delay_ms
            .clamp(MIN_RESTORE_DELAY_MS, MAX_RESTORE_DELAY_MS);
    }
}

/// One persisted weapon entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedWeapon {
    /// Weapon definition hash (`Weapon::hash()`).
    pub hash: u32,
    /// Rounds carried (0 for melee / non-ammo weapons).
    pub ammo: u32,
    /// Optional human-readable name (for readability in the TOML file).
    pub name: String,
    /// Forward-compatible list of weapon component/attachment hashes (when supported by SDK).
    pub components: Vec<u32>,
}

impl SavedWeapon {
    pub fn new(hash: u32, ammo: u32, name: impl Into<String>) -> Self {
        Self {
            hash,
            ammo,
            name: name.into(),
            components: Vec::new(),
        }
    }

    fn normalize(&mut self) {
        self.components.retain(|&c| c != 0);
        self.components.sort_unstable();
        self.components.dedup();
    }
}

/// Complete persisted loadout for a single protagonist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedLoadout {
    pub protagonist: Protagonist,
    pub weapons: Vec<SavedWeapon>,
}

impl SavedLoadout {
    pub fn empty(protagonist: Protagonist) -> Self {
        Self {
            protagonist,
            weapons: Vec::new(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.weapons.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.weapons.is_empty()
    }

    /// Deduplicates by weapon hash (keeping the higher ammo & merged components/name),
    /// drops unarmed/invalid entries, and sorts canonically by hash.
    pub fn normalize(&mut self) {
        let mut out: Vec<SavedWeapon> = Vec::with_capacity(self.weapons.len());
        for mut w in self.weapons.drain(..) {
            if !is_persistable_weapon(w.hash) {
                continue;
            }
            w.normalize();
            if let Some(existing) = out.iter_mut().find(|e| e.hash == w.hash) {
                if w.ammo > existing.ammo {
                    existing.ammo = w.ammo;
                }
                if existing.name.is_empty() && !w.name.is_empty() {
                    existing.name = w.name;
                }
                if !w.components.is_empty() {
                    existing.components.extend(w.components);
                    existing.normalize();
                }
            } else {
                out.push(w);
            }
        }
        out.sort_unstable_by_key(|w| w.hash);
        self.weapons = out;
    }

    /// Replaces the saved loadout with an exact snapshot (used by manual "Save Current Loadout Now").
    /// Returns `true` if the normalized loadout changed.
    pub fn replace_from_snapshot(&mut self, live: &[SavedWeapon]) -> bool {
        let mut next = SavedLoadout {
            protagonist: self.protagonist,
            weapons: live.to_vec(),
        };
        next.normalize();
        if next.weapons == self.weapons {
            return false;
        }
        self.weapons = next.weapons;
        true
    }

    /// Merges live observed weapons into this saved loadout (used by continuous auto-watch).
    ///
    /// - Never wipes the saved loadout if `live` is empty (protects against temporary mission disarms).
    /// - Adds any newly picked-up weapon immediately.
    /// - Updates ammo & name & components for weapons currently carried.
    /// - Returns `true` if anything in `self.weapons` changed.
    pub fn merge_from_live(&mut self, live: &[SavedWeapon]) -> bool {
        if live.is_empty() {
            return false;
        }
        let mut normalized_live = SavedLoadout {
            protagonist: self.protagonist,
            weapons: live.to_vec(),
        };
        normalized_live.normalize();
        if normalized_live.weapons.is_empty() {
            return false;
        }

        let mut changed = false;
        for incoming in normalized_live.weapons {
            if let Some(existing) = self.weapons.iter_mut().find(|w| w.hash == incoming.hash) {
                if existing.ammo != incoming.ammo {
                    existing.ammo = incoming.ammo;
                    changed = true;
                }
                if existing.name.is_empty() && !incoming.name.is_empty() {
                    existing.name = incoming.name;
                    changed = true;
                }
                if !incoming.components.is_empty() && existing.components != incoming.components {
                    existing.components = incoming.components;
                    changed = true;
                }
            } else {
                self.weapons.push(incoming);
                changed = true;
            }
        }
        if changed {
            self.weapons.sort_unstable_by_key(|w| w.hash);
        }
        changed
    }

    /// Clears all saved weapons. Returns `true` if it was non-empty.
    pub fn clear(&mut self) -> bool {
        if self.weapons.is_empty() {
            return false;
        }
        self.weapons.clear();
        true
    }
}

/// Separate per-protagonist storage + dirty/debounce tracking.
pub struct LoadoutBank {
    pub jason: SavedLoadout,
    pub lucia: SavedLoadout,
    dirty_jason: bool,
    dirty_lucia: bool,
    dirty_since_jason: u64,
    dirty_since_lucia: u64,
}

impl LoadoutBank {
    pub fn new() -> Self {
        Self {
            jason: SavedLoadout::empty(Protagonist::Jason),
            lucia: SavedLoadout::empty(Protagonist::Lucia),
            dirty_jason: false,
            dirty_lucia: false,
            dirty_since_jason: 0,
            dirty_since_lucia: 0,
        }
    }

    #[inline]
    pub fn get(&self, who: Protagonist) -> &SavedLoadout {
        match who {
            Protagonist::Jason => &self.jason,
            Protagonist::Lucia => &self.lucia,
        }
    }

    #[inline]
    pub fn get_mut(&mut self, who: Protagonist) -> &mut SavedLoadout {
        match who {
            Protagonist::Jason => &mut self.jason,
            Protagonist::Lucia => &mut self.lucia,
        }
    }

    #[inline]
    pub fn mark_dirty(&mut self, who: Protagonist, now_ms: u64) {
        match who {
            Protagonist::Jason => {
                self.dirty_jason = true;
                self.dirty_since_jason = now_ms;
            }
            Protagonist::Lucia => {
                self.dirty_lucia = true;
                self.dirty_since_lucia = now_ms;
            }
        }
    }

    #[inline]
    pub fn clear_dirty(&mut self, who: Protagonist) {
        match who {
            Protagonist::Jason => {
                self.dirty_jason = false;
                self.dirty_since_jason = 0;
            }
            Protagonist::Lucia => {
                self.dirty_lucia = false;
                self.dirty_since_lucia = 0;
            }
        }
    }

    #[inline]
    pub fn is_dirty(&self, who: Protagonist) -> bool {
        match who {
            Protagonist::Jason => self.dirty_jason,
            Protagonist::Lucia => self.dirty_lucia,
        }
    }

    /// Returns whether `who` has unsaved changes that have been quiet for at least `debounce_ms`.
    #[inline]
    pub fn should_flush(&self, who: Protagonist, now_ms: u64, debounce_ms: u64) -> bool {
        match who {
            Protagonist::Jason => {
                self.dirty_jason && now_ms.saturating_sub(self.dirty_since_jason) >= debounce_ms
            }
            Protagonist::Lucia => {
                self.dirty_lucia && now_ms.saturating_sub(self.dirty_since_lucia) >= debounce_ms
            }
        }
    }
}

/// Computed restore plan comparing a protagonist's persisted loadout against their live inventory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestoreDiff {
    /// Weapons present in the saved loadout that are missing from the live inventory.
    pub missing_weapons: Vec<SavedWeapon>,
    /// Weapons already owned where saved ammo exceeds live ammo (only populated when `restore_ammo == true`).
    pub ammo_topups: Vec<(u32, u32)>,
}

impl RestoreDiff {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.missing_weapons.is_empty() && self.ammo_topups.is_empty()
    }
}

/// Computes which weapons need to be granted and which owned weapons need ammo topped up.
///
/// Never removes weapons or lowers ammo.
pub fn compute_restore_diff(
    saved: &SavedLoadout,
    live: &[SavedWeapon],
    restore_ammo: bool,
) -> RestoreDiff {
    let mut diff = RestoreDiff::default();
    for sw in &saved.weapons {
        if !is_persistable_weapon(sw.hash) {
            continue;
        }
        match live.iter().find(|lw| lw.hash == sw.hash) {
            None => diff.missing_weapons.push(sw.clone()),
            Some(lw) => {
                if restore_ammo && sw.ammo > lw.ammo {
                    diff.ammo_topups.push((sw.hash, sw.ammo));
                }
            }
        }
    }
    diff
}

// --- Clean TOML Serialization & Deserialization (zero external dependencies) ---

fn escape_toml_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn unescape_toml_str(raw: &str) -> String {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => break,
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_u32_hex_or_dec(raw: &str) -> Option<u32> {
    let s = raw.trim().trim_matches('"').trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u32>().ok()
    }
}

fn parse_u32_array(raw: &str) -> Vec<u32> {
    let inner = raw
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or("");
    let mut out = Vec::new();
    for part in inner.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some(v) = parse_u32_hex_or_dec(p) {
            if v != 0 {
                out.push(v);
            }
        }
    }
    out
}

/// Serializes a protagonist's loadout to clean, human-readable TOML.
pub fn serialize_loadout_toml(loadout: &SavedLoadout) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# VIper Persistent Weapons — {}\n",
        loadout.protagonist.display_name()
    ));
    out.push_str(&format!("version = {SCHEMA_VERSION}\n"));
    out.push_str(&format!(
        "protagonist = \"{}\"\n",
        loadout.protagonist.slug()
    ));

    for w in &loadout.weapons {
        if !is_persistable_weapon(w.hash) {
            continue;
        }
        out.push('\n');
        out.push_str("[[weapon]]\n");
        out.push_str(&format!("hash = \"0x{:08X}\"\n", w.hash));
        out.push_str(&format!("ammo = {}\n", w.ammo));
        if !w.name.is_empty() {
            out.push_str(&format!("name = \"{}\"\n", escape_toml_str(&w.name)));
        }
        if !w.components.is_empty() {
            out.push_str("components = [");
            for (idx, c) in w.components.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format!("\"0x{c:08X}\""));
            }
            out.push_str("]\n");
        }
    }
    out
}

/// Parses a protagonist's TOML loadout file. Resilient to comments, blank lines,
/// unknown keys, and minor formatting edits; always returns a normalized loadout.
pub fn parse_loadout_toml(fallback_protagonist: Protagonist, text: &str) -> SavedLoadout {
    let mut protagonist = fallback_protagonist;
    let mut weapons: Vec<SavedWeapon> = Vec::new();
    let mut current: Option<SavedWeapon> = None;

    for raw_line in text.lines() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line == "[[weapon]]" {
            if let Some(w) = current.take() {
                if is_persistable_weapon(w.hash) {
                    weapons.push(w);
                }
            }
            current = Some(SavedWeapon::new(0, 0, String::new()));
            continue;
        }
        if line.starts_with('[') {
            // Unknown section header; close any open weapon block.
            if let Some(w) = current.take() {
                if is_persistable_weapon(w.hash) {
                    weapons.push(w);
                }
            }
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();

        if let Some(w) = current.as_mut() {
            match key {
                "hash" => {
                    if let Some(h) = parse_u32_hex_or_dec(val) {
                        w.hash = h;
                    }
                }
                "ammo" => {
                    if let Some(a) = parse_u32_hex_or_dec(val) {
                        w.ammo = a;
                    }
                }
                "name" => {
                    w.name = unescape_toml_str(val);
                }
                "components" => {
                    w.components = parse_u32_array(val);
                }
                _ => {}
            }
        } else if key == "protagonist" {
            let slug = unescape_toml_str(val);
            if let Some(p) = Protagonist::from_slug(&slug) {
                protagonist = p;
            }
        }
    }

    if let Some(w) = current.take() {
        if is_persistable_weapon(w.hash) {
            weapons.push(w);
        }
    }

    let mut loadout = SavedLoadout {
        protagonist,
        weapons,
    };
    loadout.normalize();
    loadout
}

/// Strips `# ...` comments outside double-quoted strings.
fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, b) in line.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_quotes => escaped = true,
            b'"' => in_quotes = !in_quotes,
            b'#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn roundtrip_toml_serialization_and_parsing() {
        let mut loadout = SavedLoadout::empty(Protagonist::Jason);
        let mut rifle = SavedWeapon::new(0xBFEFFF6D, 240, "Assault \"Carbine\"");
        rifle.components = vec![0x7BC4CDDC, 0x837445AA];
        loadout.weapons.push(rifle);
        loadout
            .weapons
            .push(SavedWeapon::new(0x1B06D571, 60, "Pistol"));
        loadout.normalize();

        let toml = serialize_loadout_toml(&loadout);
        assert!(toml.contains("version = 1"));
        assert!(toml.contains("protagonist = \"jason\""));
        assert!(toml.contains("0x1B06D571"));
        assert!(toml.contains("0xBFEFFF6D"));

        let parsed = parse_loadout_toml(Protagonist::Lucia, &toml);
        assert_eq!(parsed, loadout);
    }

    #[test]
    fn parser_ignores_comments_unarmed_and_corrupt_entries() {
        let raw = r#"
            # Comment line
            version = 1
            protagonist = "lucia"

            [[weapon]]
            hash = "0xA2719263" # WEAPON_UNARMED — must be dropped
            ammo = 0

            [[weapon]]
            hash = "0x5595784F" # HANDS — must be dropped
            ammo = 0

            [[weapon]]
            hash = "0x1B06D571"
            ammo = 45
            name = "9mm #Sidearm" # inline comment after quote
            unknown_future_field = "ok"

            [[weapon]]
            hash = "0x1B06D571" # duplicate with higher ammo
            ammo = 90
            components = ["0x00001234", "0x00001234", "0x00000000"]

            [[weapon]]
            hash = "not-a-number"
            ammo = 10
        "#;

        let parsed = parse_loadout_toml(Protagonist::Jason, raw);
        assert_eq!(parsed.protagonist, Protagonist::Lucia);
        assert_eq!(parsed.weapons.len(), 1);
        assert_eq!(parsed.weapons[0].hash, 0x1B06D571);
        assert_eq!(parsed.weapons[0].ammo, 90);
        assert_eq!(parsed.weapons[0].name, "9mm #Sidearm");
        assert_eq!(parsed.weapons[0].components, vec![0x1234]);
    }

    #[test]
    fn merge_dedup_and_mission_disarm_protection() {
        let mut saved = SavedLoadout::empty(Protagonist::Jason);
        assert!(saved.merge_from_live(&[
            SavedWeapon::new(0x1B06D571, 36, "Pistol"),
            SavedWeapon::new(WEAPON_HANDS_HASH, 0, "Hands"),
        ]));
        assert_eq!(saved.len(), 1);

        // Identical observation reports no change (no redundant disk write).
        assert!(!saved.merge_from_live(&[SavedWeapon::new(0x1B06D571, 36, "Pistol")]));

        // Temporary mission disarm (empty live list) MUST NOT wipe saved loadout.
        assert!(!saved.merge_from_live(&[]));
        assert_eq!(saved.len(), 1);

        // Picking up a new ground shotgun + spending pistol ammo merges cleanly.
        assert!(saved.merge_from_live(&[
            SavedWeapon::new(0x1B06D571, 24, "Pistol"),
            SavedWeapon::new(0x1D073A89, 16, "Pump Shotgun"),
        ]));
        assert_eq!(saved.len(), 2);
        assert_eq!(saved.weapons[0].hash, 0x1B06D571);
        assert_eq!(saved.weapons[0].ammo, 24);
        assert_eq!(saved.weapons[1].hash, 0x1D073A89);
        assert_eq!(saved.weapons[1].ammo, 16);
    }

    #[test]
    fn protagonist_separation_and_debounce_bank() {
        let mut bank = LoadoutBank::new();
        assert_eq!(
            Protagonist::from_model_hash(JASON_MODEL_HASH),
            Some(Protagonist::Jason)
        );
        assert_eq!(
            Protagonist::from_model_hash(LUCIA_MODEL_HASH),
            Some(Protagonist::Lucia)
        );
        assert_eq!(Protagonist::from_model_hash(0xDEAD_BEEF), None);

        assert!(bank
            .get_mut(Protagonist::Jason)
            .merge_from_live(&[SavedWeapon::new(0x1B06D571, 50, "Pistol")]));
        bank.mark_dirty(Protagonist::Jason, 1_000);

        assert_eq!(bank.get(Protagonist::Jason).len(), 1);
        assert_eq!(bank.get(Protagonist::Lucia).len(), 0);

        // Debounce checks
        assert!(!bank.should_flush(Protagonist::Jason, 2_500, 2_000));
        assert!(bank.should_flush(Protagonist::Jason, 3_000, 2_000));
        assert!(!bank.should_flush(Protagonist::Lucia, 10_000, 2_000));

        bank.clear_dirty(Protagonist::Jason);
        assert!(!bank.should_flush(Protagonist::Jason, 10_000, 2_000));
    }

    #[test]
    fn restore_diff_missing_and_ammo_topup_logic() {
        let mut saved = SavedLoadout::empty(Protagonist::Lucia);
        saved.weapons = vec![
            SavedWeapon::new(0x1B06D571, 100, "Pistol"),
            SavedWeapon::new(0x1D073A89, 32, "Shotgun"),
            SavedWeapon::new(0xBFEFFF6D, 180, "Rifle"),
        ];
        saved.normalize();

        // Live after crash: only has Pistol (with 120 rounds > saved) and Shotgun (with 8 rounds < saved); Rifle is missing!
        let live = vec![
            SavedWeapon::new(0x1B06D571, 120, "Pistol"),
            SavedWeapon::new(0x1D073A89, 8, "Shotgun"),
        ];

        let diff_with_ammo = compute_restore_diff(&saved, &live, true);
        assert_eq!(diff_with_ammo.missing_weapons.len(), 1);
        assert_eq!(diff_with_ammo.missing_weapons[0].hash, 0xBFEFFF6D);
        // Never reduces Pistol ammo (120 > 100), only tops up Shotgun (8 -> 32).
        assert_eq!(diff_with_ammo.ammo_topups, vec![(0x1D073A89, 32)]);

        let diff_no_ammo = compute_restore_diff(&saved, &live, false);
        assert_eq!(diff_no_ammo.missing_weapons.len(), 1);
        assert!(diff_no_ammo.ammo_topups.is_empty());
    }

    #[test]
    fn manual_snapshot_replace_and_clear() {
        let mut saved = SavedLoadout::empty(Protagonist::Jason);
        saved.merge_from_live(&[
            SavedWeapon::new(0x1B06D571, 50, "Pistol"),
            SavedWeapon::new(0x1D073A89, 20, "Shotgun"),
        ]);
        assert_eq!(saved.len(), 2);

        // Manual snapshot replaces saved list with exact current inventory.
        assert!(saved.replace_from_snapshot(&[SavedWeapon::new(0x1B06D571, 50, "Pistol")]));
        assert_eq!(saved.len(), 1);
        assert!(!saved.replace_from_snapshot(&[SavedWeapon::new(0x1B06D571, 50, "Pistol")]));

        assert!(saved.clear());
        assert!(saved.is_empty());
        assert!(!saved.clear());
    }

    #[test]
    fn config_timings_clamping_and_protagonist_routing() {
        let mut cfg = ModConfig {
            auto_restore: true,
            persist_jason: true,
            persist_lucia: false,
            restore_ammo: true,
            notify: true,
            debounce_ms: 10,
            restore_delay_ms: 99_999,
        };
        cfg.clamp_timings();
        assert_eq!(cfg.debounce_ms, MIN_DEBOUNCE_MS);
        assert_eq!(cfg.restore_delay_ms, MAX_RESTORE_DELAY_MS);
        assert!(cfg.persist_enabled_for(Protagonist::Jason));
        assert!(!cfg.persist_enabled_for(Protagonist::Lucia));
        assert_eq!(Protagonist::Jason.file_name(), "jason_weapons.toml");
        assert_eq!(Protagonist::Lucia.file_name(), "lucia_weapons.toml");

        let saved = SavedLoadout::empty(Protagonist::Jason);
        assert!(compute_restore_diff(&saved, &[], true).is_empty());
    }
}
