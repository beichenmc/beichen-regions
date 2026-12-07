use std::collections::{BTreeMap, HashMap, HashSet};

use crate::model::{
    FlagKey, FlagValue, GLOBAL_REGION_ID, Region, RegionShape, TriState, normalize_region_id,
};

/// Chunk coordinate pair `(chunk_x, chunk_z)`.
#[inline]
pub fn chunk_of(x: i32, z: i32) -> (i32, i32) {
    (x.div_euclid(16), z.div_euclid(16))
}

/// Summary flags used by the WASM guest to dynamically mute unused event listeners.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActiveFeatureSummary {
    pub has_move_flags: bool,
    pub has_mob_spawn_deny: bool,
    pub has_command_flags: bool,
    pub has_explosion_flags: bool,
    pub has_item_flags: bool,
    pub has_any_regions: bool,
}

/// Spatial chunk-indexed store for all worlds' regions.
#[derive(Debug, Default, Clone)]
pub struct RegionManager {
    /// `world_id -> (region_id -> Region)`
    worlds: BTreeMap<String, BTreeMap<String, Region>>,
    /// `(world_id, chunk_x, chunk_z) -> Vec<region_id>` (excludes `__global__`)
    chunk_index: HashMap<(String, i32, i32), Vec<String>>,
    summary: ActiveFeatureSummary,
}

