use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::index::RegionManager;
use crate::model::Region;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionsConfig {
    #[serde(default = "default_wand_item")]
    pub wand_item: String,
    #[serde(default = "default_deny_message")]
    pub default_deny_message: String,
    #[serde(default = "default_entry_deny_message")]
    pub default_entry_deny_message: String,
    #[serde(default = "default_cmd_deny_message")]
    pub default_cmd_deny_message: String,
}

fn default_wand_item() -> String {
    "minecraft:wooden_axe".to_string()
}

fn default_deny_message() -> String {
    "<red>You don't have permission to do that here.</red>".to_string()
}

fn default_entry_deny_message() -> String {
    "<red>You are not permitted to enter this region.</red>".to_string()
}

fn default_cmd_deny_message() -> String {
    "<red>That command is not allowed in this region.</red>".to_string()
}

impl Default for RegionsConfig {
    fn default() -> Self {
        Self {
            wand_item: default_wand_item(),
            default_deny_message: default_deny_message(),
            default_entry_deny_message: default_entry_deny_message(),
            default_cmd_deny_message: default_cmd_deny_message(),
        }
    }
}

impl RegionsConfig {
    pub fn from_yaml(raw: &str) -> Result<Self, String> {
        serde_yaml::from_str(raw).map_err(|e| format!("Invalid config.yml: {e}"))
    }

    pub fn to_yaml(&self) -> Result<String, String> {
        serde_yaml::to_string(self).map_err(|e| format!("Failed to serialize config.yml: {e}"))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RegionsDiskFile {
    #[serde(default)]
    worlds: BTreeMap<String, BTreeMap<String, Region>>,
}

pub fn serialize_regions(mgr: &RegionManager) -> Result<String, String> {
    let file = RegionsDiskFile {
        worlds: mgr.worlds().clone(),
    };
    serde_yaml::to_string(&file).map_err(|e| format!("Failed to serialize regions.yml: {e}"))
}

pub fn deserialize_regions(raw: &str) -> Result<RegionManager, String> {
    if raw.trim().is_empty() {
        return Ok(RegionManager::new());
    }
    let file: RegionsDiskFile =
        serde_yaml::from_str(raw).map_err(|e| format!("Invalid regions.yml: {e}"))?;
    Ok(RegionManager::from_worlds(file.worlds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BlockCoord, FlagKey, FlagValue, RegionShape, TriState};

    #[test]
    fn roundtrip_yaml_regions_and_config() {
        let cfg = RegionsConfig::default();
        let cfg_yaml = cfg.to_yaml().unwrap();
        let cfg2 = RegionsConfig::from_yaml(&cfg_yaml).unwrap();
        assert_eq!(cfg.wand_item, cfg2.wand_item);

        let mut mgr = RegionManager::new();
        mgr.define(
            "minecraft:overworld",
            "market",
            RegionShape::cuboid(BlockCoord::new(-10, 60, -10), BlockCoord::new(10, 80, 10)),
        )
        .unwrap();
        mgr.set_flag(
            "minecraft:overworld",
            "market",
            FlagKey::Pvp,
            Some(FlagValue::State(TriState::Deny)),
        )
        .unwrap();
        mgr.add_owner("minecraft:overworld", "market", "g:staff").unwrap();

        let yaml = serialize_regions(&mgr).unwrap();
        let loaded = deserialize_regions(&yaml).unwrap();
        let r = loaded.get("minecraft:overworld", "market").unwrap();
        assert_eq!(r.flags.get(&FlagKey::Pvp), Some(&FlagValue::State(TriState::Deny)));
        assert!(r.owners.groups.contains("staff"));
    }
}
