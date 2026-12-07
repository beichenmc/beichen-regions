use std::collections::HashSet;

use crate::index::RegionManager;
use crate::model::{ActorContext, BlockCoord, FlagKey, FlagValue, Region, TriState};

/// Result of moving from one block to another across region boundaries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MoveTransition {
    pub allowed: bool,
    pub deny_message: Option<String>,
    pub farewells: Vec<String>,
    pub greetings: Vec<String>,
}

/// Resolve a flag value on `region` walking its parent inheritance chain safely.
pub fn resolve_flag_in_chain<'a>(
    mgr: &'a RegionManager,
    world: &str,
    region: &'a Region,
    flag: FlagKey,
) -> Option<&'a FlagValue> {
    let mut visited = HashSet::new();
    let mut current = Some(region);
    while let Some(r) = current {
        if !visited.insert(r.id.as_str()) {
            break;
        }
        if let Some(val) = r.flags.get(&flag) {
            return Some(val);
        }
        current = r
            .parent
            .as_deref()
            .and_then(|pid| mgr.get(world, pid));
    }
    None
}

/// Check whether `actor` is an owner or member of `region` or any of its ancestors.
pub fn is_member_in_chain(
    mgr: &RegionManager,
    world: &str,
    region: &Region,
    actor: &ActorContext,
) -> bool {
    let mut visited = HashSet::new();
    let mut current = Some(region);
    while let Some(r) = current {
        if !visited.insert(r.id.as_str()) {
            break;
        }
        if r.owners.matches(actor) || r.members.matches(actor) {
            return true;
        }
        current = r
            .parent
            .as_deref()
            .and_then(|pid| mgr.get(world, pid));
    }
    false
}

/// Query a tri-state flag at `(world, x, y, z)` for an optional actor.
///
/// Resolution rules:
/// 1. Bypass actors (`actor.bypass == true`) are always allowed for player-action flags
///    (except `Invincible`, where bypass does not grant invincibility).
/// 2. Applicable regions are inspected in priority order (non-global regions take precedence
///    over `__global__`).
/// 3. At the highest priority where the flag (or fallback `Build` for build-family flags) is set,
///    `Deny` beats `Allow`.
/// 4. For member-protected flags (`build`, `block-break`, `block-place`, `interact`, `use`,
///    `chest-access`), if at least one non-global region covers the point and no explicit flag
///    resolved it, members/owners are allowed and non-members are denied.
/// 5. Otherwise default: `Invincible` defaults to `false`; all other flags default to `true`.
pub fn query_allowed(
    mgr: &RegionManager,
    world: &str,
    x: i32,
    y: i32,
    z: i32,
    flag: FlagKey,
    actor: Option<&ActorContext>,
) -> bool {
    if let Some(act) = actor {
        if act.bypass && flag != FlagKey::Invincible {
            return true;
        }
    }

    let applicable = mgr.regions_at(world, x, y, z);
    if applicable.is_empty() {
        return default_flag_allowed(flag);
    }

    // Separate non-global regions from __global__ so defined regions always outrank __global__.
    let non_global: Vec<&Region> = applicable.iter().copied().filter(|r| !r.is_global()).collect();
    let global: Option<&Region> = applicable.iter().copied().find(|r| r.is_global());

    // Helper to resolve explicit state across a slice of priority-sorted regions.
    let resolve_slice = |slice: &[&Region], key: FlagKey| -> Option<TriState> {
        let mut best_prio: Option<i32> = None;
        let mut winning: Option<TriState> = None;
        for &r in slice {
            if let Some(bp) = best_prio {
                if r.priority < bp {
                    break;
                }
            }
            if let Some(st) = resolve_flag_in_chain(mgr, world, r, key).and_then(FlagValue::as_state) {
                best_prio = Some(r.priority);
                winning = match winning {
                    Some(TriState::Deny) => Some(TriState::Deny),
                    _ => Some(st),
                };
            }
        }
        winning
    };

    // 1. Check explicit flag on non-global regions first.
    if let Some(st) = resolve_slice(&non_global, flag) {
        // For Entry/Exit, members/owners of the denying region may still enter/exit.
        if st == TriState::Deny && matches!(flag, FlagKey::Entry | FlagKey::Exit) {
            if let Some(act) = actor {
                if non_global.iter().any(|r| is_member_in_chain(mgr, world, r, act)) {
                    return true;
                }
            }
        }
        return st == TriState::Allow;
    }

    // 2. For specific build sub-flags (`block-break`, `block-place`, `interact`, `use`, `chest-access`),
    //    fall back to explicit `build` flag on non-global regions.
    if flag.is_member_protected_default() && flag != FlagKey::Build {
        if let Some(st) = resolve_slice(&non_global, FlagKey::Build) {
            return st == TriState::Allow;
        }
    }

    // 3. Default membership protection inside non-global regions.
    if flag.is_member_protected_default() && !non_global.is_empty() {
        return match actor {
            Some(act) => non_global
                .iter()
                .any(|r| is_member_in_chain(mgr, world, r, act)),
            None => false,
        };
    }

    // 4. Check __global__ region fallback.
    if let Some(g) = global {
        if let Some(st) = resolve_flag_in_chain(mgr, world, g, flag).and_then(FlagValue::as_state) {
            return st == TriState::Allow;
        }
        if flag.is_member_protected_default() && flag != FlagKey::Build {
            if let Some(st) =
                resolve_flag_in_chain(mgr, world, g, FlagKey::Build).and_then(FlagValue::as_state)
            {
                return st == TriState::Allow;
            }
        }
    }

    default_flag_allowed(flag)
}

