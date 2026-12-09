#!/usr/bin/env python3
"""Generate compact run-length encoded block class tables for Sweep's anticheat.

Supports both:
  1. Mojang server data-generator reports (`blocks.json`:
     `{"minecraft:name": {"properties": {...}, "states": [{"id": N, "properties": {...}}]}}`).
  2. PrismarineJS `minecraft-data` `blocks.json` (list of
     `{"name": ..., "minStateId": ..., "maxStateId": ..., "states": [...]}`).

Usage:
  python3 scripts/gen_block_classes.py \\
      --out src/anticheat/blocks.rs \\
      774=/path/to/1.21.11/reports/blocks.json
"""

from __future__ import annotations

import argparse
import itertools
import json
import sys
from pathlib import Path

# Bitflags matching `BlockClass` in `src/anticheat/world.rs`.
AIR = 0
SOLID = 1 << 0
WATER = 1 << 1
BUBBLE_COLUMN = 1 << 2
LAVA = 1 << 3
CLIMBABLE = 1 << 4
SLIME = 1 << 5
HONEY = 1 << 6
BED = 1 << 7
ICE = 1 << 8
COBWEB = 1 << 9
POWDER_SNOW = 1 << 10
SOUL_SAND = 1 << 11
SWEET_BERRY = 1 << 12
SHORT = 1 << 13
TALL = 1 << 14
UNKNOWN = 1 << 15

CLIMBABLE_BLOCKS = {
    "ladder",
    "vine",
    "twisting_vines",
    "twisting_vines_plant",
    "weeping_vines",
    "weeping_vines_plant",
    "cave_vines",
    "cave_vines_plant",
    "scaffolding",
}

WATER_PLANTS = {
    "kelp",
    "kelp_plant",
    "seagrass",
    "tall_seagrass",
}

ICE_BLOCKS = {
    "ice",
    "packed_ice",
    "blue_ice",
    "frosted_ice",
}

AIR_EXACT = {
    "air",
    "cave_air",
    "void_air",
    "structure_void",
    "light",
    "fire",
    "soul_fire",
    "nether_portal",
    "end_portal",
    "end_gateway",
    "torch",
    "wall_torch",
    "soul_torch",
    "soul_wall_torch",
    "redstone_torch",
    "redstone_wall_torch",
    "copper_torch",
    "copper_wall_torch",
    "lever",
    "redstone_wire",
    "tripwire",
    "tripwire_hook",
    "rail",
    "powered_rail",
    "detector_rail",
    "activator_rail",
    "wheat",
    "carrots",
    "potatoes",
    "beetroots",
    "nether_wart",
    "torchflower_crop",
    "pitcher_crop",
    "melon_stem",
    "pumpkin_stem",
    "attached_melon_stem",
    "attached_pumpkin_stem",
    "sugar_cane",
    "mangrove_propagule",
    "bamboo_sapling",
    "dandelion",
    "poppy",
    "blue_orchid",
    "allium",
    "azure_bluet",
    "red_tulip",
    "orange_tulip",
    "white_tulip",
    "pink_tulip",
    "oxeye_daisy",
    "cornflower",
    "lily_of_the_valley",
    "wither_rose",
    "torchflower",
    "closed_eyeblossom",
    "open_eyeblossom",
    "cactus_flower",
    "sunflower",
    "lilac",
    "rose_bush",
    "peony",
    "pitcher_plant",
    "grass",
    "short_grass",
    "tall_grass",
    "fern",
    "large_fern",
    "short_dry_grass",
    "tall_dry_grass",
    "bush",
    "red_shrub",
    "firefly_bush",
    "dead_bush",
    "pink_petals",
    "wildflowers",
    "leaf_litter",
    "brown_mushroom",
    "red_mushroom",
    "crimson_fungus",
    "warped_fungus",
    "crimson_roots",
    "warped_roots",
    "nether_sprouts",
    "hanging_roots",
    "spore_blossom",
    "glow_lichen",
    "sculk_vein",
    "resin_clump",
    "pale_hanging_moss",
    "small_dripleaf",
    "big_dripleaf_stem",
    "frogspawn",
    "brain_coral",
    "bubble_coral",
    "fire_coral",
    "horn_coral",
    "tube_coral",
    "dead_brain_coral",
    "dead_bubble_coral",
    "dead_fire_coral",
    "dead_horn_coral",
    "dead_tube_coral",
}

