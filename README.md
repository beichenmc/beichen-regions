# beichen-regions

Independent Rust/WASM region protection plugin for BeichenMC with WorldGuard-compatible `/rg` (`/region`) commands, flags, spatial chunk indexing, and parent-child inheritance.

Target runtime: **BeichenMC `v0.3.0-mc26.4`** (`beichenmc:plugin@0.14.0` WIT / `wasm32-wasip2`).

## Features

- **Cuboid, 2D polygon (`min_y..=max_y`), and `__global__` regions** with priority ordering and parent-child flag/member inheritance (including cycle detection).
- **Spatial chunk-grid index** (`(world, chunk_x, chunk_z) -> Vec<RegionId>`) for O(regions-in-chunk) hot queries.
- **Dynamic listener muting** (`events.set-listening`) so `PlayerMove`, `CreatureSpawn`, `PlayerCommandPreprocess`, `Explode`, `DropItem`, and `PickupItem` incur zero overhead when unused.
- **Owners & members** by player UUID/name or permission group (`g:<group>`), plus bypass permissions (`worldguard.region.bypass.<world>`, `regions.bypass`).
- **26 core flags**: `build`, `block-break`, `block-place`, `interact`, `use`, `chest-access`, `pvp`, `invincible`, `fall-damage`, `mob-spawning`, `mob-damage`, `tnt`, `creeper-explosion`, `fire-spread`, `lighter`, `lava-fire`, `item-drop`, `item-pickup`, `entry`, `exit`, `greeting`, `farewell`, `entry-deny-message`, `blocked-cmds`, `allowed-cmds`, `teleport`.
- **Built-in selection wand** (`/rg wand`, `/rg pos1`, `/rg pos2`) plus full `/rg` management CLI and YAML persistence (`config.yml`, `regions.yml`).

## Commands & Permissions

| Command | Permission | Description |
|---|---|---|
| `/rg wand`, `/rg pos1`, `/rg pos2` | `worldguard.region.wand` | Selection wand and corner setters |
| `/rg define <id>` | `worldguard.region.define` | Define cuboid region from selection |
| `/rg redefine <id>` | `worldguard.region.redefine` | Update region bounds |
| `/rg remove <id>` | `worldguard.region.remove` | Remove a region |
| `/rg info [id]` | `worldguard.region.info` | Inspect region details |
| `/rg list [world]` | `worldguard.region.list` | List regions in a world |
| `/rg flag <id> <flag> [value]` | `worldguard.region.flag` | Set or clear a flag |
| `/rg priority <id> <int>` | `worldguard.region.setpriority` | Set region priority |
| `/rg setparent <id> <parent\|none>` | `worldguard.region.setparent` | Set or clear parent region |
| `/rg addowner\|removeowner <id> <target>` | `worldguard.region.addowner` / `removeowner` | Manage owners |
| `/rg addmember\|removemember <id> <target>` | `worldguard.region.addmember` / `removemember` | Manage members |
| `/rg teleport <id>` | `worldguard.region.teleport` | Teleport to region |
| `/rg reload` | `worldguard.reload` | Reload YAML files |

## Build & Test

```bash
rustup target add wasm32-wasip2
cargo build --release -p regions --target wasm32-wasip2
```

Output component: `target/wasm32-wasip2/release/regions.wasm` (deploy alongside `regions/plugin.toml` renamed to `regions.toml`).

### Host unit tests (`regions-core`)

```bash
cargo test --target x86_64-pc-windows-gnu -p regions-core
```

## Interoperability Notice

This is an independent Rust implementation built for BeichenMC. No upstream source code is copied or bundled. Not affiliated with or endorsed by WorldGuard or its authors.

## License

MIT License (see `LICENSE`).
