#![deny(unsafe_code)]
//! `regions` — Independent Rust/WASM region protection plugin for BeichenMC
//! with WorldGuard-compatible `/rg` commands, flags, spatial chunk indexing,
//! and parent-child inheritance.

use std::collections::HashMap;
use std::sync::LazyLock;

use beichen_plugin_bindings::Guest;
use beichen_plugin_bindings::bindings;
use beichen_plugin_bindings::bindings::beichenmc::plugin::commands::{CommandSender, SenderKind};
use beichen_plugin_bindings::bindings::beichenmc::plugin::events::{
    self, EntityRef, Event, EventKind, InteractAction,
};
use beichen_plugin_bindings::bindings::beichenmc::plugin::types::{
    ChatTarget, Location, Priority, Vec3,
};
use beichen_plugin_bindings::bindings::beichenmc::plugin::{
    entity, inventory, log, player, server, storage, world,
};
use beichen_plugin_fmt::minimessage_to_json;
use parking_lot::Mutex;
use regions_core::eval::{
    evaluate_move_transition, is_block_spread_allowed, is_fluid_flow_allowed, is_piston_allowed,
    query_allowed, query_command_allowed, resolve_flag_in_chain, same_region_set,
};
use regions_core::format::{PREFIX, escape_mm, format_help, format_region_info};
use regions_core::index::RegionManager;
use regions_core::model::{
    ActorContext, BlockCoord, FlagKey, FlagKind, FlagValue, GLOBAL_REGION_ID, RegionShape,
    TeleportLocation, TriState,
};
use regions_core::storage::{RegionsConfig, deserialize_regions, serialize_regions};

const CONFIG_FILE: &str = "config.yml";
const REGIONS_FILE: &str = "regions.yml";
const WAND_PDC_KEY: &str = "beichen_regions_wand";
const COMMANDS: &[&str] = &["rg", "region"];

#[derive(Default, Clone)]
struct Selection {
    world: Option<String>,
    pos1: Option<BlockCoord>,
    pos2: Option<BlockCoord>,
}

struct Runtime {
    config: RegionsConfig,
    manager: RegionManager,
    selections: HashMap<String, Selection>,
    last_block: HashMap<String, (String, BlockCoord)>,
    player_worlds: HashMap<String, String>,
    dirty: bool,
}

impl Runtime {
    fn new() -> Self {
        Self {
            config: RegionsConfig::default(),
            manager: RegionManager::new(),
            selections: HashMap::new(),
            last_block: HashMap::new(),
            player_worlds: HashMap::new(),
            dirty: false,
        }
    }

    fn load_from_storage(&mut self) {
        if let Some(raw) = storage::read_config(CONFIG_FILE) {
            match RegionsConfig::from_yaml(&raw) {
                Ok(cfg) => self.config = cfg,
                Err(e) => log::log(log::Level::Warn, &format!("regions: {e}; using defaults")),
            }
        } else if let Ok(yaml) = self.config.to_yaml() {
            let _ = storage::write_file(CONFIG_FILE, yaml.as_bytes());
        }

        if let Some(bytes) = storage::read_file(REGIONS_FILE) {
            if let Ok(raw) = std::str::from_utf8(&bytes) {
                match deserialize_regions(raw) {
                    Ok(mgr) => self.manager = mgr,
                    Err(e) => log::log(log::Level::Warn, &format!("regions: {e}")),
                }
            }
        }
        self.dirty = false;
        self.sync_listeners();
    }

    fn save_regions(&mut self) {
        match serialize_regions(&self.manager) {
            Ok(yaml) => {
                if let Err(e) = storage::write_file(REGIONS_FILE, yaml.as_bytes()) {
                    log::log(log::Level::Error, &format!("regions: save failed: {e}"));
                } else {
                    self.dirty = false;
                }
            }
            Err(e) => log::log(log::Level::Error, &format!("regions: serialize failed: {e}")),
        }
    }

    /// Dynamically mute high-frequency listeners whenever no region uses their flags.
    fn sync_listeners(&self) {
        let s = self.manager.feature_summary();
        events::set_listening(EventKind::PlayerMove, s.has_move_flags);
        events::set_listening(EventKind::PlayerTeleport, s.has_move_flags);
        events::set_listening(EventKind::CreatureSpawn, s.has_mob_spawn_deny);
        events::set_listening(EventKind::PlayerCommandPreprocess, s.has_command_flags);
        events::set_listening(EventKind::Explode, s.has_explosion_flags);
        events::set_listening(EventKind::DropItem, s.has_item_flags);
        events::set_listening(EventKind::PickupItem, s.has_item_flags);
    }

    fn world_of(&mut self, player_id: &str) -> Option<String> {
        if let Some(w) = self.player_worlds.get(player_id) {
            return Some(w.clone());
        }
        if let Some(w) = player::world_of(player_id) {
            self.player_worlds.insert(player_id.to_string(), w.clone());
            return Some(w);
        }
        None
    }
}

static RUNTIME: LazyLock<Mutex<Option<Runtime>>> = LazyLock::new(|| Mutex::new(None));

struct RegionsPlugin;

fn send_mm(target: ChatTarget, mm: &str) {
    server::send_chat(&target, &minimessage_to_json(mm));
}

fn reply_mm(sender: &CommandSender, mm: &str) {
    match sender.kind {
        SenderKind::Console => send_mm(ChatTarget::Console, mm),
        SenderKind::Player => {
            if let Some(ref pid) = sender.player {
                send_mm(ChatTarget::Player(pid.clone()), mm);
            }
        }
    }
}

fn has_perm_player(player_id: &str, node: &str) -> bool {
    player::has_permission(player_id, node)
        || player::has_permission(player_id, "worldguard.*")
        || player::has_permission(player_id, "regions.*")
}

fn has_perm_sender(sender: &CommandSender, node: &str) -> bool {
    match sender.kind {
        SenderKind::Console => true,
        SenderKind::Player => sender
            .player
            .as_deref()
            .is_some_and(|p| has_perm_player(p, node)),
    }
}