AIR_SUFFIXES = (
    "_sign",
    "_wall_sign",
    "_hanging_sign",
    "_wall_hanging_sign",
    "_banner",
    "_wall_banner",
    "_button",
    "_pressure_plate",
    "_sapling",
    "_coral_fan",
    "_coral_wall_fan",
)

SHORT_EXACT = {
    "daylight_detector",
    "enchanting_table",
    "end_portal_frame",
    "farmland",
    "dirt_path",
    "mud",
    "stonecutter",
    "sculk_sensor",
    "calibrated_sculk_sensor",
    "sculk_shrieker",
    "campfire",
    "soul_campfire",
    "repeater",
    "comparator",
    "lily_pad",
    "bell",
    "brewing_stand",
    "conduit",
    "heavy_core",
    "dragon_egg",
    "turtle_egg",
    "sniffer_egg",
    "sea_pickle",
    "cocoa",
    "dried_ghast",
    "lectern",
    "big_dripleaf",
    "piston_head",
    "hopper",
    "cauldron",
    "water_cauldron",
    "lava_cauldron",
    "powder_snow_cauldron",
    "composter",
    "anvil",
    "chipped_anvil",
    "damaged_anvil",
    "grindstone",
    "pointed_dripstone",
    "sulfur_spike",
    "azalea",
    "flowering_azalea",
    "cactus",
    "bamboo",
    "chorus_plant",
    "chorus_flower",
    "cake",
    "candle_cake",
    "candle",
    "flower_pot",
    "lantern",
    "soul_lantern",
    "chest",
    "trapped_chest",
    "ender_chest",
    "amethyst_cluster",
    "copper_golem_statue",
    # Full-height but thin or partial collision shapes (never a full cube: `phase` skips them).
    "iron_bars",
    "glass_pane",
    "chain",
    "end_rod",
    "lightning_rod",
    "decorated_pot",
    "pitcher_crop",
}

SHORT_SUFFIXES = (
    "_stairs",
    "_carpet",
    "_trapdoor",
    "_candle_cake",
    "_candle",
    "_head",
    "_skull",
    "_lantern",
    "_chest",
    "_amethyst_bud",
    "_copper_golem_statue",
    "_door",
    "_pane",
    "_bars",
    "_chain",
    "_lightning_rod",
    "_shelf",
)


def classify_state(raw_name: str, props: dict[str, str]) -> int:
    name = raw_name.removeprefix("minecraft:")
    cls = _classify_base(name, props)
    if props.get("waterlogged") == "true":
        cls |= WATER
    return cls


