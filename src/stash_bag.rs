//! Read-only GTA VI `1.0.2.1` carried stash-bag & bag-loot tree inspection.
//!
//! Uses only verified read-only `INVENTORY` / `WEAPON` natives (and `Ped::item_count` fallback)
//! to discover carried duffel / stash bags owned by Jason or Lucia and their loot contents.

use alloc::string::String;
use alloc::vec::Vec;

use viper::commands::Args;
use viper::items::Item;
use viper::Game;

use crate::model::{
    is_safe_bag_loot_item, is_stash_bag_name, Protagonist, SavedBag, SavedBagItem,
    CURRENCY_CASH_HASH, KNOWN_STASH_BAG_HASHES,
};

// Verified GTA VI 1.0.2.1 native hashes.
const NATIVE_GET_INVENTORY_ID_FROM_PED: u64 = 0x5C09_919C_EC2D_CB5D;
const NATIVE_GET_INVENTORY_ITEM: u64 = 0x3B54_6F76_68FF_1710;
const NATIVE_GET_INVENTORY_ITEM_CHILD: u64 = 0xD4C7_C4BB_3265_B7A0;
const NATIVE_GET_CURRENT_PED_WEAPON_GUID: u64 = 0xC498_B5E2_4B6D_E1D7;

// Verified GTA VI 1.0.2.1 structural inventory hashes (observed in-game).
const INVENTORY_ROOT_HASH: u32 = 0x48C5_8E62;
const INVENTORY_ROOT_SLOT: u32 = 0xA121_2100;
const CHARACTER_BRANCH_HASH: u32 = 0x4F31_C2D3;
const LUCIA_BRANCH_SLOT: u32 = 0xDEA7_1BFA;
const JASON_BRANCH_SLOT: u32 = 0xD07C_7F8D;
const BAG_PARENT_HASH: u32 = 0xADD5_3A2D;
const BAG_PARENT_SLOT: u32 = 0x5E21_B84F;
const BAG_CHILD_SLOT: u32 = 0x2A0D_E6F6;
/// Verified stash-bag loot child slot (`0xE2F17C38`). Only children in this slot are bag loot.
const BAG_LOOT_SLOT: u32 = 0xE2F1_7C38;

const MAX_ASCENTS: usize = 24;
const MAX_CHILDREN_SCAN: u32 = 128;

#[repr(C, align(16))]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct GuidBuf {
    bytes: [u8; 32],
}

impl GuidBuf {
    fn from_16(src: &[u8]) -> Self {
        let mut g = Self::default();
        if src.len() >= 16 {
            g.bytes[..16].copy_from_slice(&src[..16]);
        }
        g
    }

    fn is_zero(&self) -> bool {
        self.bytes[..16].iter().all(|&b| b == 0)
    }

    fn same16(&self, other: &Self) -> bool {
        self.bytes[..16] == other.bytes[..16]
    }
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct InvRecord {
    bytes: [u8; 128],
}

impl Default for InvRecord {
    fn default() -> Self {
        Self { bytes: [0u8; 128] }
    }
}

impl InvRecord {
    fn guid(&self) -> GuidBuf {
        GuidBuf::from_16(&self.bytes[0x00..0x10])
    }

    fn item_hash(&self) -> u32 {
        u32::from_le_bytes([
            self.bytes[0x10],
            self.bytes[0x11],
            self.bytes[0x12],
            self.bytes[0x13],
        ])
    }

    fn parent_guid(&self) -> GuidBuf {
        GuidBuf::from_16(&self.bytes[0x14..0x24])
    }

    fn slot_hash(&self) -> u32 {
        u32::from_le_bytes([
            self.bytes[0x24],
            self.bytes[0x25],
            self.bytes[0x26],
            self.bytes[0x27],
        ])
    }

    fn quantity(&self) -> u32 {
        u32::from_le_bytes([
            self.bytes[0x30],
            self.bytes[0x31],
            self.bytes[0x32],
            self.bytes[0x33],
        ])
    }