fn default_flag_allowed(flag: FlagKey) -> bool {
    match flag {
        FlagKey::Invincible => false,
        _ => true,
    }
}

/// Resolve the highest-priority string flag at `(world, x, y, z)`.
pub fn query_string<'a>(
    mgr: &'a RegionManager,
    world: &str,
    x: i32,
    y: i32,
    z: i32,
    flag: FlagKey,
) -> Option<&'a str> {
    let applicable = mgr.regions_at(world, x, y, z);
    for r in applicable {
        if let Some(s) = resolve_flag_in_chain(mgr, world, r, flag).and_then(FlagValue::as_str) {
            return Some(s);
        }
    }
    None
}

/// Check if a command (without leading `/`, case-insensitive) is permitted at `(world, x, y, z)`.
pub fn query_command_allowed(
    mgr: &RegionManager,
    world: &str,
    x: i32,
    y: i32,
    z: i32,
    cmd_name: &str,
    actor: &ActorContext,
) -> bool {
    if actor.bypass {
        return true;
    }
    let norm = cmd_name.trim().trim_start_matches('/').to_ascii_lowercase();
    let applicable = mgr.regions_at(world, x, y, z);

    // If any applicable region specifies `allowed-cmds`, command must be in the highest-priority whitelist.
    for r in &applicable {
        if let Some(list) =
            resolve_flag_in_chain(mgr, world, r, FlagKey::AllowedCmds).and_then(FlagValue::as_list)
        {
            if !list.is_empty() {
                return list
                    .iter()
                    .any(|c| c.trim().trim_start_matches('/').eq_ignore_ascii_case(&norm));
            }
        }
    }

    // Otherwise check `blocked-cmds` blacklist.
    for r in &applicable {
        if let Some(list) =
            resolve_flag_in_chain(mgr, world, r, FlagKey::BlockedCmds).and_then(FlagValue::as_list)
        {
            if list
                .iter()
                .any(|c| c.trim().trim_start_matches('/').eq_ignore_ascii_case(&norm))
            {
                return false;
            }
        }
    }

    true
}