impl RegionManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_worlds(worlds: BTreeMap<String, BTreeMap<String, Region>>) -> Self {
        let mut mgr = Self {
            worlds,
            chunk_index: HashMap::new(),
            summary: ActiveFeatureSummary::default(),
        };
        mgr.rebuild_index();
        mgr
    }

    pub fn worlds(&self) -> &BTreeMap<String, BTreeMap<String, Region>> {
        &self.worlds
    }

    pub fn feature_summary(&self) -> ActiveFeatureSummary {
        self.summary
    }

    pub fn get(&self, world: &str, id: &str) -> Option<&Region> {
        let norm = id.trim().to_ascii_lowercase();
        self.worlds.get(world)?.get(&norm)
    }

    pub fn get_mut(&mut self, world: &str, id: &str) -> Option<&mut Region> {
        let norm = id.trim().to_ascii_lowercase();
        self.worlds.get_mut(world)?.get_mut(&norm)
    }

    pub fn list_world(&self, world: &str) -> Vec<&Region> {
        self.worlds
            .get(world)
            .map(|m| m.values().collect())
            .unwrap_or_default()
    }

    pub fn ensure_global(&mut self, world: &str) -> &mut Region {
        let map = self.worlds.entry(world.to_string()).or_default();
        map.entry(GLOBAL_REGION_ID.to_string())
            .or_insert_with(|| Region::new(GLOBAL_REGION_ID.to_string(), world.to_string(), RegionShape::Global))
    }

    pub fn define(&mut self, world: &str, raw_id: &str, shape: RegionShape) -> Result<(), String> {
        let id = normalize_region_id(raw_id)?;
        if id == GLOBAL_REGION_ID {
            return Err("Cannot define '__global__' directly; modify its flags instead.".to_string());
        }
        let map = self.worlds.entry(world.to_string()).or_default();
        if map.contains_key(&id) {
            return Err(format!("Region '{id}' already exists in world '{world}'."));
        }
        let region = Region::new(id.clone(), world.to_string(), shape);
        map.insert(id, region);
        self.rebuild_index();
        Ok(())
    }

    pub fn redefine(&mut self, world: &str, raw_id: &str, shape: RegionShape) -> Result<(), String> {
        let id = normalize_region_id(raw_id)?;
        if id == GLOBAL_REGION_ID {
            return Err("Cannot redefine '__global__'.".to_string());
        }
        let Some(region) = self.worlds.get_mut(world).and_then(|m| m.get_mut(&id)) else {
            return Err(format!("Region '{id}' does not exist in world '{world}'."));
        };
        region.shape = shape;
        self.rebuild_index();
        Ok(())
    }

    pub fn remove(&mut self, world: &str, raw_id: &str) -> Result<Region, String> {
        let id = normalize_region_id(raw_id)?;
        if id == GLOBAL_REGION_ID {
            return Err("Cannot remove '__global__'.".to_string());
        }
        let Some(map) = self.worlds.get_mut(world) else {
            return Err(format!("Region '{id}' does not exist in world '{world}'."));
        };
        let Some(removed) = map.remove(&id) else {
            return Err(format!("Region '{id}' does not exist in world '{world}'."));
        };
        // Detach any children referencing the removed region.
        for r in map.values_mut() {
            if r.parent.as_deref() == Some(id.as_str()) {
                r.parent = None;
            }
        }
        self.rebuild_index();
        Ok(removed)
    }

    pub fn set_priority(&mut self, world: &str, raw_id: &str, priority: i32) -> Result<(), String> {
        let id = normalize_region_id(raw_id)?;
        let Some(region) = self.worlds.get_mut(world).and_then(|m| m.get_mut(&id)) else {
            return Err(format!("Region '{id}' does not exist in world '{world}'."));
        };
        region.priority = priority;
        Ok(())
    }

    /// Set or clear a region's parent with full cycle detection.
    pub fn set_parent(
        &mut self,
        world: &str,
        raw_child: &str,
        raw_parent: Option<&str>,
    ) -> Result<(), String> {
        let child = normalize_region_id(raw_child)?;
        if child == GLOBAL_REGION_ID {
            return Err("Cannot set a parent on '__global__'.".to_string());
        }
        let Some(map) = self.worlds.get(world) else {
            return Err(format!("Region '{child}' does not exist in world '{world}'."));
        };
        if !map.contains_key(&child) {
            return Err(format!("Region '{child}' does not exist in world '{world}'."));
        }

        let parent = match raw_parent {
            None => None,
            Some(p) => {
                let p_norm = normalize_region_id(p)?;
                if p_norm == child {
                    return Err("A region cannot be its own parent.".to_string());
                }
                if !map.contains_key(&p_norm) {
                    return Err(format!("Parent region '{p_norm}' does not exist in world '{world}'."));
                }
                // Walk ancestor chain from `p_norm` to ensure `child` is never reached.
                let mut cursor = Some(p_norm.as_str());
                let mut visited = HashSet::new();
                while let Some(curr) = cursor {
                    if curr == child {
                        return Err(format!(
                            "Inheritance cycle detected: '{p_norm}' already inherits from '{child}'."
                        ));
                    }
                    if !visited.insert(curr) {
                        return Err("Existing cycle detected in parent chain.".to_string());
                    }
                    cursor = map.get(curr).and_then(|r| r.parent.as_deref());
                }
                Some(p_norm)
            }
        };

        if let Some(region) = self.worlds.get_mut(world).and_then(|m| m.get_mut(&child)) {
            region.parent = parent;
        }
        self.recompute_summary();
        Ok(())
    }

    pub fn set_flag(
        &mut self,
        world: &str,
        raw_id: &str,
        key: FlagKey,
        value: Option<FlagValue>,
    ) -> Result<(), String> {
        let id = normalize_region_id(raw_id)?;
        if id == GLOBAL_REGION_ID {
            self.ensure_global(world);
        }
        let Some(region) = self.worlds.get_mut(world).and_then(|m| m.get_mut(&id)) else {
            return Err(format!("Region '{id}' does not exist in world '{world}'."));
        };
        match value {
            Some(v) => {
                region.flags.insert(key, v);
            }
            None => {
                region.flags.remove(&key);
            }
        }
        self.recompute_summary();
        Ok(())
    }

    pub fn add_owner(&mut self, world: &str, raw_id: &str, entry: &str) -> Result<bool, String> {
        let id = normalize_region_id(raw_id)?;
        let Some(region) = self.worlds.get_mut(world).and_then(|m| m.get_mut(&id)) else {
            return Err(format!("Region '{id}' does not exist in world '{world}'."));
        };
        Ok(region.owners.add_entry(entry))
    }

    pub fn remove_owner(&mut self, world: &str, raw_id: &str, entry: &str) -> Result<bool, String> {
        let id = normalize_region_id(raw_id)?;
        let Some(region) = self.worlds.get_mut(world).and_then(|m| m.get_mut(&id)) else {
            return Err(format!("Region '{id}' does not exist in world '{world}'."));
        };
        Ok(region.owners.remove_entry(entry))
    }

    pub fn add_member(&mut self, world: &str, raw_id: &str, entry: &str) -> Result<bool, String> {
        let id = normalize_region_id(raw_id)?;
        let Some(region) = self.worlds.get_mut(world).and_then(|m| m.get_mut(&id)) else {
            return Err(format!("Region '{id}' does not exist in world '{world}'."));
        };
        Ok(region.members.add_entry(entry))
    }

    pub fn remove_member(&mut self, world: &str, raw_id: &str, entry: &str) -> Result<bool, String> {
        let id = normalize_region_id(raw_id)?;
        let Some(region) = self.worlds.get_mut(world).and_then(|m| m.get_mut(&id)) else {
            return Err(format!("Region '{id}' does not exist in world '{world}'."));
        };
        Ok(region.members.remove_entry(entry))
    }

    /// O(regions-in-chunk) query returning all matching regions at `(world, x, y, z)`,
    /// sorted by `priority DESC, id ASC`, with `__global__` appended last (if present).
    pub fn regions_at(&self, world: &str, x: i32, y: i32, z: i32) -> Vec<&Region> {
        let Some(world_map) = self.worlds.get(world) else {
            return Vec::new();
        };

        let (cx, cz) = chunk_of(x, z);
        let mut matches: Vec<&Region> = Vec::new();

        if let Some(ids) = self.chunk_index.get(&(world.to_string(), cx, cz)) {
            for id in ids {
                if let Some(r) = world_map.get(id) {
                    if r.shape.contains(x, y, z) {
                        matches.push(r);
                    }
                }
            }
        }

        matches.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));

        if let Some(global) = world_map.get(GLOBAL_REGION_ID) {
            matches.push(global);
        }

        matches
    }

    /// Number of indexed chunk buckets (for diagnostics/tests).
    pub fn indexed_chunk_count(&self) -> usize {
        self.chunk_index.len()
    }

    pub fn rebuild_index(&mut self) {
        self.chunk_index.clear();
        for (world, map) in &self.worlds {
            for (id, region) in map {
                if region.is_global() {
                    continue;
                }
                if let Some((min_x, min_z, max_x, max_z)) = region.shape.xz_bounds() {
                    let (min_cx, min_cz) = chunk_of(min_x, min_z);
                    let (max_cx, max_cz) = chunk_of(max_x, max_z);
                    for cx in min_cx..=max_cx {
                        for cz in min_cz..=max_cz {
                            self.chunk_index
                                .entry((world.clone(), cx, cz))
                                .or_default()
                                .push(id.clone());
                        }
                    }
                }
            }
        }
        self.recompute_summary();
    }

    fn recompute_summary(&mut self) {
        let mut s = ActiveFeatureSummary::default();
        for map in self.worlds.values() {
            for r in map.values() {
                if !r.is_global() || !r.flags.is_empty() {
                    s.has_any_regions = true;
                }
                for (k, v) in &r.flags {
                    match k {
                        FlagKey::Entry | FlagKey::Exit | FlagKey::Greeting | FlagKey::Farewell => {
                            s.has_move_flags = true;
                        }
                        FlagKey::MobSpawning => {
                            if v.as_state() == Some(TriState::Deny) {
                                s.has_mob_spawn_deny = true;
                            }
                        }
                        FlagKey::BlockedCmds | FlagKey::AllowedCmds => {
                            s.has_command_flags = true;
                        }
                        FlagKey::Tnt | FlagKey::CreeperExplosion => {
                            s.has_explosion_flags = true;
                        }
                        FlagKey::ItemDrop | FlagKey::ItemPickup => {
                            s.has_item_flags = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        self.summary = s;
    }
}