fn has_bypass(player_id: &str, world_id: &str) -> bool {
    let short_world = world_id
        .strip_prefix("minecraft:")
        .unwrap_or(world_id);
    player::has_permission(player_id, "regions.bypass")
        || player::has_permission(player_id, "worldguard.region.bypass.*")
        || player::has_permission(player_id, &format!("worldguard.region.bypass.{short_world}"))
        || player::has_permission(player_id, &format!("worldguard.region.bypass.{world_id}"))
}

fn actor_for(player_id: &str, world_id: &str) -> ActorContext {
    let name = server::get_player_info(player_id)
        .map(|i| i.name)
        .unwrap_or_default();
    let primary_group = player::primary_group(player_id);
    let bypass = has_bypass(player_id, world_id);
    ActorContext {
        uuid: player_id.to_string(),
        name,
        primary_group,
        bypass,
    }
}

fn is_container_block(state: &str) -> bool {
    let base = state.split('[').next().unwrap_or(state);
    let id = base.strip_prefix("minecraft:").unwrap_or(base);
    matches!(
        id,
        "chest"
            | "trapped_chest"
            | "barrel"
            | "hopper"
            | "dispenser"
            | "dropper"
            | "furnace"
            | "blast_furnace"
            | "smoker"
            | "brewing_stand"
            | "crafter"
            | "chiseled_bookshelf"
    ) || id.ends_with("shulker_box")
}

fn is_usable_block(state: &str) -> bool {
    let base = state.split('[').next().unwrap_or(state);
    let id = base.strip_prefix("minecraft:").unwrap_or(base);
    matches!(
        id,
        "lever"
            | "crafting_table"
            | "enchanting_table"
            | "anvil"
            | "chipped_anvil"
            | "damaged_anvil"
            | "grindstone"
            | "smithing_table"
            | "stonecutter"
            | "loom"
            | "cartography_table"
            | "beacon"
            | "bell"
            | "note_block"
            | "repeater"
            | "comparator"
            | "lectern"
            | "ender_chest"
    ) || id.ends_with("_door")
        || id.ends_with("_trapdoor")
        || id.ends_with("_fence_gate")
        || id.ends_with("_button")
        || id.ends_with("_pressure_plate")
        || id.ends_with("_bed")
}

fn is_wand_stack(stack: &[u8]) -> bool {
    if stack.is_empty() {
        return false;
    }
    inventory::get_item_pdc(stack, WAND_PDC_KEY).as_deref() == Some("1")
}

impl Guest for RegionsPlugin {
    fn on_enable() {
        let mut rt = Runtime::new();

        // Register all event handlers during on_enable; unused ones are muted in sync_listeners.
        events::register(EventKind::BlockBreak, Priority::Low, true);
        events::register(EventKind::BlockPlace, Priority::Low, true);
        events::register(EventKind::PlayerInteract, Priority::Low, true);
        events::register(EventKind::EntityDamage, Priority::Low, true);
        events::register(EventKind::CreatureSpawn, Priority::Low, true);
        events::register(EventKind::Explode, Priority::Low, true);
        events::register(EventKind::DropItem, Priority::Low, true);
        events::register(EventKind::PickupItem, Priority::Low, true);
        events::register(EventKind::PlayerMove, Priority::Low, true);
        events::register(EventKind::PlayerTeleport, Priority::Low, true);
        events::register(EventKind::PlayerCommandPreprocess, Priority::Low, true);
        events::register(EventKind::PlayerJoin, Priority::Monitor, false);
        events::register(EventKind::PlayerQuit, Priority::Monitor, false);
        events::register(EventKind::DimensionChange, Priority::Monitor, false);

        rt.load_from_storage();
        *RUNTIME.lock() = Some(rt);
        log::log(log::Level::Info, "beichen-regions enabled.");
    }

    fn on_disable() {
        let mut guard = RUNTIME.lock();
        if let Some(rt) = guard.as_mut() {
            if rt.dirty {
                rt.save_regions();
            }
        }
        *guard = None;
    }