/// Fast-path O(1) check used before querying host permissions on `PlayerMove`:
/// returns `true` when both coordinates belong to the exact same priority-sorted
/// set of regions (avoiding unnecessary `has_permission` host calls).
pub fn same_region_set(mgr: &RegionManager, world: &str, a: BlockCoord, b: BlockCoord) -> bool {
    if a == b {
        return true;
    }
    let ra = mgr.regions_at(world, a.x, a.y, a.z);
    let rb = mgr.regions_at(world, b.x, b.y, b.z);
    ra.len() == rb.len() && ra.iter().zip(rb.iter()).all(|(x, y)| x.id == y.id)
}

/// True if `pos` is inside any non-global region that `origin` is NOT inside.
fn crosses_into_protected_region(
    mgr: &RegionManager,
    world: &str,
    origin: BlockCoord,
    pos: BlockCoord,
) -> bool {
    let origin_regions = mgr.regions_at(world, origin.x, origin.y, origin.z);
    let target_regions = mgr.regions_at(world, pos.x, pos.y, pos.z);
    for r in target_regions {
        if r.is_global() {
            continue;
        }
        if !origin_regions.iter().any(|o| o.id == r.id) {
            return true;
        }
    }
    false
}

/// Evaluate whether a piston push/retract is allowed across all affected coordinates.
/// Denies when:
/// - `pistons=deny` applies to the piston or any moved/destroyed block, OR
/// - the piston crosses from outside into a non-global region whose `build` flag
///   denies non-members (unless `pistons=allow` is explicitly set there).
pub fn is_piston_allowed(
    mgr: &RegionManager,
    world: &str,
    piston: BlockCoord,
    moved_from: &[BlockCoord],
    moved_to: &[BlockCoord],
    destroyed: &[BlockCoord],
) -> bool {
    if !query_allowed(mgr, world, piston.x, piston.y, piston.z, FlagKey::Pistons, None) {
        return false;
    }
    for &pos in moved_from.iter().chain(moved_to.iter()).chain(destroyed.iter()) {
        if !query_allowed(mgr, world, pos.x, pos.y, pos.z, FlagKey::Pistons, None) {
            return false;
        }
        if crosses_into_protected_region(mgr, world, piston, pos) {
            let explicit_allow = mgr
                .regions_at(world, pos.x, pos.y, pos.z)
                .into_iter()
                .filter(|r| !r.is_global())
                .any(|r| {
                    resolve_flag_in_chain(mgr, world, r, FlagKey::Pistons)
                        .and_then(FlagValue::as_state)
                        == Some(TriState::Allow)
                });
            if !explicit_allow
                && !query_allowed(mgr, world, pos.x, pos.y, pos.z, FlagKey::Build, None)
            {
                return false;
            }
        }
    }
    true
}

/// Evaluate whether fluid (`minecraft:water` or `minecraft:lava`) may flow from `from` to `to`.
pub fn is_fluid_flow_allowed(
    mgr: &RegionManager,
    world: &str,
    from: BlockCoord,
    to: BlockCoord,
    fluid: &str,
) -> bool {
    let flag = if fluid.contains("lava") {
        FlagKey::LavaFlow
    } else {
        FlagKey::WaterFlow
    };
    if !query_allowed(mgr, world, to.x, to.y, to.z, flag, None) {
        return false;
    }
    if crosses_into_protected_region(mgr, world, from, to) {
        let explicit_allow = mgr
            .regions_at(world, to.x, to.y, to.z)
            .into_iter()
            .filter(|r| !r.is_global())
            .any(|r| {
                resolve_flag_in_chain(mgr, world, r, flag).and_then(FlagValue::as_state)
                    == Some(TriState::Allow)
            });
        if !explicit_allow
            && !query_allowed(mgr, world, to.x, to.y, to.z, FlagKey::Build, None)
        {
            return false;
        }
    }
    true
}

