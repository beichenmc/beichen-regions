use crate::model::{Region, RegionShape};

pub const PREFIX: &str = "<dark_gray>[<gold>Regions</gold>]</dark_gray> ";

pub fn escape_mm(input: &str) -> String {
    input.replace('<', "\\<")
}

pub fn format_region_info(r: &Region) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "{PREFIX}<gold>Region <white>{}</white></gold> <gray>(world: {}, priority: {})</gray>",
        escape_mm(&r.id),
        escape_mm(&r.world),
        r.priority
    ));

    let shape_desc = match &r.shape {
        RegionShape::Global => "global (entire world)".to_string(),
        RegionShape::Cuboid {
            min_x,
            min_y,
            min_z,
            max_x,
            max_y,
            max_z,
        } => format!(
            "cuboid ({min_x}, {min_y}, {min_z}) -> ({max_x}, {max_y}, {max_z}) [{} blocks]",
            r.shape.volume_estimate()
        ),
        RegionShape::Polygon2D {
            points,
            min_y,
            max_y,
        } => format!(
            "polygon ({} vertices, y={min_y}..={max_y})",
            points.len()
        ),
    };
    lines.push(format!("<gray>Bounds:</gray> <white>{shape_desc}</white>"));

    if let Some(ref parent) = r.parent {
        lines.push(format!("<gray>Parent:</gray> <white>{}</white>", escape_mm(parent)));
    }

    let owners: Vec<String> = r
        .owners
        .players
        .iter()
        .cloned()
        .chain(r.owners.groups.iter().map(|g| format!("g:{g}")))
        .collect();
    let members: Vec<String> = r
        .members
        .players
        .iter()
        .cloned()
        .chain(r.members.groups.iter().map(|g| format!("g:{g}")))
        .collect();

    lines.push(format!(
        "<gray>Owners:</gray> <white>{}</white>",
        if owners.is_empty() {
            "(none)".to_string()
        } else {
            escape_mm(&owners.join(", "))
        }
    ));
    lines.push(format!(
        "<gray>Members:</gray> <white>{}</white>",
        if members.is_empty() {
            "(none)".to_string()
        } else {
            escape_mm(&members.join(", "))
        }
    ));

    if r.flags.is_empty() {
        lines.push("<gray>Flags:</gray> <white>(none)</white>".to_string());
    } else {
        let pairs: Vec<String> = r
            .flags
            .iter()
            .map(|(k, v)| format!("<yellow>{}</yellow>=<white>{}</white>", k, escape_mm(&v.to_string())))
            .collect();
        lines.push(format!("<gray>Flags:</gray> {}", pairs.join("<gray>, </gray>")));
    }
    lines
}

pub fn format_help() -> Vec<String> {
    vec![
        format!("{PREFIX}<gold>Commands:</gold>"),
        "<yellow>/rg wand</yellow> <gray>- Give region selection wand (L-click pos1, R-click pos2)</gray>".to_string(),
        "<yellow>/rg pos1 | pos2</yellow> <gray>- Set selection corners at your position</gray>".to_string(),
        "<yellow>/rg define <id></yellow> <gray>- Create a cuboid region from selection</gray>".to_string(),
        "<yellow>/rg redefine <id></yellow> <gray>- Update region bounds from selection</gray>".to_string(),
        "<yellow>/rg remove <id></yellow> <gray>- Delete a region</gray>".to_string(),
        "<yellow>/rg info [id]</yellow> <gray>- Show region info (current location if omitted)</gray>".to_string(),
        "<yellow>/rg list [world]</yellow> <gray>- List regions in a world</gray>".to_string(),
        "<yellow>/rg flag <id> <flag> [value]</yellow> <gray>- Set or clear a region flag</gray>".to_string(),
        "<yellow>/rg priority <id> <int></yellow> <gray>- Set region priority</gray>".to_string(),
        "<yellow>/rg setparent <id> <parent|none></yellow> <gray>- Set or clear parent region</gray>".to_string(),
        "<yellow>/rg addowner|removeowner <id> <player|g:group></yellow>".to_string(),
        "<yellow>/rg addmember|removemember <id> <player|g:group></yellow>".to_string(),
        "<yellow>/rg teleport <id></yellow> <gray>- Teleport to region teleport flag or center</gray>".to_string(),
        "<yellow>/rg reload</yellow> <gray>- Reload config.yml and regions.yml</gray>".to_string(),
    ]
}