    fn on_event(_handler: u32, mut event: Event) -> Event {
        let mut guard = RUNTIME.lock();
        let Some(rt) = guard.as_mut() else {
            return event;
        };

        match &mut event {
            Event::PlayerJoin(ev) => {
                if let Some(w) = player::world_of(&ev.player) {
                    rt.player_worlds.insert(ev.player.clone(), w);
                }
            }
            Event::PlayerQuit(ev) => {
                rt.player_worlds.remove(&ev.player);
                rt.last_block.remove(&ev.player);
                rt.selections.remove(&ev.player);
            }
            Event::DimensionChange(ev) => {
                rt.player_worlds.insert(ev.player.clone(), ev.to.clone());
                rt.last_block.remove(&ev.player);
            }
            Event::BlockBreak(ev) => {
                if let Some(w) = rt.world_of(&ev.player) {
                    let act = actor_for(&ev.player, &w);
                    if !query_allowed(
                        &rt.manager,
                        &w,
                        ev.pos.x,
                        ev.pos.y,
                        ev.pos.z,
                        FlagKey::BlockBreak,
                        Some(&act),
                    ) {
                        ev.cancelled = true;
                        send_mm(ChatTarget::Player(ev.player.clone()), &rt.config.default_deny_message);
                    }
                }
            }
            Event::BlockPlace(ev) => {
                if let Some(w) = rt.world_of(&ev.player) {
                    let act = actor_for(&ev.player, &w);
                    let flag = if ev.state.starts_with("minecraft:fire")
                        || ev.state.starts_with("minecraft:soul_fire")
                    {
                        FlagKey::Lighter
                    } else {
                        FlagKey::BlockPlace
                    };
                    if !query_allowed(
                        &rt.manager,
                        &w,
                        ev.pos.x,
                        ev.pos.y,
                        ev.pos.z,
                        flag,
                        Some(&act),
                    ) {
                        ev.cancelled = true;
                        send_mm(ChatTarget::Player(ev.player.clone()), &rt.config.default_deny_message);
                    }
                }
            }
            Event::PlayerInteract(ev) => {
                let held_is_wand = ev.item.as_deref().is_some_and(is_wand_stack);
                if held_is_wand
                    && has_perm_player(&ev.player, "worldguard.region.wand")
                    && let Some(pos) = ev.pos
                {
                    if let Some(w) = rt.world_of(&ev.player) {
                        let coord = BlockCoord::new(pos.x, pos.y, pos.z);
                        let sel = rt.selections.entry(ev.player.clone()).or_default();
                        if sel.world.as_deref() != Some(w.as_str()) {
                            sel.world = Some(w);
                            sel.pos1 = None;
                            sel.pos2 = None;
                        }
                        match ev.action {
                            InteractAction::LeftClickBlock => {
                                sel.pos1 = Some(coord);
                                ev.cancelled = true;
                                send_mm(
                                    ChatTarget::Player(ev.player.clone()),
                                    &format!(
                                        "{PREFIX}<green>Position 1 set to</green> <white>({}, {}, {})</white>",
                                        coord.x, coord.y, coord.z
                                    ),
                                );
                                return event;
                            }
                            InteractAction::RightClickBlock => {
                                sel.pos2 = Some(coord);
                                ev.cancelled = true;
                                send_mm(
                                    ChatTarget::Player(ev.player.clone()),
                                    &format!(
                                        "{PREFIX}<green>Position 2 set to</green> <white>({}, {}, {})</white>",
                                        coord.x, coord.y, coord.z
                                    ),
                                );
                                return event;
                            }
                            _ => {}
                        }
                    }
                }

                if let Some(pos) = ev.pos {
                    if let Some(w) = rt.world_of(&ev.player) {
                        let act = actor_for(&ev.player, &w);
                        let item_id = ev
                            .item
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .and_then(inventory::item_name);

                        let flag = if matches!(
                            item_id.as_deref(),
                            Some("minecraft:flint_and_steel") | Some("minecraft:fire_charge")
                        ) && ev.action == InteractAction::RightClickBlock
                        {
                            FlagKey::Lighter
                        } else if item_id.as_deref() == Some("minecraft:lava_bucket")
                            && ev.action == InteractAction::RightClickBlock
                        {
                            FlagKey::LavaFire
                        } else {
                            let state = world::get_block(&w, pos);
                            if is_container_block(&state) {
                                FlagKey::ChestAccess
                            } else if is_usable_block(&state) {
                                FlagKey::Use
                            } else {
                                FlagKey::Interact
                            }
                        };

                        if !query_allowed(
                            &rt.manager,
                            &w,
                            pos.x,
                            pos.y,
                            pos.z,
                            flag,
                            Some(&act),
                        ) {
                            ev.cancelled = true;
                            send_mm(
                                ChatTarget::Player(ev.player.clone()),
                                &rt.config.default_deny_message,
                            );
                        }
                    }
                }
            }
            Event::EntityDamage(ev) => {
                if let EntityRef::Player(ref victim_id) = ev.victim {
                    if let Some(loc) = player::position(victim_id) {
                        let (bx, by, bz) = (
                            loc.pos.x.floor() as i32,
                            loc.pos.y.floor() as i32,
                            loc.pos.z.floor() as i32,
                        );
                        // 1. Invincible flag
                        if query_allowed(&rt.manager, &loc.world, bx, by, bz, FlagKey::Invincible, None)
                        {
                            ev.cancelled = true;
                            return event;
                        }
                        // 2. Fall damage
                        if ev.cause.contains("fall")
                            && !query_allowed(
                                &rt.manager,
                                &loc.world,
                                bx,
                                by,
                                bz,
                                FlagKey::FallDamage,
                                None,
                            )
                        {
                            ev.cancelled = true;
                            return event;
                        }
                        // 3. PvP vs Mob damage
                        match &ev.damager {
                            Some(EntityRef::Player(attacker_id)) => {
                                let attacker_act = actor_for(attacker_id, &loc.world);
                                if !query_allowed(
                                    &rt.manager,
                                    &loc.world,
                                    bx,
                                    by,
                                    bz,
                                    FlagKey::Pvp,
                                    Some(&attacker_act),
                                ) {
                                    ev.cancelled = true;
                                }
                            }
                            Some(EntityRef::Entity(_)) => {
                                if !query_allowed(
                                    &rt.manager,
                                    &loc.world,
                                    bx,
                                    by,
                                    bz,
                                    FlagKey::MobDamage,
                                    None,
                                ) {
                                    ev.cancelled = true;
                                }
                            }
                            None => {}
                        }
                    }
                }
            }
            Event::CreatureSpawn(ev) => {
                let (bx, by, bz) = (
                    ev.pos.x.floor() as i32,
                    ev.pos.y.floor() as i32,
                    ev.pos.z.floor() as i32,
                );
                if !query_allowed(
                    &rt.manager,
                    &ev.world,
                    bx,
                    by,
                    bz,
                    FlagKey::MobSpawning,
                    None,
                ) {
                    ev.cancelled = true;
                }
            }
            Event::Explode(ev) => {
                let (world_id, flag) = match ev.source.and_then(entity::get_entity_info) {
                    Some(info) => {
                        let f = if info.kind.contains("creeper") {
                            FlagKey::CreeperExplosion
                        } else {
                            FlagKey::Tnt
                        };
                        (info.world, f)
                    }
                    None => ("minecraft:overworld".to_string(), FlagKey::Tnt),
                };

                let before = ev.blocks.len();
                ev.blocks.retain(|pos| {
                    query_allowed(&rt.manager, &world_id, pos.x, pos.y, pos.z, flag, None)
                });
                if before > 0 && ev.blocks.is_empty() {
                    ev.cancelled = true;
                }
            }
            Event::DropItem(ev) => {
                if let Some(loc) = player::position(&ev.player) {
                    let act = actor_for(&ev.player, &loc.world);
                    if !query_allowed(
                        &rt.manager,
                        &loc.world,
                        loc.pos.x.floor() as i32,
                        loc.pos.y.floor() as i32,
                        loc.pos.z.floor() as i32,
                        FlagKey::ItemDrop,
                        Some(&act),
                    ) {
                        ev.cancelled = true;
                    }
                }
            }
            Event::PickupItem(ev) => {
                if let Some(loc) = player::position(&ev.player) {
                    let act = actor_for(&ev.player, &loc.world);
                    if !query_allowed(
                        &rt.manager,
                        &loc.world,
                        loc.pos.x.floor() as i32,
                        loc.pos.y.floor() as i32,
                        loc.pos.z.floor() as i32,
                        FlagKey::ItemPickup,
                        Some(&act),
                    ) {
                        ev.cancelled = true;
                    }
                }
            }
            Event::PlayerMove(ev) => {
                let Some(w) = rt.world_of(&ev.player) else {
                    return event;
                };
                let to_block = BlockCoord::new(
                    ev.to.x.floor() as i32,
                    ev.to.y.floor() as i32,
                    ev.to.z.floor() as i32,
                );
                if let Some((prev_w, prev_b)) = rt.last_block.get(&ev.player) {
                    if *prev_w == w && *prev_b == to_block {
                        return event;
                    }
                    let from_b = *prev_b;
                    // Performance gate: skip host `has_permission` calls when the player
                    // did not cross any region boundary (O(1) chunk-indexed lookup).
                    if *prev_w == w && same_region_set(&rt.manager, &w, from_b, to_block) {
                        rt.last_block.insert(ev.player.clone(), (w, to_block));
                        return event;
                    }
                    let act = actor_for(&ev.player, &w);
                    let tr = evaluate_move_transition(&rt.manager, &w, from_b, to_block, &act);
                    if !tr.allowed {
                        ev.cancelled = true;
                        let msg = tr
                            .deny_message
                            .as_deref()
                            .unwrap_or(&rt.config.default_entry_deny_message);
                        send_mm(ChatTarget::Player(ev.player.clone()), msg);
                        return event;
                    }
                    for f in tr.farewells {
                        send_mm(ChatTarget::Player(ev.player.clone()), &f);
                    }
                    for g in tr.greetings {
                        send_mm(ChatTarget::Player(ev.player.clone()), &g);
                    }
                }
                rt.last_block.insert(ev.player.clone(), (w, to_block));
            }
            Event::PlayerTeleport(ev) => {
                if let Some(loc) = player::position(&ev.player) {
                    let from_b = BlockCoord::new(
                        loc.pos.x.floor() as i32,
                        loc.pos.y.floor() as i32,
                        loc.pos.z.floor() as i32,
                    );
                    let to_b = BlockCoord::new(
                        ev.to.x.floor() as i32,
                        ev.to.y.floor() as i32,
                        ev.to.z.floor() as i32,
                    );
                    let act = actor_for(&ev.player, &loc.world);
                    let tr = evaluate_move_transition(&rt.manager, &loc.world, from_b, to_b, &act);
                    if !tr.allowed {
                        ev.cancelled = true;
                        let msg = tr
                            .deny_message
                            .as_deref()
                            .unwrap_or(&rt.config.default_entry_deny_message);
                        send_mm(ChatTarget::Player(ev.player.clone()), msg);
                    } else {
                        for f in tr.farewells {
                            send_mm(ChatTarget::Player(ev.player.clone()), &f);
                        }
                        for g in tr.greetings {
                            send_mm(ChatTarget::Player(ev.player.clone()), &g);
                        }
                        rt.last_block.insert(ev.player.clone(), (loc.world, to_b));
                    }
                }
            }
            Event::PlayerCommandPreprocess(ev) => {
                if let Some(ref pid) = ev.player {
                    if let Some(loc) = player::position(pid) {
                        let act = actor_for(pid, &loc.world);
                        if !query_command_allowed(
                            &rt.manager,
                            &loc.world,
                            loc.pos.x.floor() as i32,
                            loc.pos.y.floor() as i32,
                            loc.pos.z.floor() as i32,
                            &ev.name,
                            &act,
                        ) {
                            ev.cancelled = true;
                            send_mm(
                                ChatTarget::Player(pid.clone()),
                                &rt.config.default_cmd_deny_message,
                            );
                        }
                    }
                }
            }
            _ => {}
        }

        event
    }