/// Evaluate whether fire spread / burnout / lava ignition from `source` to `target` is allowed.
pub fn is_block_spread_allowed(
    mgr: &RegionManager,
    world: &str,
    source: BlockCoord,
    target: BlockCoord,
    block: &str,
) -> bool {
    let flag = if block.contains("lava") {
        FlagKey::LavaFire
    } else {
        FlagKey::FireSpread
    };
    if !query_allowed(mgr, world, target.x, target.y, target.z, flag, None) {
        return false;
    }
    if flag == FlagKey::FireSpread
        && !query_allowed(mgr, world, source.x, source.y, source.z, FlagKey::FireSpread, None)
    {
        return false;
    }
    if crosses_into_protected_region(mgr, world, source, target) {
        let explicit_allow = mgr
            .regions_at(world, target.x, target.y, target.z)
            .into_iter()
            .filter(|r| !r.is_global())
            .any(|r| {
                resolve_flag_in_chain(mgr, world, r, flag).and_then(FlagValue::as_state)
                    == Some(TriState::Allow)
            });
        if !explicit_allow
            && !query_allowed(mgr, world, target.x, target.y, target.z, FlagKey::Build, None)
        {
            return false;
        }
    }
    true
}

/// Evaluate region entry/exit permissions and greeting/farewell messages when moving
/// from `from` to `to` in `world`.
pub fn evaluate_move_transition(
    mgr: &RegionManager,
    world: &str,
    from: BlockCoord,
    to: BlockCoord,
    actor: &ActorContext,
) -> MoveTransition {
    if from == to {
        return MoveTransition {
            allowed: true,
            ..Default::default()
        };
    }

    let from_regions = mgr.regions_at(world, from.x, from.y, from.z);
    let to_regions = mgr.regions_at(world, to.x, to.y, to.z);

    let from_ids: HashSet<&str> = from_regions.iter().map(|r| r.id.as_str()).collect();
    let to_ids: HashSet<&str> = to_regions.iter().map(|r| r.id.as_str()).collect();

    if from_ids == to_ids {
        return MoveTransition {
            allowed: true,
            ..Default::default()
        };
    }

    // Check exit on regions being left.
    if !actor.bypass {
        for r in &from_regions {
            if !to_ids.contains(r.id.as_str()) {
                if resolve_flag_in_chain(mgr, world, r, FlagKey::Exit)
                    .and_then(FlagValue::as_state)
                    == Some(TriState::Deny)
                    && !is_member_in_chain(mgr, world, r, actor)
                {
                    let msg = resolve_flag_in_chain(mgr, world, r, FlagKey::EntryDenyMessage)
                        .and_then(FlagValue::as_str)
                        .map(str::to_string);
                    return MoveTransition {
                        allowed: false,
                        deny_message: msg,
                        ..Default::default()
                    };
                }
            }
        }

        // Check entry on regions being entered.
        for r in &to_regions {
            if !from_ids.contains(r.id.as_str()) {
                if resolve_flag_in_chain(mgr, world, r, FlagKey::Entry)
                    .and_then(FlagValue::as_state)
                    == Some(TriState::Deny)
                    && !is_member_in_chain(mgr, world, r, actor)
                {
                    let msg = resolve_flag_in_chain(mgr, world, r, FlagKey::EntryDenyMessage)
                        .and_then(FlagValue::as_str)
                        .map(str::to_string);
                    return MoveTransition {
                        allowed: false,
                        deny_message: msg,
                        ..Default::default()
                    };
                }
            }
        }
    }

    let mut farewells = Vec::new();
    for r in &from_regions {
        if !to_ids.contains(r.id.as_str()) {
            if let Some(msg) =
                resolve_flag_in_chain(mgr, world, r, FlagKey::Farewell).and_then(FlagValue::as_str)
            {
                farewells.push(msg.to_string());
            }
        }
    }

    let mut greetings = Vec::new();
    for r in &to_regions {
        if !from_ids.contains(r.id.as_str()) {
            if let Some(msg) =
                resolve_flag_in_chain(mgr, world, r, FlagKey::Greeting).and_then(FlagValue::as_str)
            {
                greetings.push(msg.to_string());
            }
        }
    }

    MoveTransition {
        allowed: true,
        deny_message: None,
        farewells,
        greetings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RegionShape;

    fn actor(uuid: &str, name: &str, group: Option<&str>, bypass: bool) -> ActorContext {
        ActorContext {
            uuid: uuid.to_string(),
            name: name.to_string(),
            primary_group: group.map(str::to_string),
            bypass,
        }
    }

    #[test]
    fn cuboid_default_protection_and_membership() {
        let mut mgr = RegionManager::new();
        let shape = RegionShape::cuboid(BlockCoord::new(0, 60, 0), BlockCoord::new(20, 80, 20));
        mgr.define("minecraft:overworld", "spawn", shape).unwrap();
        mgr.add_member("minecraft:overworld", "spawn", "alice").unwrap();
        mgr.add_owner("minecraft:overworld", "spawn", "g:builders").unwrap();

        let stranger = actor("u1", "bob", Some("default"), false);
        let member = actor("u2", "alice", Some("default"), false);
        let group_owner = actor("u3", "carol", Some("builders"), false);
        let bypass_admin = actor("u4", "admin", Some("admin"), true);

        assert!(!query_allowed(&mgr, "minecraft:overworld", 10, 64, 10, FlagKey::BlockBreak, Some(&stranger)));
        assert!(query_allowed(&mgr, "minecraft:overworld", 10, 64, 10, FlagKey::BlockBreak, Some(&member)));
        assert!(query_allowed(&mgr, "minecraft:overworld", 10, 64, 10, FlagKey::BlockPlace, Some(&group_owner)));
        assert!(query_allowed(&mgr, "minecraft:overworld", 10, 64, 10, FlagKey::ChestAccess, Some(&bypass_admin)));
        // Outside region is allowed by default.
        assert!(query_allowed(&mgr, "minecraft:overworld", 50, 64, 50, FlagKey::BlockBreak, Some(&stranger)));
    }

    #[test]
    fn polygon_2d_containment_and_chunk_index() {
        let mut mgr = RegionManager::new();
        // L-shaped / diamond polygon around (0,0)..(30,30)
        let poly = RegionShape::polygon_2d(vec![(0, 0), (30, 0), (30, 30), (0, 30)], 0, 100).unwrap();
        mgr.define("minecraft:overworld", "arena", poly).unwrap();
        mgr.set_flag(
            "minecraft:overworld",
            "arena",
            FlagKey::Pvp,
            Some(FlagValue::State(TriState::Deny)),
        )
        .unwrap();

        assert!(mgr.indexed_chunk_count() >= 4);
        let p = actor("u1", "bob", None, false);
        assert!(!query_allowed(&mgr, "minecraft:overworld", 15, 50, 15, FlagKey::Pvp, Some(&p)));
        assert!(!query_allowed(&mgr, "minecraft:overworld", 0, 50, 0, FlagKey::Pvp, Some(&p))); // edge
        assert!(query_allowed(&mgr, "minecraft:overworld", 35, 50, 15, FlagKey::Pvp, Some(&p)));
        assert!(query_allowed(&mgr, "minecraft:overworld", 15, 120, 15, FlagKey::Pvp, Some(&p))); // above max_y
    }

    #[test]
    fn priority_and_parent_inheritance_with_cycle_detection() {
        let mut mgr = RegionManager::new();
        let outer = RegionShape::cuboid(BlockCoord::new(0, 0, 0), BlockCoord::new(100, 100, 100));
        let inner = RegionShape::cuboid(BlockCoord::new(10, 0, 10), BlockCoord::new(20, 100, 20));
        mgr.define("minecraft:overworld", "city", outer).unwrap();
        mgr.define("minecraft:overworld", "plot", inner).unwrap();
        mgr.set_priority("minecraft:overworld", "plot", 10).unwrap();
        mgr.set_parent("minecraft:overworld", "plot", Some("city")).unwrap();

        // Cycle must be rejected.
        assert!(mgr.set_parent("minecraft:overworld", "city", Some("plot")).is_err());
        assert!(mgr.set_parent("minecraft:overworld", "city", Some("city")).is_err());

        mgr.set_flag(
            "minecraft:overworld",
            "city",
            FlagKey::Pvp,
            Some(FlagValue::State(TriState::Deny)),
        )
        .unwrap();
        let p = actor("u1", "bob", None, false);
        // `plot` inherits pvp=deny from `city`.
        assert!(!query_allowed(&mgr, "minecraft:overworld", 15, 64, 15, FlagKey::Pvp, Some(&p)));

        // Override on higher-priority `plot`.
        mgr.set_flag(
            "minecraft:overworld",
            "plot",
            FlagKey::Pvp,
            Some(FlagValue::State(TriState::Allow)),
        )
        .unwrap();
        assert!(query_allowed(&mgr, "minecraft:overworld", 15, 64, 15, FlagKey::Pvp, Some(&p)));
    }

    #[test]
    fn global_region_fallback_and_commands() {
        let mut mgr = RegionManager::new();
        mgr.set_flag(
            "minecraft:overworld",
            "__global__",
            FlagKey::MobSpawning,
            Some(FlagValue::State(TriState::Deny)),
        )
        .unwrap();
        mgr.set_flag(
            "minecraft:overworld",
            "__global__",
            FlagKey::BlockedCmds,
            Some(FlagValue::StringList(vec!["home".to_string(), "tpa".to_string()])),
        )
        .unwrap();

        assert!(!query_allowed(&mgr, "minecraft:overworld", 500, 64, 500, FlagKey::MobSpawning, None));
        let p = actor("u1", "bob", None, false);
        assert!(!query_command_allowed(&mgr, "minecraft:overworld", 500, 64, 500, "home", &p));
        assert!(query_command_allowed(&mgr, "minecraft:overworld", 500, 64, 500, "msg", &p));
    }

    #[test]
    fn entry_exit_greeting_and_farewell_transitions() {
        let mut mgr = RegionManager::new();
        let vip = RegionShape::cuboid(BlockCoord::new(0, 0, 0), BlockCoord::new(10, 100, 10));
        mgr.define("minecraft:overworld", "vip", vip).unwrap();
        mgr.set_flag("minecraft:overworld", "vip", FlagKey::Entry, Some(FlagValue::State(TriState::Deny))).unwrap();
        mgr.set_flag("minecraft:overworld", "vip", FlagKey::EntryDenyMessage, Some(FlagValue::StringVal("VIP only!".to_string()))).unwrap();
        mgr.set_flag("minecraft:overworld", "vip", FlagKey::Greeting, Some(FlagValue::StringVal("Welcome!".to_string()))).unwrap();
        mgr.set_flag("minecraft:overworld", "vip", FlagKey::Farewell, Some(FlagValue::StringVal("Goodbye!".to_string()))).unwrap();
        mgr.add_member("minecraft:overworld", "vip", "alice").unwrap();

        let bob = actor("u1", "bob", None, false);
        let alice = actor("u2", "alice", None, false);

        let t_deny = evaluate_move_transition(&mgr, "minecraft:overworld", BlockCoord::new(15, 64, 5), BlockCoord::new(5, 64, 5), &bob);
        assert!(!t_deny.allowed);
        assert_eq!(t_deny.deny_message.as_deref(), Some("VIP only!"));

        let t_enter = evaluate_move_transition(&mgr, "minecraft:overworld", BlockCoord::new(15, 64, 5), BlockCoord::new(5, 64, 5), &alice);
        assert!(t_enter.allowed);
        assert_eq!(t_enter.greetings, vec!["Welcome!"]);

        let t_leave = evaluate_move_transition(&mgr, "minecraft:overworld", BlockCoord::new(5, 64, 5), BlockCoord::new(15, 64, 5), &alice);
        assert!(t_leave.allowed);
        assert_eq!(t_leave.farewells, vec!["Goodbye!"]);
    }
}
