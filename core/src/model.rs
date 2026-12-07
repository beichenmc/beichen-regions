use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

pub const GLOBAL_REGION_ID: &str = "__global__";

/// Normalized region identifier validation.
pub fn normalize_region_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("Region ID must be 1..=64 characters.".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Region ID may only contain letters, digits, '_' and '-'.".to_string());
    }
    Ok(trimmed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockCoord {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl BlockCoord {
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeleportLocation {
    pub world: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RegionShape {
    Global,
    Cuboid {
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
    },
    Polygon2D {
        points: Vec<(i32, i32)>,
        min_y: i32,
        max_y: i32,
    },
}

impl RegionShape {
    pub fn cuboid(a: BlockCoord, b: BlockCoord) -> Self {
        Self::Cuboid {
            min_x: a.x.min(b.x),
            min_y: a.y.min(b.y),
            min_z: a.z.min(b.z),
            max_x: a.x.max(b.x),
            max_y: a.y.max(b.y),
            max_z: a.z.max(b.z),
        }
    }

    pub fn polygon_2d(points: Vec<(i32, i32)>, min_y: i32, max_y: i32) -> Result<Self, String> {
        if points.len() < 3 {
            return Err("Polygon regions require at least 3 (x, z) vertices.".to_string());
        }
        Ok(Self::Polygon2D {
            points,
            min_y: min_y.min(max_y),
            max_y: min_y.max(max_y),
        })
    }

    /// Inclusive 2D bounding box `(min_x, min_z, max_x, max_z)` for chunk indexing.
    /// Returns `None` for `Global` or empty polygon.
    pub fn xz_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        match self {
            Self::Global => None,
            Self::Cuboid {
                min_x,
                min_z,
                max_x,
                max_z,
                ..
            } => Some((*min_x, *min_z, *max_x, *max_z)),
            Self::Polygon2D { points, .. } => {
                let mut iter = points.iter();
                let &(x0, z0) = iter.next()?;
                let (mut min_x, mut max_x) = (x0, x0);
                let (mut min_z, mut max_z) = (z0, z0);
                for &(x, z) in iter {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_z = min_z.min(z);
                    max_z = max_z.max(z);
                }
                Some((min_x, min_z, max_x, max_z))
            }
        }
    }

    pub fn contains(&self, x: i32, y: i32, z: i32) -> bool {
        match self {
            Self::Global => true,
            Self::Cuboid {
                min_x,
                min_y,
                min_z,
                max_x,
                max_y,
                max_z,
            } => {
                x >= *min_x
                    && x <= *max_x
                    && y >= *min_y
                    && y <= *max_y
                    && z >= *min_z
                    && z <= *max_z
            }
            Self::Polygon2D {
                points,
                min_y,
                max_y,
            } => {
                if y < *min_y || y > *max_y || points.len() < 3 {
                    return false;
                }
                point_in_polygon_2d(x, z, points)
            }
        }
    }

    pub fn center(&self) -> Option<(f64, f64, f64)> {
        match self {
            Self::Global => None,
            Self::Cuboid {
                min_x,
                min_y,
                min_z,
                max_x,
                max_y,
                max_z,
            } => Some((
                (*min_x as f64 + *max_x as f64) * 0.5 + 0.5,
                (*min_y as f64 + *max_y as f64) * 0.5,
                (*min_z as f64 + *max_z as f64) * 0.5 + 0.5,
            )),
            Self::Polygon2D {
                points,
                min_y,
                max_y,
            } => {
                if points.is_empty() {
                    return None;
                }
                let n = points.len() as f64;
                let sx: f64 = points.iter().map(|p| p.0 as f64).sum();
                let sz: f64 = points.iter().map(|p| p.1 as f64).sum();
                Some((sx / n + 0.5, (*min_y as f64 + *max_y as f64) * 0.5, sz / n + 0.5))
            }
        }
    }

    pub fn volume_estimate(&self) -> u64 {
        match self {
            Self::Global => 0,
            Self::Cuboid {
                min_x,
                min_y,
                min_z,
                max_x,
                max_y,
                max_z,
            } => {
                let dx = (*max_x as i64 - *min_x as i64 + 1).max(0) as u64;
                let dy = (*max_y as i64 - *min_y as i64 + 1).max(0) as u64;
                let dz = (*max_z as i64 - *min_z as i64 + 1).max(0) as u64;
                dx.saturating_mul(dy).saturating_mul(dz)
            }
            Self::Polygon2D {
                points,
                min_y,
                max_y,
            } => {
                if points.len() < 3 {
                    return 0;
                }
                let mut area2: i64 = 0;
                for i in 0..points.len() {
                    let (x1, z1) = points[i];
                    let (x2, z2) = points[(i + 1) % points.len()];
                    area2 += (x1 as i64) * (z2 as i64) - (x2 as i64) * (z1 as i64);
                }
                let area = (area2.unsigned_abs() / 2).max(1);
                let dy = (*max_y as i64 - *min_y as i64 + 1).max(0) as u64;
                area.saturating_mul(dy)
            }
        }
    }
}

/// Ray-casting + inclusive segment-boundary check for integer 2D polygons.
fn point_in_polygon_2d(px: i32, pz: i32, pts: &[(i32, i32)]) -> bool {
    let n = pts.len();
    let mut inside = false;
    let px64 = px as i64;
    let pz64 = pz as i64;

    let mut j = n - 1;
    for i in 0..n {
        let (xi, zi) = (pts[i].0 as i64, pts[i].1 as i64);
        let (xj, zj) = (pts[j].0 as i64, pts[j].1 as i64);

        // Inclusive check on polygon edge segment.
        let cross = (px64 - xi) * (zj - zi) - (pz64 - zi) * (xj - xi);
        if cross == 0
            && px64 >= xi.min(xj)
            && px64 <= xi.max(xj)
            && pz64 >= zi.min(zj)
            && pz64 <= zi.max(zj)
        {
            return true;
        }

        // Standard ray-cast to +X.
        let intersects = ((zi > pz64) != (zj > pz64))
            && ((px64 as f64)
                < (xj - xi) as f64 * (pz64 - zi) as f64 / (zj - zi) as f64 + xi as f64);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TriState {
    Allow,
    Deny,
}

impl TriState {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" | "true" | "yes" | "on" => Some(Self::Allow),
            "deny" | "false" | "no" | "off" => Some(Self::Deny),
            _ => None,
        }
    }
}

impl fmt::Display for TriState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Allow => f.write_str("allow"),
            Self::Deny => f.write_str("deny"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FlagKey {
    Build,
    BlockBreak,
    BlockPlace,
    Interact,
    Use,
    ChestAccess,
    Pvp,
    Invincible,
    FallDamage,
    MobSpawning,
    MobDamage,
    Tnt,
    CreeperExplosion,
    OtherExplosion,
    Pistons,
    WaterFlow,
    LavaFlow,
    FireSpread,
    Lighter,
    LavaFire,
    ItemDrop,
    ItemPickup,
    Entry,
    Exit,
    Greeting,
    Farewell,
    EntryDenyMessage,
    BlockedCmds,
    AllowedCmds,
    Teleport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagKind {
    State,
    String,
    StringList,
    Location,
}

impl FlagKey {
    pub const ALL: &'static [FlagKey] = &[
        FlagKey::Build,
        FlagKey::BlockBreak,
        FlagKey::BlockPlace,
        FlagKey::Interact,
        FlagKey::Use,
        FlagKey::ChestAccess,
        FlagKey::Pvp,
        FlagKey::Invincible,
        FlagKey::FallDamage,
        FlagKey::MobSpawning,
        FlagKey::MobDamage,
        FlagKey::Tnt,
        FlagKey::CreeperExplosion,
        FlagKey::OtherExplosion,
        FlagKey::Pistons,
        FlagKey::WaterFlow,
        FlagKey::LavaFlow,
        FlagKey::FireSpread,
        FlagKey::Lighter,
        FlagKey::LavaFire,
        FlagKey::ItemDrop,
        FlagKey::ItemPickup,
        FlagKey::Entry,
        FlagKey::Exit,
        FlagKey::Greeting,
        FlagKey::Farewell,
        FlagKey::EntryDenyMessage,
        FlagKey::BlockedCmds,
        FlagKey::AllowedCmds,
        FlagKey::Teleport,
    ];

    pub fn canonical_name(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::BlockBreak => "block-break",
            Self::BlockPlace => "block-place",
            Self::Interact => "interact",
            Self::Use => "use",
            Self::ChestAccess => "chest-access",
            Self::Pvp => "pvp",
            Self::Invincible => "invincible",
            Self::FallDamage => "fall-damage",
            Self::MobSpawning => "mob-spawning",
            Self::MobDamage => "mob-damage",
            Self::Tnt => "tnt",
            Self::CreeperExplosion => "creeper-explosion",
            Self::OtherExplosion => "other-explosion",
            Self::Pistons => "pistons",
            Self::WaterFlow => "water-flow",
            Self::LavaFlow => "lava-flow",
            Self::FireSpread => "fire-spread",
            Self::Lighter => "lighter",
            Self::LavaFire => "lava-fire",
            Self::ItemDrop => "item-drop",
            Self::ItemPickup => "item-pickup",
            Self::Entry => "entry",
            Self::Exit => "exit",
            Self::Greeting => "greeting",
            Self::Farewell => "farewell",
            Self::EntryDenyMessage => "entry-deny-message",
            Self::BlockedCmds => "blocked-cmds",
            Self::AllowedCmds => "allowed-cmds",
            Self::Teleport => "teleport",
        }
    }

    pub fn kind(self) -> FlagKind {
        match self {
            Self::Greeting | Self::Farewell | Self::EntryDenyMessage => FlagKind::String,
            Self::BlockedCmds | Self::AllowedCmds => FlagKind::StringList,
            Self::Teleport => FlagKind::Location,
            _ => FlagKind::State,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase().replace('_', "-");
        Self::ALL
            .iter()
            .copied()
            .find(|k| k.canonical_name() == norm)
    }

    /// True if this flag is part of the build/protection group that defaults to denying
    /// non-members inside defined non-global regions.
    pub fn is_member_protected_default(self) -> bool {
        matches!(
            self,
            Self::Build
                | Self::BlockBreak
                | Self::BlockPlace
                | Self::Interact
                | Self::Use
                | Self::ChestAccess
        )
    }
}

impl fmt::Display for FlagKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.canonical_name())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FlagValue {
    State(TriState),
    Location(TeleportLocation),
    StringList(Vec<String>),
    StringVal(String),
}

impl FlagValue {
    pub fn as_state(&self) -> Option<TriState> {
        match self {
            Self::State(s) => Some(*s),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::StringVal(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[String]> {
        match self {
            Self::StringList(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    pub fn as_location(&self) -> Option<&TeleportLocation> {
        match self {
            Self::Location(l) => Some(l),
            _ => None,
        }
    }
}

impl fmt::Display for FlagValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::State(s) => write!(f, "{s}"),
            Self::StringVal(s) => f.write_str(s),
            Self::StringList(list) => f.write_str(&list.join(", ")),
            Self::Location(loc) => {
                write!(f, "{} ({:.1}, {:.1}, {:.1})", loc.world, loc.x, loc.y, loc.z)
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberSet {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub players: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub groups: BTreeSet<String>,
}

impl MemberSet {
    pub fn is_empty(&self) -> bool {
        self.players.is_empty() && self.groups.is_empty()
    }

    /// Add either `g:<group>` or a player UUID/name (normalized lowercase).
    pub fn add_entry(&mut self, raw: &str) -> bool {
        let trimmed = raw.trim();
        if let Some(group) = trimmed
            .strip_prefix("g:")
            .or_else(|| trimmed.strip_prefix("G:"))
        {
            let g = group.trim().to_ascii_lowercase();
            if g.is_empty() {
                return false;
            }
            self.groups.insert(g)
        } else {
            let p = trimmed.to_ascii_lowercase();
            if p.is_empty() {
                return false;
            }
            self.players.insert(p)
        }
    }

    pub fn remove_entry(&mut self, raw: &str) -> bool {
        let trimmed = raw.trim();
        if let Some(group) = trimmed
            .strip_prefix("g:")
            .or_else(|| trimmed.strip_prefix("G:"))
        {
            let g = group.trim().to_ascii_lowercase();
            self.groups.remove(&g)
        } else {
            let p = trimmed.to_ascii_lowercase();
            self.players.remove(&p)
        }
    }

    pub fn matches(&self, actor: &ActorContext) -> bool {
        let uuid_low = actor.uuid.to_ascii_lowercase();
        let name_low = actor.name.to_ascii_lowercase();
        if self.players.contains(&uuid_low) || self.players.contains(&name_low) {
            return true;
        }
        if let Some(ref group) = actor.primary_group {
            if self.groups.contains(&group.to_ascii_lowercase()) {
                return true;
            }
        }
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorContext {
    pub uuid: String,
    pub name: String,
    pub primary_group: Option<String>,
    pub bypass: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Region {
    pub id: String,
    pub world: String,
    pub shape: RegionShape,
    #[serde(default)]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "MemberSet::is_empty")]
    pub owners: MemberSet,
    #[serde(default, skip_serializing_if = "MemberSet::is_empty")]
    pub members: MemberSet,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub flags: BTreeMap<FlagKey, FlagValue>,
}

impl Region {
    pub fn new(id: String, world: String, shape: RegionShape) -> Self {
        Self {
            id,
            world,
            shape,
            priority: 0,
            parent: None,
            owners: MemberSet::default(),
            members: MemberSet::default(),
            flags: BTreeMap::new(),
        }
    }

    pub fn is_global(&self) -> bool {
        self.id == GLOBAL_REGION_ID || matches!(self.shape, RegionShape::Global)
    }
}