    fn on_command(sender: CommandSender, label: String, args: Vec<String>) -> bool {
        let norm = label.to_ascii_lowercase();
        if !COMMANDS.contains(&norm.as_str()) {
            return false;
        }
        handle_command(&sender, &args);
        true
    }

    fn on_tab_complete(sender: CommandSender, label: String, args: Vec<String>) -> Vec<String> {
        let norm = label.to_ascii_lowercase();
        if !COMMANDS.contains(&norm.as_str()) {
            return Vec::new();
        }
        let subcommands = [
            ("wand", "worldguard.region.wand"),
            ("pos1", "worldguard.region.wand"),
            ("pos2", "worldguard.region.wand"),
            ("define", "worldguard.region.define"),
            ("redefine", "worldguard.region.redefine"),
            ("remove", "worldguard.region.remove"),
            ("info", "worldguard.region.info"),
            ("list", "worldguard.region.list"),
            ("flag", "worldguard.region.flag"),
            ("priority", "worldguard.region.setpriority"),
            ("setparent", "worldguard.region.setparent"),
            ("addowner", "worldguard.region.addowner"),
            ("removeowner", "worldguard.region.removeowner"),
            ("addmember", "worldguard.region.addmember"),
            ("removemember", "worldguard.region.removemember"),
            ("teleport", "worldguard.region.teleport"),
            ("reload", "worldguard.reload"),
            ("help", "worldguard.region.info"),
        ];

        if args.len() <= 1 {
            let pref = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            return subcommands
                .into_iter()
                .filter(|(name, perm)| name.starts_with(&pref) && has_perm_sender(&sender, perm))
                .map(|(name, _)| name.to_string())
                .collect();
        }

        let sub = args[0].to_ascii_lowercase();
        let cur = args.last().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        let guard = RUNTIME.lock();
        let Some(rt) = guard.as_ref() else {
            return Vec::new();
        };

        let world_id = sender
            .player
            .as_deref()
            .and_then(player::world_of)
            .unwrap_or_else(|| "minecraft:overworld".to_string());

        if args.len() == 2
            && matches!(
                sub.as_str(),
                "redefine"
                    | "remove"
                    | "info"
                    | "flag"
                    | "priority"
                    | "setparent"
                    | "addowner"
                    | "removeowner"
                    | "addmember"
                    | "removemember"
                    | "teleport"
                    | "tp"
            )
        {
            let mut ids: Vec<String> = rt
                .manager
                .list_world(&world_id)
                .into_iter()
                .map(|r| r.id.clone())
                .collect();
            if !ids.iter().any(|id| id == GLOBAL_REGION_ID) && sub == "flag" {
                ids.push(GLOBAL_REGION_ID.to_string());
            }
            return ids.into_iter().filter(|id| id.starts_with(&cur)).collect();
        }

        if sub == "flag" && args.len() == 3 {
            return FlagKey::ALL
                .iter()
                .map(|k| k.canonical_name().to_string())
                .filter(|k| k.starts_with(&cur))
                .collect();
        }

        if sub == "flag" && args.len() == 4 {
            if let Some(fk) = FlagKey::parse(&args[2]) {
                if fk.kind() == FlagKind::State {
                    return ["allow", "deny", "none"]
                        .into_iter()
                        .filter(|v| v.starts_with(&cur))
                        .map(str::to_string)
                        .collect();
                } else if fk.kind() == FlagKind::Location {
                    return ["here", "none"]
                        .into_iter()
                        .filter(|v| v.starts_with(&cur))
                        .map(str::to_string)
                        .collect();
                }
            }
        }

        Vec::new()
    }

