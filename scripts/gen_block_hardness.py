#!/usr/bin/env python3
"""Generate compact run-length encoded block hardness tables for Sweep's anticheat.

Reads PrismarineJS `minecraft-data` `blocks-*.json` (and matching `items-*.json`
when present to check whether golden tools can harvest a block) or Mojang server
jar extracts (`{"format": "mojang-jar", "blocks": [...], "tags": {...}}`), and
produces `src/anticheat/hardness.rs` with a shared profile table and deduplicated
per-protocol RLE state-ID tables.

Usage:
  python3 scripts/gen_block_hardness.py \\
      --out src/anticheat/hardness.rs \\
      764=/path/to/blocks-1.20.2.json ... 777=/path/to/blocks-26.3-jar.json
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

# ToolCategory enum discriminants matching `src/anticheat/hardness.rs`.
TOOL_NONE = 0
TOOL_GOLD = 1
TOOL_NETHERITE = 2
TOOL_SHEARS_5 = 3
TOOL_SHEARS_15 = 4
TOOL_SWORD_INSTANT = 5
TOOL_UNBREAKABLE = 6
TOOL_UNKNOWN = 7

TOOL_ENUM_NAMES = {
    TOOL_NONE: "ToolCategory::None",
    TOOL_GOLD: "ToolCategory::ToolGold",
    TOOL_NETHERITE: "ToolCategory::ToolNetherite",
    TOOL_SHEARS_5: "ToolCategory::Shears5",
    TOOL_SHEARS_15: "ToolCategory::Shears15",
    TOOL_SWORD_INSTANT: "ToolCategory::SwordInstant",
    TOOL_UNBREAKABLE: "ToolCategory::Unbreakable",
    TOOL_UNKNOWN: "ToolCategory::Unknown",
}

# Blocks instantly mined by swords across all supported versions (even in older
# minecraft-data dumps before `sword_instantly_mines` was emitted).
SWORD_INSTANT_BLOCKS = {
    "bamboo",
    "bamboo_sapling",
}


def load_items_for_blocks(blocks_path: Path) -> dict[str, str]:
    """Load sibling `items-<ver>.json` (in parent or same directory) if available."""
    stem = blocks_path.name
    if stem.startswith("blocks-") and stem.endswith(".json"):
        item_name = "items-" + stem[len("blocks-") :]
        for candidate in (blocks_path.parent / item_name, blocks_path.parent.parent / item_name):
            if candidate.is_file():
                with candidate.open("r", encoding="utf-8") as f:
                    items = json.load(f)
                return {str(it["id"]): str(it["name"]) for it in items}
    return {}


def classify_block(entry: dict, items_by_id: dict[str, str]) -> tuple[int, int]:
    """Return `(hardness_centi, tool_category)` for a minecraft-data block entry."""
    name = str(entry["name"]).removeprefix("minecraft:")
    hardness = float(entry["hardness"])
    diggable = bool(entry.get("diggable", True))
    material = str(entry.get("material") or "default")
    harvest_tools = entry.get("harvestTools") or {}

    if hardness < 0.0:
        return (-100, TOOL_UNBREAKABLE)
    if hardness == 0.0 or not diggable:
        return (0, TOOL_NONE)

    h_centi = int(round(hardness * 100.0))

    if material == "sword_instantly_mines" or name in SWORD_INSTANT_BLOCKS:
        return (h_centi, TOOL_SWORD_INSTANT)
    if material == "coweb" or material.startswith("leaves"):
        return (h_centi, TOOL_SHEARS_15)
    if material == "wool" or "vine_or_glow_lichen" in material:
        return (h_centi, TOOL_SHEARS_5)
    if material == "default":
        return (h_centi, TOOL_NONE)

    # Tool-mineable blocks (pickaxe, axe, shovel, hoe, plant, incorrect_for_wooden_tool).
    if harvest_tools and items_by_id:
        tool_names = [items_by_id.get(str(k), "") for k in harvest_tools.keys()]
        has_gold = any(t.startswith("golden_") for t in tool_names)
        if not has_gold:
            return (h_centi, TOOL_NETHERITE)
    elif material == "incorrect_for_wooden_tool":
        # Fallback when items JSON is absent: gold tools share wooden harvest tier.
        return (h_centi, TOOL_NETHERITE)

    return (h_centi, TOOL_GOLD)


def classify_mojang_jar_block(entry: dict, tags: dict[str, set[str]]) -> tuple[int, int]:
    """Return `(hardness_centi, tool_category)` for a Mojang jar-extracted block entry."""
    name = str(entry["name"]).removeprefix("minecraft:")
    hardness = float(entry["destroyTime"])
    if hardness < 0.0:
        return (-100, TOOL_UNBREAKABLE)
    h_centi = int(round(hardness * 100.0))
    if h_centi == 0:
        return (0, TOOL_NONE)

    if name in tags.get("sword_instantly_mines", set()) or name in SWORD_INSTANT_BLOCKS:
        return (h_centi, TOOL_SWORD_INSTANT)
    if (
        name == "cobweb"
        or name in tags.get("shears_extreme_breaking_speed", set())
        or name in tags.get("leaves", set())
    ):
        return (h_centi, TOOL_SHEARS_15)
    if (
        name in tags.get("shears_major_breaking_speed", set())
        or name in tags.get("shears_minor_breaking_speed", set())
        or name in tags.get("wool", set())
        or name in ("vine", "glow_lichen")
    ):
        return (h_centi, TOOL_SHEARS_5)

    mineable = (
        name in tags.get("mineable/pickaxe", set())
        or name in tags.get("mineable/axe", set())
        or name in tags.get("mineable/shovel", set())
        or name in tags.get("mineable/hoe", set())
    )
    if mineable:
        req = bool(entry.get("requiresCorrectToolForDrops", False))
        needs_higher = (
            name in tags.get("needs_stone_tool", set())
            or name in tags.get("needs_iron_tool", set())
            or name in tags.get("needs_diamond_tool", set())
        )
        if req and needs_higher:
            return (h_centi, TOOL_NETHERITE)
        return (h_centi, TOOL_GOLD)
    if name in tags.get("sword_efficient", set()):
        return (h_centi, TOOL_GOLD)
    return (h_centi, TOOL_NONE)


def load_state_profiles(path: Path) -> list[tuple[int, int]]:
    with path.open("r", encoding="utf-8") as f:
        raw = json.load(f)

    unknown = (-32768, TOOL_UNKNOWN)
    if isinstance(raw, dict) and raw.get("format") == "mojang-jar":
        blocks = raw["blocks"]
        tags = {k: set(v) for k, v in raw.get("tags", {}).items()}
        max_sid = max(int(b["maxStateId"]) for b in blocks)
        profiles: list[tuple[int, int]] = [unknown] * (max_sid + 1)
        for entry in blocks:
            prof = classify_mojang_jar_block(entry, tags)
            min_id = int(entry["minStateId"])
            max_id = int(entry["maxStateId"])
            for sid in range(min_id, max_id + 1):
                profiles[sid] = prof
        return profiles

    if not isinstance(raw, list):
        raise ValueError(f"Expected minecraft-data blocks list or mojang-jar dict in {path}")

    items_by_id = load_items_for_blocks(path)
    max_sid = max(int(b["maxStateId"]) for b in raw)
    profiles = [unknown] * (max_sid + 1)

    for entry in raw:
        prof = classify_block(entry, items_by_id)
        min_id = int(entry["minStateId"])
        max_id = int(entry["maxStateId"])
        for sid in range(min_id, max_id + 1):
            profiles[sid] = prof
    return profiles


def rle_encode(indices: list[int]) -> list[tuple[int, int]]:
    runs: list[tuple[int, int]] = []
    prev = None
    for sid, idx in enumerate(indices):
        if idx != prev:
            runs.append((sid, idx))
            prev = idx
    return runs


def format_rust(
    profile_list: list[tuple[int, int]],
    tables: list[tuple[int, int, list[tuple[int, int]]]],
) -> str:
    lines: list[str] = [
        "// @generated by scripts/gen_block_hardness.py — do not edit by hand.",
        "//",
        "// To regenerate or add protocol versions, run:",
        "//   python3 scripts/gen_block_hardness.py \\",
        "//       --out src/anticheat/hardness.rs \\",
        "//       764=blocks-1.20.2.json ... 777=blocks-26.3-jar.json",
        "",
        "/// Tool category determining the fastest legitimate mining speed for a block.",
        "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]",
        "#[repr(u8)]",
        "pub enum ToolCategory {",
        "    /// No tool speeds up mining (bare hand, speed = 1.0; Efficiency does not apply).",
        "    None = 0,",
        "    /// Effective tool where gold (speed 12.0) can harvest or no harvest tool is required.",
        "    ToolGold = 1,",
        "    /// Effective tool where gold cannot harvest, so netherite (speed 9.0) is fastest.",
        "    ToolNetherite = 2,",
        "    /// Shears speed 5.0 (wool, vines, glow lichen).",
        "    Shears5 = 3,",
        "    /// Shears/sword speed 15.0 (cobweb, leaves).",
        "    Shears15 = 4,",
        "    /// Instantly mined by swords (bamboo, bamboo_sapling).",
        "    SwordInstant = 5,",
        "    /// Unbreakable in survival mode (bedrock, barrier, command blocks, etc.).",
        "    Unbreakable = 6,",
        "    /// State ID outside the known table.",
        "    Unknown = 7,",
        "}",
        "",
        "/// Compact block hardness and best-tool profile.",
        "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]",
        "pub struct BlockHardness {",
        "    /// Block hardness in hundredths (`150` = `1.5`, `5000` = `50.0`, `-100` = `-1.0` unbreakable).",
        "    /// `i16::MIN` indicates unknown.",
        "    pub hardness_centi: i16,",
        "    pub tool: ToolCategory,",
        "}",
        "",
        "impl BlockHardness {",
        "    pub const UNKNOWN: Self = Self {",
        "        hardness_centi: i16::MIN,",
        "        tool: ToolCategory::Unknown,",
        "    };",
        "",
        "    /// Hardness as floating-point value (`-1.0` for unbreakable blocks).",
        "    #[inline]",
        "    pub const fn hardness(self) -> f64 {",
        "        self.hardness_centi as f64 / 100.0",
        "    }",
        "",
        "    #[inline]",
        "    pub const fn is_unknown(self) -> bool {",
        "        matches!(self.tool, ToolCategory::Unknown)",
        "    }",
        "",
        "    #[inline]",
        "    pub const fn is_unbreakable(self) -> bool {",
        "        matches!(self.tool, ToolCategory::Unbreakable) || self.hardness_centi < 0 && !self.is_unknown()",
        "    }",
        "",
        "    #[inline]",
        "    pub const fn is_instant(self) -> bool {",
        "        (!self.is_unknown() && self.hardness_centi == 0)",
        "            || matches!(self.tool, ToolCategory::SwordInstant)",
        "    }",
        "}",
        "",
        "/// Sentinel profile index representing an unknown block state.",
        "pub const UNKNOWN_PROFILE: u8 = 0;",
        "",
        "/// Shared table of distinct `(hardness_centi, ToolCategory)` profiles.",
        "pub const PROFILES: &[BlockHardness] = &[",
    ]

    for h_centi, tool in profile_list:
        h_lit = "i16::MIN" if h_centi == -32768 else str(h_centi)
        lines.append(
            f"    BlockHardness {{ hardness_centi: {h_lit}, tool: {TOOL_ENUM_NAMES[tool]} }},"
        )
    lines.extend([
        "];",
        "",
        "/// Resolves a stored profile index into its [`BlockHardness`].",
        "#[inline]",
        "pub fn profile(idx: u8) -> BlockHardness {",
        "    PROFILES.get(usize::from(idx)).copied().unwrap_or(BlockHardness::UNKNOWN)",
        "}",
        "",
        "/// Run-length encoded mapping from global block state ID to profile index in [`PROFILES`].",
        "#[derive(Debug, Clone, Copy)]",
        "pub struct HardnessTable {",
        "    pub state_count: u32,",
        "    /// Sorted by `first_state_id`: each entry covers `[runs[i].0, runs[i+1].0)`.",
        "    pub runs: &'static [(u32, u8)],",
        "}",
        "",
        "impl HardnessTable {",
        "    #[inline]",
        "    pub fn lookup_index(&self, state_id: u32) -> u8 {",
        "        if state_id >= self.state_count {",
        "            return UNKNOWN_PROFILE;",
        "        }",
        "        let idx = self.runs.partition_point(|&(start, _)| start <= state_id);",
        "        if idx == 0 {",
        "            UNKNOWN_PROFILE",
        "        } else {",
        "            self.runs[idx - 1].1",
        "        }",
        "    }",
        "",
        "    #[inline]",
        "    pub fn lookup(&self, state_id: u32) -> BlockHardness {",
        "        profile(self.lookup_index(state_id))",
        "    }",
        "}",
        "",
        "/// Returns the block hardness table for `protocol`, or `None` if unavailable.",
        "pub fn table_for_protocol(protocol: i32) -> Option<&'static HardnessTable> {",
        "    match protocol {",
    ])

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
        lines.append(f"static TABLE_{proto}: HardnessTable = HardnessTable {{")
        lines.append(f"    state_count: {state_count},")
        lines.append(f"    runs: RUNS_{proto},")
        lines.append("};")
        lines.append("")
        lines.append("#[rustfmt::skip]")
        lines.append(f"const RUNS_{proto}: &[(u32, u8)] = &[")
        per_line = 12
        for i in range(0, len(runs), per_line):
            chunk = runs[i : i + per_line]
            items = ",".join(f"({sid},{idx})" for sid, idx in chunk)
            lines.append(f"{items},")
        lines.append("];")
        lines.append("")

    return "\n".join(lines)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--out",
        type=Path,
        default=Path("src/anticheat/hardness.rs"),
        help="Output Rust source file",
    )
    parser.add_argument(
        "inputs",
        nargs="+",
        metavar="PROTO=PATH",
        help="Protocol number and path to minecraft-data blocks.json",
    )
    args = parser.parse_args(argv)

    raw_per_proto: list[tuple[int, list[tuple[int, int]]]] = []
    seen: set[int] = set()
    for spec in args.inputs:
        if "=" not in spec:
            parser.error(f"Expected PROTO=PATH, got {spec!r}")
        proto_str, path_str = spec.split("=", 1)
        proto = int(proto_str)
        if proto in seen:
            parser.error(f"Duplicate protocol {proto}")
        seen.add(proto)
        raw_per_proto.append((proto, load_state_profiles(Path(path_str))))

    raw_per_proto.sort(key=lambda t: t[0])

    # Build shared deterministic profile table (index 0 is always UNKNOWN).
    unknown = (-32768, TOOL_UNKNOWN)
    profile_set = {p for _, arr in raw_per_proto for p in arr if p != unknown}
    profile_list = [unknown] + sorted(profile_set)
    if len(profile_list) > 256:
        raise ValueError(f"Too many distinct hardness profiles ({len(profile_list)} > 256)")
    profile_to_idx = {p: i for i, p in enumerate(profile_list)}

    tables: list[tuple[int, int, list[tuple[int, int]]]] = []
    for proto, arr in raw_per_proto:
        indices = [profile_to_idx[p] for p in arr]
        runs = rle_encode(indices)
        tables.append((proto, len(arr), runs))
        print(
            f"protocol {proto}: {len(arr)} states -> {len(runs)} RLE runs",
            file=sys.stderr,
        )

    print(f"total profiles: {len(profile_list)}", file=sys.stderr)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(format_rust(profile_list, tables), encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