def _classify_base(name: str, props: dict[str, str]) -> int:
    if name == "water" or name in WATER_PLANTS:
        return WATER
    if name == "bubble_column":
        return WATER | BUBBLE_COLUMN
    if name == "lava":
        return LAVA
    if name == "cobweb":
        return COBWEB
    if name == "powder_snow":
        return POWDER_SNOW
    if name == "sweet_berry_bush":
        return SWEET_BERRY
    if name == "slime_block":
        return SLIME
    if name == "honey_block":
        return HONEY
    if name == "soul_sand":
        return SOUL_SAND
    if name in ICE_BLOCKS:
        return ICE
    if name in CLIMBABLE_BLOCKS:
        return CLIMBABLE
    if name.endswith("_bed") or name == "shelf_mushroom":
        return BED | SHORT

    # Fence gates: closed = TALL (1.5 high), open = AIR (no collision).
    if name.endswith("_fence_gate"):
        return AIR if props.get("open") == "true" else TALL

    # Fences and walls are 1.5 blocks tall.
    if name.endswith("_fence") or name.endswith("_wall"):
        return TALL

    # Non-collision blocks (air, plants, torches, signs, rails, buttons, plates, ...).
    if name in AIR_EXACT or name.endswith(AIR_SUFFIXES):
        return AIR

    # Snow layers: 1 layer has empty collision; layers 2..=8 have height < 1.0.
    if name == "snow":
        return AIR if props.get("layers") == "1" else SHORT

    # Big dripleaf: full tilt drops its collision box.
    if name == "big_dripleaf":
        return AIR if props.get("tilt") == "full" else SHORT

    # Slabs: bottom slabs are 0.5 high (SHORT); top and double slabs are full-top SOLID.
    if name.endswith("_slab"):
        return SHORT if props.get("type") == "bottom" else SOLID

    # Other solid blocks whose collision shape is not a full cube (lower than a block, or thin).
    if (
        name in SHORT_EXACT
        or name.startswith("potted_")
        or name.endswith(SHORT_SUFFIXES)
    ):
        return SHORT

    return SOLID


def load_states(path: Path) -> list[int]:
    """Load block state -> class bitmask array from Mojang or PrismarineJS JSON."""
    with path.open("r", encoding="utf-8") as f:
        raw = json.load(f)

    state_map: dict[int, int] = {}

    if isinstance(raw, dict):
        # Mojang data-generator report format.
        for block_name, entry in raw.items():
            for st in entry["states"]:
                sid = int(st["id"])
                props = {str(k): str(v) for k, v in st.get("properties", {}).items()}
                state_map[sid] = classify_state(block_name, props)
    elif isinstance(raw, list):
        # PrismarineJS minecraft-data blocks.json format.
        for entry in raw:
            block_name = entry["name"]
            min_id = int(entry["minStateId"])
            max_id = int(entry["maxStateId"])
            prop_defs = entry.get("states", [])
            if not prop_defs:
                state_map[min_id] = classify_state(block_name, {})
                continue
            prop_names: list[str] = []
            prop_values: list[list[str]] = []
            for pdef in prop_defs:
                prop_names.append(pdef["name"])
                vals = pdef.get("values")
                if vals:
                    prop_values.append([str(v) for v in vals])
                elif pdef.get("type") == "bool":
                    prop_values.append(["true", "false"])
                else:
                    num = int(pdef["num_values"])
                    prop_values.append([str(i) for i in range(num)])
            count = 0
            for idx, combo in enumerate(itertools.product(*prop_values)):
                sid = min_id + idx
                props = dict(zip(prop_names, combo))
                state_map[sid] = classify_state(block_name, props)
                count += 1
            expected = max_id - min_id + 1
            if count != expected:
                raise ValueError(
                    f"{block_name}: generated {count} states, expected {expected} "
                    f"({min_id}..={max_id})"
                )
    else:
        raise ValueError(f"Unsupported JSON root type in {path}: {type(raw).__name__}")

    if not state_map:
        raise ValueError(f"No block states found in {path}")

    max_sid = max(state_map.keys())
    classes = [UNKNOWN] * (max_sid + 1)
    for sid, cls in state_map.items():
        classes[sid] = cls
    return classes


def rle_encode(classes: list[int]) -> list[tuple[int, int]]:
    runs: list[tuple[int, int]] = []
    prev = None
    for sid, cls in enumerate(classes):
        if cls != prev:
            runs.append((sid, cls))
            prev = cls
    return runs