    fn on_task(_task: u32) {}
}

fn require_player(sender: &CommandSender) -> Option<String> {
    if sender.kind != SenderKind::Player {
        reply_mm(sender, &format!("{PREFIX}<red>This command must be run by a player.</red>"));
        return None;
    }
    sender.player.clone()
}

fn handle_command(sender: &CommandSender, args: &[String]) {
    if args.is_empty() || args[0].eq_ignore_ascii_case("help") {
        for line in format_help() {
            reply_mm(sender, &line);
        }
        return;
    }

    let mut guard = RUNTIME.lock();
    let Some(rt) = guard.as_mut() else {
        return;
    };

    let sub = args[0].to_ascii_lowercase();
    match sub.as_str() {
        "wand" => {
            if !has_perm_sender(sender, "worldguard.region.wand") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            let Some(pid) = require_player(sender) else { return };
            if let Some(stack) = inventory::make_item(&rt.config.wand_item, 1) {
                let stack = inventory::set_item_name(
                    &stack,
                    &minimessage_to_json("<gold>Region Selection Wand</gold>"),
                );
                let stack = inventory::set_item_lore(
                    &stack,
                    &[
                        minimessage_to_json("<gray>Left-click: set Position 1</gray>"),
                        minimessage_to_json("<gray>Right-click: set Position 2</gray>"),
                    ],
                );
                let stack = inventory::set_item_pdc(&stack, WAND_PDC_KEY, "1");
                inventory::add_item(&pid, &stack);
                reply_mm(sender, &format!("{PREFIX}<green>Selection wand added to your inventory.</green>"));
            } else {
                reply_mm(sender, &format!("{PREFIX}<red>Invalid wand item configured: {}</red>", escape_mm(&rt.config.wand_item)));
            }
        }
        "pos1" | "pos2" => {
            if !has_perm_sender(sender, "worldguard.region.wand") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            let Some(pid) = require_player(sender) else { return };
            let Some(loc) = player::position(&pid) else { return };
            let coord = if args.len() >= 4 {
                match (
                    args[1].parse::<i32>(),
                    args[2].parse::<i32>(),
                    args[3].parse::<i32>(),
                ) {
                    (Ok(x), Ok(y), Ok(z)) => BlockCoord::new(x, y, z),
                    _ => {
                        reply_mm(
                            sender,
                            &format!("{PREFIX}<red>Usage: /rg {sub} [x y z]</red>"),
                        );
                        return;
                    }
                }
            } else {
                BlockCoord::new(
                    loc.pos.x.floor() as i32,
                    loc.pos.y.floor() as i32,
                    loc.pos.z.floor() as i32,
                )
            };
            let sel = rt.selections.entry(pid).or_default();
            if sel.world.as_deref() != Some(loc.world.as_str()) {
                sel.world = Some(loc.world);
                sel.pos1 = None;
                sel.pos2 = None;
            }
            if sub == "pos1" {
                sel.pos1 = Some(coord);
                reply_mm(sender, &format!("{PREFIX}<green>Position 1 set to</green> <white>({}, {}, {})</white>", coord.x, coord.y, coord.z));
            } else {
                sel.pos2 = Some(coord);
                reply_mm(sender, &format!("{PREFIX}<green>Position 2 set to</green> <white>({}, {}, {})</white>", coord.x, coord.y, coord.z));
            }
        }
        "define" | "create" => {
            if !has_perm_sender(sender, "worldguard.region.define") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            let Some(pid) = require_player(sender) else { return };
            let Some(id) = args.get(1) else {
                reply_mm(sender, &format!("{PREFIX}<red>Usage: /rg define <id></red>"));
                return;
            };
            let Some(sel) = rt.selections.get(&pid) else {
                reply_mm(sender, &format!("{PREFIX}<red>Make a selection first with /rg wand or /rg pos1 & /rg pos2.</red>"));
                return;
            };
            let (Some(w), Some(p1), Some(p2)) = (&sel.world, sel.pos1, sel.pos2) else {
                reply_mm(sender, &format!("{PREFIX}<red>Both Position 1 and Position 2 must be set.</red>"));
                return;
            };
            let shape = RegionShape::cuboid(p1, p2);
            match rt.manager.define(w, id, shape) {
                Ok(()) => {
                    rt.dirty = true;
                    rt.save_regions();
                    rt.sync_listeners();
                    reply_mm(sender, &format!("{PREFIX}<green>Region <white>{}</white> created.</green>", escape_mm(id)));
                }
                Err(e) => reply_mm(sender, &format!("{PREFIX}<red>{}</red>", escape_mm(&e))),
            }
        }
        "redefine" => {
            if !has_perm_sender(sender, "worldguard.region.redefine") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            let Some(pid) = require_player(sender) else { return };
            let Some(id) = args.get(1) else {
                reply_mm(sender, &format!("{PREFIX}<red>Usage: /rg redefine <id></red>"));
                return;
            };
            let Some(sel) = rt.selections.get(&pid) else {
                reply_mm(sender, &format!("{PREFIX}<red>Make a selection first.</red>"));
                return;
            };
            let (Some(w), Some(p1), Some(p2)) = (&sel.world, sel.pos1, sel.pos2) else {
                reply_mm(sender, &format!("{PREFIX}<red>Both Position 1 and Position 2 must be set.</red>"));
                return;
            };
            match rt.manager.redefine(w, id, RegionShape::cuboid(p1, p2)) {
                Ok(()) => {
                    rt.dirty = true;
                    rt.save_regions();
                    reply_mm(sender, &format!("{PREFIX}<green>Region <white>{}</white> redefined.</green>", escape_mm(id)));
                }
                Err(e) => reply_mm(sender, &format!("{PREFIX}<red>{}</red>", escape_mm(&e))),
            }
        }
        "remove" | "delete" => {
            if !has_perm_sender(sender, "worldguard.region.remove") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            let Some(id) = args.get(1) else {
                reply_mm(sender, &format!("{PREFIX}<red>Usage: /rg remove <id> [world]</red>"));
                return;
            };
            let world_id = args
                .get(2)
                .cloned()
                .or_else(|| sender.player.as_deref().and_then(player::world_of))
                .unwrap_or_else(|| "minecraft:overworld".to_string());
            match rt.manager.remove(&world_id, id) {
                Ok(_) => {
                    rt.dirty = true;
                    rt.save_regions();
                    rt.sync_listeners();
                    reply_mm(sender, &format!("{PREFIX}<green>Region <white>{}</white> removed.</green>", escape_mm(id)));
                }
                Err(e) => reply_mm(sender, &format!("{PREFIX}<red>{}</red>", escape_mm(&e))),
            }
        }
        "info" => {
            if !has_perm_sender(sender, "worldguard.region.info") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            if let Some(id) = args.get(1) {
                let world_id = args
                    .get(2)
                    .cloned()
                    .or_else(|| sender.player.as_deref().and_then(player::world_of))
                    .unwrap_or_else(|| "minecraft:overworld".to_string());
                if let Some(r) = rt.manager.get(&world_id, id) {
                    for line in format_region_info(r) {
                        reply_mm(sender, &line);
                    }
                } else {
                    reply_mm(sender, &format!("{PREFIX}<red>Region '{}' not found in {}.</red>", escape_mm(id), escape_mm(&world_id)));
                }
            } else {
                let Some(pid) = require_player(sender) else { return };
                let Some(loc) = player::position(&pid) else { return };
                let regs = rt.manager.regions_at(
                    &loc.world,
                    loc.pos.x.floor() as i32,
                    loc.pos.y.floor() as i32,
                    loc.pos.z.floor() as i32,
                );
                if regs.is_empty() {
                    reply_mm(sender, &format!("{PREFIX}<gray>No regions at your current position.</gray>"));
                } else {
                    for r in regs {
                        for line in format_region_info(r) {
                            reply_mm(sender, &line);
                        }
                    }
                }
            }
        }
        "list" => {
            if !has_perm_sender(sender, "worldguard.region.list") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            let world_id = args
                .get(1)
                .cloned()
                .or_else(|| sender.player.as_deref().and_then(player::world_of))
                .unwrap_or_else(|| "minecraft:overworld".to_string());
            let regs = rt.manager.list_world(&world_id);
            if regs.is_empty() {
                reply_mm(sender, &format!("{PREFIX}<gray>No regions defined in {}.</gray>", escape_mm(&world_id)));
            } else {
                let list: Vec<String> = regs
                    .iter()
                    .map(|r| format!("<white>{}</white><gray>(p={})</gray>", escape_mm(&r.id), r.priority))
                    .collect();
                reply_mm(
                    sender,
                    &format!(
                        "{PREFIX}<gold>Regions in {} ({}):</gold> {}",
                        escape_mm(&world_id),
                        regs.len(),
                        list.join("<gray>, </gray>")
                    ),
                );
            }
        }
        "flag" => {
            if !has_perm_sender(sender, "worldguard.region.flag") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            if args.len() < 3 {
                reply_mm(sender, &format!("{PREFIX}<red>Usage: /rg flag <id> <flag> [value|none]</red>"));
                return;
            }
            let id = &args[1];
            let Some(fk) = FlagKey::parse(&args[2]) else {
                reply_mm(sender, &format!("{PREFIX}<red>Unknown flag '{}'.</red>", escape_mm(&args[2])));
                return;
            };
            let world_id = sender
                .player
                .as_deref()
                .and_then(player::world_of)
                .unwrap_or_else(|| "minecraft:overworld".to_string());

            let value: Option<FlagValue> = if args.len() == 3
                || (args.len() == 4 && args[3].eq_ignore_ascii_case("none"))
            {
                None
            } else {
                let rest = args[3..].join(" ");
                match fk.kind() {
                    FlagKind::State => match TriState::parse(&rest) {
                        Some(st) => Some(FlagValue::State(st)),
                        None => {
                            reply_mm(sender, &format!("{PREFIX}<red>Expected 'allow', 'deny', or 'none'.</red>"));
                            return;
                        }
                    },
                    FlagKind::String => Some(FlagValue::StringVal(rest)),
                    FlagKind::StringList => {
                        let list = rest
                            .split(',')
                            .map(|s| s.trim().trim_start_matches('/').to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        Some(FlagValue::StringList(list))
                    }
                    FlagKind::Location => {
                        if rest.eq_ignore_ascii_case("here") {
                            let Some(pid) = require_player(sender) else { return };
                            let Some(loc) = player::position(&pid) else { return };
                            Some(FlagValue::Location(TeleportLocation {
                                world: loc.world,
                                x: loc.pos.x,
                                y: loc.pos.y,
                                z: loc.pos.z,
                                yaw: loc.yaw,
                                pitch: loc.pitch,
                            }))
                        } else {
                            reply_mm(sender, &format!("{PREFIX}<red>Use '/rg flag <id> teleport here' or 'none'.</red>"));
                            return;
                        }
                    }
                }
            };

            match rt.manager.set_flag(&world_id, id, fk, value.clone()) {
                Ok(()) => {
                    rt.dirty = true;
                    rt.save_regions();
                    rt.sync_listeners();
                    match value {
                        Some(v) => reply_mm(
                            sender,
                            &format!(
                                "{PREFIX}<green>Set flag <yellow>{fk}</yellow> on <white>{}</white> to <white>{}</white>.</green>",
                                escape_mm(id),
                                escape_mm(&v.to_string())
                            ),
                        ),
                        None => reply_mm(
                            sender,
                            &format!(
                                "{PREFIX}<green>Cleared flag <yellow>{fk}</yellow> on <white>{}</white>.</green>",
                                escape_mm(id)
                            ),
                        ),
                    }
                }
                Err(e) => reply_mm(sender, &format!("{PREFIX}<red>{}</red>", escape_mm(&e))),
            }
        }
        "priority" | "setpriority" => {
            if !has_perm_sender(sender, "worldguard.region.setpriority") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            if args.len() < 3 {
                reply_mm(sender, &format!("{PREFIX}<red>Usage: /rg priority <id> <int></red>"));
                return;
            }
            let Ok(prio) = args[2].parse::<i32>() else {
                reply_mm(sender, &format!("{PREFIX}<red>Priority must be an integer.</red>"));
                return;
            };
            let world_id = sender
                .player
                .as_deref()
                .and_then(player::world_of)
                .unwrap_or_else(|| "minecraft:overworld".to_string());
            match rt.manager.set_priority(&world_id, &args[1], prio) {
                Ok(()) => {
                    rt.dirty = true;
                    rt.save_regions();
                    reply_mm(sender, &format!("{PREFIX}<green>Priority of <white>{}</white> set to <white>{prio}</white>.</green>", escape_mm(&args[1])));
                }
                Err(e) => reply_mm(sender, &format!("{PREFIX}<red>{}</red>", escape_mm(&e))),
            }
        }
        "setparent" => {
            if !has_perm_sender(sender, "worldguard.region.setparent") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            if args.len() < 3 {
                reply_mm(sender, &format!("{PREFIX}<red>Usage: /rg setparent <id> <parent|none></red>"));
                return;
            }
            let parent = if args[2].eq_ignore_ascii_case("none") {
                None
            } else {
                Some(args[2].as_str())
            };
            let world_id = sender
                .player
                .as_deref()
                .and_then(player::world_of)
                .unwrap_or_else(|| "minecraft:overworld".to_string());
            match rt.manager.set_parent(&world_id, &args[1], parent) {
                Ok(()) => {
                    rt.dirty = true;
                    rt.save_regions();
                    rt.sync_listeners();
                    reply_mm(sender, &format!("{PREFIX}<green>Updated parent of <white>{}</white>.</green>", escape_mm(&args[1])));
                }
                Err(e) => reply_mm(sender, &format!("{PREFIX}<red>{}</red>", escape_mm(&e))),
            }
        }
        "addowner" | "removeowner" | "addmember" | "removemember" => {
            let perm = format!("worldguard.region.{sub}");
            if !has_perm_sender(sender, &perm) {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            if args.len() < 3 {
                reply_mm(sender, &format!("{PREFIX}<red>Usage: /rg {sub} <id> <player|g:group></red>"));
                return;
            }
            let world_id = sender
                .player
                .as_deref()
                .and_then(player::world_of)
                .unwrap_or_else(|| "minecraft:overworld".to_string());
            // Resolve player name to UUID if not a g:<group> entry and player is known.
            let target_entry = if args[2].starts_with("g:") || args[2].starts_with("G:") {
                args[2].clone()
            } else if let Some(info) = server::get_player_info(&args[2]) {
                info.uuid
            } else if let Some((uuid, _)) = player::offline_player(&args[2]) {
                uuid
            } else {
                args[2].clone()
            };

            let res = match sub.as_str() {
                "addowner" => rt.manager.add_owner(&world_id, &args[1], &target_entry),
                "removeowner" => rt.manager.remove_owner(&world_id, &args[1], &target_entry),
                "addmember" => rt.manager.add_member(&world_id, &args[1], &target_entry),
                _ => rt.manager.remove_member(&world_id, &args[1], &target_entry),
            };
            match res {
                Ok(_) => {
                    rt.dirty = true;
                    rt.save_regions();
                    reply_mm(
                        sender,
                        &format!(
                            "{PREFIX}<green>Updated membership for <white>{}</white> on <white>{}</white>.</green>",
                            escape_mm(&args[2]),
                            escape_mm(&args[1])
                        ),
                    );
                }
                Err(e) => reply_mm(sender, &format!("{PREFIX}<red>{}</red>", escape_mm(&e))),
            }
        }
        "teleport" | "tp" => {
            if !has_perm_sender(sender, "worldguard.region.teleport") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            let Some(pid) = require_player(sender) else { return };
            let Some(id) = args.get(1) else {
                reply_mm(sender, &format!("{PREFIX}<red>Usage: /rg teleport <id></red>"));
                return;
            };
            let world_id = player::world_of(&pid).unwrap_or_else(|| "minecraft:overworld".to_string());
            let Some(region) = rt.manager.get(&world_id, id) else {
                reply_mm(sender, &format!("{PREFIX}<red>Region '{}' not found.</red>", escape_mm(id)));
                return;
            };
            if let Some(loc) = resolve_flag_in_chain(&rt.manager, &world_id, region, FlagKey::Teleport)
                .and_then(FlagValue::as_location)
            {
                player::teleport_in(
                    &pid,
                    &Location {
                        world: loc.world.clone(),
                        pos: Vec3 {
                            x: loc.x,
                            y: loc.y,
                            z: loc.z,
                        },
                        yaw: loc.yaw,
                        pitch: loc.pitch,
                    },
                );
                reply_mm(sender, &format!("{PREFIX}<green>Teleported to region <white>{}</white>.</green>", escape_mm(id)));
            } else if let Some((cx, cy, cz)) = region.shape.center() {
                player::teleport_in(
                    &pid,
                    &Location {
                        world: region.world.clone(),
                        pos: Vec3 { x: cx, y: cy, z: cz },
                        yaw: 0.0,
                        pitch: 0.0,
                    },
                );
                reply_mm(sender, &format!("{PREFIX}<green>Teleported to center of <white>{}</white>.</green>", escape_mm(id)));
            } else {
                reply_mm(sender, &format!("{PREFIX}<red>Region '{}' has no teleport location.</red>", escape_mm(id)));
            }
        }
        "reload" => {
            if !has_perm_sender(sender, "worldguard.reload") {
                reply_mm(sender, &format!("{PREFIX}<red>No permission.</red>"));
                return;
            }
            rt.load_from_storage();
            reply_mm(sender, &format!("{PREFIX}<green>Reloaded config.yml and regions.yml.</green>"));
        }
        _ => {
            reply_mm(sender, &format!("{PREFIX}<red>Unknown subcommand. Use /rg help.</red>"));
        }
    }
}

bindings::export!(RegionsPlugin with_types_in bindings);

#[allow(unsafe_code)]
mod block_physics {
    wit_bindgen::generate!({
        world: "block-physics-extension",
        pub_export_macro: true,
        export_macro_name: "export_block_physics",
        inline: r#"
            package beichenmc:block-physics@0.1.0;

            interface block-physics {
                record block-pos {
                    x: s32,
                    y: s32,
                    z: s32,
                }

                on-block-piston: func(
                    %world: string,
                    piston: block-pos,
                    direction: u8,
                    extending: bool,
                    moved-from: list<block-pos>,
                    moved-to: list<block-pos>,
                    destroyed: list<block-pos>,
                ) -> bool;

                on-block-from-to: func(
                    %world: string,
                    from-pos: block-pos,
                    to-pos: block-pos,
                    fluid: string,
                ) -> bool;

                on-block-spread: func(
                    %world: string,
                    source: block-pos,
                    target: block-pos,
                    block: string,
                ) -> bool;
            }

            world block-physics-extension {
                export block-physics;
            }
        "#,
    });

    pub use exports::beichenmc::block_physics::block_physics::{
        BlockPos, Guest as BlockPhysicsGuest,
    };
}

impl block_physics::BlockPhysicsGuest for RegionsPlugin {
    fn on_block_piston(
        world: String,
        piston: block_physics::BlockPos,
        _direction: u8,
        _extending: bool,
        moved_from: Vec<block_physics::BlockPos>,
        moved_to: Vec<block_physics::BlockPos>,
        destroyed: Vec<block_physics::BlockPos>,
    ) -> bool {
        let guard = RUNTIME.lock();
        let Some(rt) = guard.as_ref() else {
            return false;
        };
        let to_bc = |p: block_physics::BlockPos| BlockCoord::new(p.x, p.y, p.z);
        let mf: Vec<BlockCoord> = moved_from.into_iter().map(to_bc).collect();
        let mt: Vec<BlockCoord> = moved_to.into_iter().map(to_bc).collect();
        let ds: Vec<BlockCoord> = destroyed.into_iter().map(to_bc).collect();
        !is_piston_allowed(&rt.manager, &world, to_bc(piston), &mf, &mt, &ds)
    }

    fn on_block_from_to(
        world: String,
        from_pos: block_physics::BlockPos,
        to_pos: block_physics::BlockPos,
        fluid: String,
    ) -> bool {
        let guard = RUNTIME.lock();
        let Some(rt) = guard.as_ref() else {
            return false;
        };
        !is_fluid_flow_allowed(
            &rt.manager,
            &world,
            BlockCoord::new(from_pos.x, from_pos.y, from_pos.z),
            BlockCoord::new(to_pos.x, to_pos.y, to_pos.z),
            &fluid,
        )
    }

    fn on_block_spread(
        world: String,
        source: block_physics::BlockPos,
        target: block_physics::BlockPos,
        block: String,
    ) -> bool {
        let guard = RUNTIME.lock();
        let Some(rt) = guard.as_ref() else {
            return false;
        };
        !is_block_spread_allowed(
            &rt.manager,
            &world,
            BlockCoord::new(source.x, source.y, source.z),
            BlockCoord::new(target.x, target.y, target.z),
            &block,
        )
    }
}

#[allow(unsafe_code)]
const _: () = {
    block_physics::export_block_physics!(RegionsPlugin with_types_in block_physics);
};