    fn child_count(&self) -> u32 {
        u32::from_le_bytes([
            self.bytes[0x38],
            self.bytes[0x39],
            self.bytes[0x3A],
            self.bytes[0x3B],
        ])
    }
}

fn read_item(g: &Game<'_>, inv_id: u32, guid: &GuidBuf, out: &mut InvRecord) -> bool {
    *out = InvRecord::default();
    let mut a = Args::new();
    a.u32(inv_id)
        .ptr(guid.bytes.as_ptr())
        .ptr(out.bytes.as_mut_ptr())
        .u32(0);
    // SAFETY: Verified 1.0.2.1 `INVENTORY::INVENTORY_GET_INVENTORY_ITEM` signature
    // `(u32 invId, const u8* guid32, u8* outRec128, u32 0) -> bool`.
    unsafe { g.call_by_hash(NATIVE_GET_INVENTORY_ITEM, &a, 1) }
        .is_some_and(|r| r.bool())
}

fn read_child(
    g: &Game<'_>,
    inv_id: u32,
    parent: &GuidBuf,
    index: u32,
    out: &mut InvRecord,
) -> bool {
    *out = InvRecord::default();
    let mut a = Args::new();
    a.u32(inv_id)
        .ptr(parent.bytes.as_ptr())
        .u32(index)
        .ptr(out.bytes.as_mut_ptr());
    // SAFETY: Verified 1.0.2.1 `INVENTORY::_INVENTORY_GET_INVENTORY_ITEM_CHILD` signature
    // `(u32 invId, const u8* parentGuid32, u32 index, u8* outRec128) -> bool`.
    unsafe { g.call_by_hash(NATIVE_GET_INVENTORY_ITEM_CHILD, &a, 1) }
        .is_some_and(|r| r.bool())
}

fn get_inventory_id(g: &Game<'_>) -> Option<u32> {
    let me = g.player().ok()?;
    let h = me.handle().ok()?;
    let mut a = Args::new();
    a.handle(h);
    // SAFETY: Verified 1.0.2.1 `INVENTORY::_INVENTORY_GET_INVENTORY_ID_FROM_PED` `(Handle) -> u32`.
    let id = unsafe { g.call_by_hash(NATIVE_GET_INVENTORY_ID_FROM_PED, &a, 1) }?.u32();
    (id != 0 && id != u32::MAX).then_some(id)
}

/// Finds a verified anchor GUID inside `inv_id` using only the verified weapon-GUID native.
fn find_anchor_guid(g: &Game<'_>, inv_id: u32) -> Option<GuidBuf> {
    let me = g.player().ok()?;
    let h = me.handle().ok()?;

    let mut guid = GuidBuf::default();
    let mut a = Args::new();
    a.handle(h).ptr(guid.bytes.as_mut_ptr());
    // SAFETY: Verified 1.0.2.1 `WEAPON::_GET_CURRENT_PED_WEAPON_GUID` `(Handle, u8* guid32) -> bool`.
    let ok = unsafe { g.call_by_hash(NATIVE_GET_CURRENT_PED_WEAPON_GUID, &a, 1) }
        .is_some_and(|r| r.bool());
    if ok && !guid.is_zero() {
        let mut rec = InvRecord::default();
        if read_item(g, inv_id, &guid, &mut rec) && rec.guid().same16(&guid) {
            return Some(guid);
        }
    }

    None
}

fn item_display_name(g: &Game<'_>, hash: u32) -> String {
    g.item_info(Item::from_hash(hash))
        .and_then(|i| i.name)
        .unwrap_or_default()
}

/// Snapshots all carried stash / duffel bags and their loot contents for `who`.
///
/// Uses the verified read-only GTA VI inventory tree first (exact ownership + bag loot items in
/// `BAG_LOOT_SLOT`), and also checks `me.item_count` / `me.items()` for known stash-bag hashes
/// and stash/duffel bag item names so carried bags are detected even while unarmed.
pub fn snapshot_carried_stash_bags(g: &Game<'_>, who: Protagonist) -> Vec<SavedBag> {
    let mut out = snapshot_via_inventory_tree(g, who).unwrap_or_default();

    let Ok(me) = g.player() else {
        return out;
    };

    // Always check known verified stash bag hashes directly (works even while unarmed).
    for &bag_hash in KNOWN_STASH_BAG_HASHES {
        if out.iter().any(|b| b.hash == bag_hash) {
            continue;
        }
        if me.item_count(Item::from_hash(bag_hash)).unwrap_or(0) > 0 {
            out.push(SavedBag::new(bag_hash, item_display_name(g, bag_hash)));
        }
    }

    // Also detect any other non-weapon, non-cash carried duffel/stash bag item in `me.items()`.
    if let Ok(items) = me.items() {
        for (item, count) in items {
            let hash = item.hash();
            if count == 0 || hash == 0 || hash == CURRENCY_CASH_HASH {
                continue;
            }
            if out.iter().any(|b| b.hash == hash) {
                continue;
            }
            let Some(info) = g.item_info(item) else {
                continue;
            };
            if info.is_weapon {
                continue;
            }
            if let Some(name) = info.name {
                if is_stash_bag_name(&name) {
                    out.push(SavedBag::new(hash, name));
                }
            }
        }
    }

    out
}

fn snapshot_via_inventory_tree(g: &Game<'_>, who: Protagonist) -> Option<Vec<SavedBag>> {
    let inv_id = get_inventory_id(g)?;
    let anchor = find_anchor_guid(g, inv_id)?;

    // Ascend to the shared inventory root (`0x48C58E62` / slot `0xA1212100`).
    let mut cur_guid = anchor;
    let mut root_rec = InvRecord::default();
    let mut found_root = false;
    for _ in 0..MAX_ASCENTS {
        let mut rec = InvRecord::default();
        if !read_item(g, inv_id, &cur_guid, &mut rec) {
            return None;
        }
        let parent = rec.parent_guid();
        if parent.is_zero() {
            if rec.item_hash() == INVENTORY_ROOT_HASH && rec.slot_hash() == INVENTORY_ROOT_SLOT {
                root_rec = rec;
                found_root = true;
            }
            break;
        }
        cur_guid = parent;
    }
    if !found_root {
        return None;
    }

    let expected_branch_slot = match who {
        Protagonist::Jason => JASON_BRANCH_SLOT,
        Protagonist::Lucia => LUCIA_BRANCH_SLOT,
    };

    // Find the protagonist's character branch (`0x4F31C2D3`).
    let root_guid = root_rec.guid();
    let root_children = root_rec.child_count().min(MAX_CHILDREN_SCAN);
    let mut branch_rec: Option<InvRecord> = None;
    for i in 0..root_children {
        let mut child = InvRecord::default();
        if read_child(g, inv_id, &root_guid, i, &mut child)
            && child.item_hash() == CHARACTER_BRANCH_HASH
            && child.slot_hash() == expected_branch_slot
        {
            branch_rec = Some(child);
            break;
        }
    }
    let branch_rec = branch_rec?;
    let branch_guid = branch_rec.guid();
    let branch_children = branch_rec.child_count().min(MAX_CHILDREN_SCAN);

    // Find carried bag container (`0xADD53A2D` / slot `0x5E21B84F`) under this protagonist's branch.
    let mut bags: Vec<SavedBag> = Vec::new();
    for i in 0..branch_children {
        let mut cont = InvRecord::default();
        if !read_child(g, inv_id, &branch_guid, i, &mut cont) {
            continue;
        }
        if cont.item_hash() != BAG_PARENT_HASH || cont.slot_hash() != BAG_PARENT_SLOT {
            continue;
        }
        let cont_guid = cont.guid();
        let cont_children = cont.child_count().min(MAX_CHILDREN_SCAN);
        for j in 0..cont_children {
            let mut bag_rec = InvRecord::default();
            if !read_child(g, inv_id, &cont_guid, j, &mut bag_rec) {
                continue;
            }
            if bag_rec.slot_hash() != BAG_CHILD_SLOT {
                continue;
            }
            let bag_hash = bag_rec.item_hash();
            if bag_hash == 0 {
                continue;
            }
            let mut bag = SavedBag::new(bag_hash, item_display_name(g, bag_hash));

            // Enumerate ONLY verified bag-loot children in slot `0xE2F17C38` (never cash/weapons/containers).
            let bag_guid = bag_rec.guid();
            let loot_count = bag_rec.child_count().min(MAX_CHILDREN_SCAN);
            for k in 0..loot_count {
                let mut loot_rec = InvRecord::default();
                if !read_child(g, inv_id, &bag_guid, k, &mut loot_rec) {
                    continue;
                }
                if loot_rec.slot_hash() != BAG_LOOT_SLOT {
                    continue;
                }
                let loot_hash = loot_rec.item_hash();
                let qty = loot_rec.quantity();
                if is_safe_bag_loot_item(loot_hash) && qty > 0 {
                    bag.items.push(SavedBagItem::new(
                        loot_hash,
                        qty,
                        item_display_name(g, loot_hash),
                    ));
                }
            }
            bags.push(bag);
        }
    }

    Some(bags)
}