def format_rust(tables: list[tuple[int, int, list[tuple[int, int]]]]) -> str:
    lines: list[str] = [
        "// @generated by scripts/gen_block_classes.py — do not edit by hand.",
        "//",
        "// To regenerate or add protocol versions, run:",
        "//   python3 scripts/gen_block_classes.py \\",
        "//       --out src/anticheat/blocks.rs \\",
        "//       764=blocks-1.20.2.json ... 775=blocks-26.1.json (minecraft-data or Mojang reports) \\",
        "//       [PROTO=/path/to/other_blocks.json ...]",
        "//",
        "// Both Mojang data-generator `reports/blocks.json` and PrismarineJS",
        "// `minecraft-data` `blocks.json` inputs are supported.",
        "",
        "use super::world::BlockClass;",
        "",
        "/// Run-length encoded mapping from global block state ID to `BlockClass`.",
        "#[derive(Debug, Clone, Copy)]",
        "pub struct BlockTable {",
        "    pub state_count: u32,",
        "    /// Sorted by `first_state_id`: each entry covers `[runs[i].0, runs[i+1].0)`.",
        "    pub runs: &'static [(u32, u16)],",
        "}",
        "",
        "impl BlockTable {",
        "    #[inline]",
        "    pub fn lookup(&self, state_id: u32) -> BlockClass {",
        "        if state_id >= self.state_count {",
        "            return BlockClass::UNKNOWN;",
        "        }",
        "        let idx = self.runs.partition_point(|&(start, _)| start <= state_id);",
        "        if idx == 0 {",
        "            BlockClass::UNKNOWN",
        "        } else {",
        "            BlockClass::from_bits(self.runs[idx - 1].1)",
        "        }",
        "    }",
        "}",
        "",
        "/// Returns the block state table for `protocol`, or `None` if unavailable.",
        "pub fn table_for_protocol(protocol: i32) -> Option<&'static BlockTable> {",
        "    match protocol {",
    ]

    # Versions whose tables are identical share one static table.
    canonical: dict[int, int] = {}
    unique: list[tuple[int, int, list[tuple[int, int]]]] = []
    for proto, state_count, runs in tables:
        for uproto, ucount, uruns in unique:
            if ucount == state_count and uruns == runs:
                canonical[proto] = uproto
                break
        else:
            canonical[proto] = proto
            unique.append((proto, state_count, runs))
    for proto, _, _ in tables:
        lines.append(f"        {proto} => Some(&TABLE_{canonical[proto]}),")
    lines.extend([
        "        _ => None,",
        "    }",
        "}",
        "",
    ])

    for proto, state_count, runs in unique:
        lines.append(f"static TABLE_{proto}: BlockTable = BlockTable {{")
        lines.append(f"    state_count: {state_count},")
        lines.append(f"    runs: RUNS_{proto},")
        lines.append("};")
        lines.append("")
        lines.append("#[rustfmt::skip]")
        lines.append(f"const RUNS_{proto}: &[(u32, u16)] = &[")
        per_line = 12
        for i in range(0, len(runs), per_line):
            chunk = runs[i : i + per_line]
            items = ",".join(f"({sid},{cls})" for sid, cls in chunk)
            lines.append(f"{items},")
        lines.append("];")
        lines.append("")

    return "\n".join(lines)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--out",
        type=Path,
        default=Path("src/anticheat/blocks.rs"),
        help="Output Rust source file",
    )
    parser.add_argument(
        "inputs",
        nargs="+",
        metavar="PROTO=PATH",
        help="Protocol number and path to blocks.json (e.g. 774=/path/to/blocks.json)",
    )
    args = parser.parse_args(argv)

    tables: list[tuple[int, int, list[tuple[int, int]]]] = []
    seen: set[int] = set()
    for spec in args.inputs:
        if "=" not in spec:
            parser.error(f"Expected PROTO=PATH, got {spec!r}")
        proto_str, path_str = spec.split("=", 1)
        proto = int(proto_str)
        if proto in seen:
            parser.error(f"Duplicate protocol {proto}")
        seen.add(proto)
        classes = load_states(Path(path_str))
        runs = rle_encode(classes)
        tables.append((proto, len(classes), runs))
        print(
            f"protocol {proto}: {len(classes)} states -> {len(runs)} RLE runs",
            file=sys.stderr,
        )

    tables.sort(key=lambda t: t[0])
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(format_rust(tables), encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
