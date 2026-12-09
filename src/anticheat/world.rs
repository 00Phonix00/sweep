//! Lightweight per-player block/chunk tracking for the anti-cheat.
//!
//! Tracks loaded chunk columns around a player using compact block classes so
//! movement checks can inspect nearby fluids, climbables, slime/ice/soul sand,
//! short/tall collision shapes, and solid ground without per-block allocations.

use std::collections::HashMap;
use std::ops::{BitAnd, BitOr, BitOrAssign};

use super::blocks::{self, BlockTable};
use super::hardness::{self, BlockHardness, HardnessTable, ToolCategory, UNKNOWN_PROFILE};
use crate::protocol::Reader;
use crate::seamless::Dimension;
use crate::versions::p;

/// Player AABB half-width in blocks (0.6 wide).
pub const PLAYER_HALF_WIDTH: f64 = 0.3;
/// Player AABB height in blocks (1.8 tall).
pub const PLAYER_HEIGHT: f64 = 1.8;

/// Maximum chunk columns tracked per player (view distance 16).
pub const MAX_TRACKED_CHUNKS: usize = 1024;
/// Default view distance used when Login hasn't specified one.
pub const DEFAULT_VIEW_DISTANCE: i32 = 16;

const MAX_CHUNK_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
const MAX_HEIGHTMAPS: usize = 64;
const MAX_HEIGHTMAP_LONGS: usize = 1024;
const MAX_MULTI_BLOCK_RECORDS: usize = 4096;
const MAX_REGISTRY_ENTRIES: usize = 4096;
const MAX_NBT_DEPTH: usize = 64;
const MAX_QUERY_SPAN: i64 = 64;
const MAX_QUERY_COORD: f64 = 3.1e7;

/// Compact `u16` bitflag classification of a block state for movement checks.
///
/// `BlockClass::AIR` has no bits set (`0`). A waterlogged block combines its
/// collision class with `BlockClass::WATER` (e.g. `WATER | SHORT` for waterlogged
/// stairs). State IDs outside the known table map to `BlockClass::UNKNOWN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BlockClass(u16);

impl BlockClass {
    pub const AIR: Self = Self(0);
    pub const SOLID: Self = Self(1 << 0);
    pub const WATER: Self = Self(1 << 1);
    pub const BUBBLE_COLUMN: Self = Self(1 << 2);
    pub const LAVA: Self = Self(1 << 3);
    pub const CLIMBABLE: Self = Self(1 << 4);
    pub const SLIME: Self = Self(1 << 5);
    pub const HONEY: Self = Self(1 << 6);
    pub const BED: Self = Self(1 << 7);
    pub const ICE: Self = Self(1 << 8);
    pub const COBWEB: Self = Self(1 << 9);
    pub const POWDER_SNOW: Self = Self(1 << 10);
    pub const SOUL_SAND: Self = Self(1 << 11);
    pub const SWEET_BERRY: Self = Self(1 << 12);
    pub const SHORT: Self = Self(1 << 13);
    pub const TALL: Self = Self(1 << 14);
    pub const UNKNOWN: Self = Self(1 << 15);

    const SUPPORT_MASK: u16 = Self::SOLID.0
        | Self::SHORT.0
        | Self::TALL.0
        | Self::SLIME.0
        | Self::HONEY.0
        | Self::BED.0
        | Self::ICE.0
        | Self::SOUL_SAND.0;

    #[inline]
    pub const fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    #[inline]
    pub const fn bits(self) -> u16 {
        self.0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn is_air(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn is_unknown(self) -> bool {
        (self.0 & Self::UNKNOWN.0) != 0
    }

    #[inline]
    pub const fn is_solid_support(self) -> bool {
        (self.0 & Self::SUPPORT_MASK) != 0
    }

    /// Returns `true` for full-cube `SOLID` blocks (excluding partial `SHORT`/`TALL` and `UNKNOWN`).
    #[inline]
    pub const fn is_solid_full(self) -> bool {
        (self.0 & Self::SOLID.0) != 0
            && (self.0 & (Self::SHORT.0 | Self::TALL.0 | Self::UNKNOWN.0)) == 0
    }
}

impl BitOr for BlockClass {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for BlockClass {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for BlockClass {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

/// Union of block environment flags intersecting a queried AABB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EnvFlags {
    pub water: bool,
    pub lava: bool,
    pub bubble_column: bool,
    pub climbable: bool,
    pub slime: bool,
    pub honey: bool,
    pub bed: bool,
    pub ice: bool,
    pub cobweb: bool,
    pub powder_snow: bool,
    pub soul_sand: bool,
    pub sweet_berry: bool,
    pub solid: bool,
    pub short: bool,
    pub tall: bool,
    pub unknown: bool,
}

impl EnvFlags {
    /// Returns `true` if any movement-altering special block/fluid flag is set.
    #[inline]
    pub fn any_special(&self) -> bool {
        self.water
            || self.lava
            || self.bubble_column
            || self.climbable
            || self.slime
            || self.honey
            || self.bed
            || self.ice
            || self.cobweb
            || self.powder_snow
            || self.soul_sand
            || self.sweet_berry
    }

    #[inline]
    fn merge(&mut self, c: BlockClass) {
        let b = c.bits();
        if b == 0 {
            return;
        }
        if (b & BlockClass::SOLID.bits()) != 0 {
            self.solid = true;
        }
        if (b & BlockClass::WATER.bits()) != 0 {
            self.water = true;
        }
        if (b & BlockClass::BUBBLE_COLUMN.bits()) != 0 {
            self.bubble_column = true;
        }
        if (b & BlockClass::LAVA.bits()) != 0 {
            self.lava = true;
        }
        if (b & BlockClass::CLIMBABLE.bits()) != 0 {
            self.climbable = true;
        }
        if (b & BlockClass::SLIME.bits()) != 0 {
            self.slime = true;
        }
        if (b & BlockClass::HONEY.bits()) != 0 {
            self.honey = true;
        }
        if (b & BlockClass::BED.bits()) != 0 {
            self.bed = true;
        }
        if (b & BlockClass::ICE.bits()) != 0 {
            self.ice = true;
        }
        if (b & BlockClass::COBWEB.bits()) != 0 {
            self.cobweb = true;
        }
        if (b & BlockClass::POWDER_SNOW.bits()) != 0 {
            self.powder_snow = true;
        }
        if (b & BlockClass::SOUL_SAND.bits()) != 0 {
            self.soul_sand = true;
        }
        if (b & BlockClass::SWEET_BERRY.bits()) != 0 {
            self.sweet_berry = true;
        }
        if (b & BlockClass::SHORT.bits()) != 0 {
            self.short = true;
        }
        if (b & BlockClass::TALL.bits()) != 0 {
            self.tall = true;
        }
        if (b & BlockClass::UNKNOWN.bits()) != 0 {
            self.unknown = true;
        }
    }
}

/// Vertical bounds (`min_y` and `height`) of a Minecraft dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DimensionBounds {
    pub min_y: i32,
    pub height: i32,
}

impl DimensionBounds {
    pub const OVERWORLD: Self = Self {
        min_y: -64,
        height: 384,
    };
    pub const NETHER_OR_END: Self = Self {
        min_y: 0,
        height: 256,
    };

    pub fn default_for_name(name: &str) -> Self {
        match name {
            "minecraft:the_nether" | "minecraft:the_end" => Self::NETHER_OR_END,
            _ => Self::OVERWORLD,
        }
    }

    #[inline]
    pub fn section_count(self) -> usize {
        (self.height / 16).max(0) as usize
    }

    #[inline]
    pub fn max_y(self) -> i32 {
        self.min_y.saturating_add(self.height)
    }

    fn is_valid(min_y: i32, height: i32) -> bool {
        (-2048..=2048).contains(&min_y)
            && (16..=4096).contains(&height)
            && min_y % 16 == 0
            && height % 16 == 0
    }
}

impl Default for DimensionBounds {
    fn default() -> Self {
        Self::OVERWORLD
    }
}

/// Result of a full-solid voxel raycast through the tracked block world.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaycastHit {
    /// No full-solid (`BlockClass::is_solid_full`) block lies strictly between start and target.
    Clear,
    /// A full-solid block at `(x, y, z)` obstructs the ray strictly before target.
    Blocked(i32, i32, i32),
    /// World tracking unavailable, coordinates invalid, or an unloaded/`UNKNOWN` cell was crossed.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cell {
    class: BlockClass,
    hardness_idx: u8,
}

impl Cell {
    const UNKNOWN: Self = Self {
        class: BlockClass::UNKNOWN,
        hardness_idx: UNKNOWN_PROFILE,
    };
}

#[derive(Debug, Clone)]
enum Section {
    /// All 4096 blocks share a single `(BlockClass, hardness_idx)` cell (zero heap allocation).
    Uniform(Cell),
    /// Up to 16 distinct cells packed as 4-bit nibbles (2 KiB).
    Packed4 {
        palette: Vec<Cell>,
        data: Box<[u8; 2048]>,
    },
    /// Up to 256 distinct cells stored as 1 byte per block (4 KiB).
    Packed8 {
        palette: Vec<Cell>,
        data: Box<[u8; 4096]>,
    },
}

impl Section {
    #[inline]
    fn block_index(lx: usize, ly: usize, lz: usize) -> usize {
        (ly << 8) | (lz << 4) | lx
    }

    #[inline]
    fn get(&self, lx: usize, ly: usize, lz: usize) -> Cell {
        let idx = Self::block_index(lx, ly, lz);
        match self {
            Self::Uniform(c) => *c,
            Self::Packed4 { palette, data } => {
                let byte = data[idx >> 1];
                let pi = if (idx & 1) == 0 {
                    byte & 0x0F
                } else {
                    byte >> 4
                } as usize;
                palette.get(pi).copied().unwrap_or(Cell::UNKNOWN)
            }
            Self::Packed8 { palette, data } => palette
                .get(data[idx] as usize)
                .copied()
                .unwrap_or(Cell::UNKNOWN),
        }
    }

    fn set(&mut self, lx: usize, ly: usize, lz: usize, cell: Cell) {
        let idx = Self::block_index(lx, ly, lz);
        match self {
            Self::Uniform(old) => {
                if *old == cell {
                    return;
                }
                let old_val = *old;
                let mut data = Box::new([0u8; 2048]);
                write_nibble(&mut data, idx, 1);
                *self = Self::Packed4 {
                    palette: vec![old_val, cell],
                    data,
                };
            }
            Self::Packed4 { palette, data } => {
                if let Some(pi) = palette.iter().position(|&c| c == cell) {
                    write_nibble(data, idx, pi as u8);
                    return;
                }
                if palette.len() < 16 {
                    let pi = palette.len() as u8;
                    palette.push(cell);
                    write_nibble(data, idx, pi);
                    return;
                }
                // Promote to Packed8.
                let mut wide = Box::new([0u8; 4096]);
                for i in 0..2048 {
                    let b = data[i];
                    wide[i * 2] = b & 0x0F;
                    wide[i * 2 + 1] = b >> 4;
                }
                let pi = palette.len() as u8;
                palette.push(cell);
                wide[idx] = pi;
                let moved_palette = std::mem::take(palette);
                *self = Self::Packed8 {
                    palette: moved_palette,
                    data: wide,
                };
            }
            Self::Packed8 { palette, data } => {
                if let Some(pi) = palette.iter().position(|&c| c == cell) {
                    data[idx] = pi as u8;
                } else if palette.len() < 256 {
                    let pi = palette.len() as u8;
                    palette.push(cell);
                    data[idx] = pi;
                } else {
                    // Unreachable for valid Minecraft cells; fall back cleanly to UNKNOWN.
                    if let Some(ui) = palette.iter().position(|&c| c == Cell::UNKNOWN) {
                        data[idx] = ui as u8;
                    }
                }
            }
        }
    }
}

#[inline]
fn write_nibble(data: &mut [u8; 2048], idx: usize, val: u8) {
    let byte = &mut data[idx >> 1];
    if (idx & 1) == 0 {
        *byte = (*byte & 0xF0) | (val & 0x0F);
    } else {
        *byte = (*byte & 0x0F) | ((val & 0x0F) << 4);
    }
}

#[derive(Debug, Clone)]
struct ChunkColumn {
    sections: Vec<Section>,
}

/// Per-player lightweight block world tracker for the anti-cheat.
pub struct World {
    protocol: i32,
    table: Option<&'static BlockTable>,
    hardness_table: Option<&'static HardnessTable>,
    dimension_bounds: HashMap<Vec<u8>, DimensionBounds>,
    bounds: DimensionBounds,
    view_distance: i32,
    player_chunk: Option<(i32, i32)>,
    chunks: HashMap<(i32, i32), ChunkColumn>,
}

impl World {
    /// Creates a new tracker for `protocol`.
    ///
    /// If `protocol` has no generated block table, tracking is inactive and all
    /// queries report unknown (`None` / `EnvFlags::unknown = true`).
    pub fn new(protocol: i32) -> Self {
        Self::with_tables(
            protocol,
            blocks::table_for_protocol(protocol),
            hardness::table_for_protocol(protocol),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_table(protocol: i32, table: Option<&'static BlockTable>) -> Self {
        Self::with_tables(
            protocol,
            table,
            table.and_then(|_| hardness::table_for_protocol(protocol)),
        )
    }

    pub(crate) fn with_tables(
        protocol: i32,
        table: Option<&'static BlockTable>,
        hardness_table: Option<&'static HardnessTable>,
    ) -> Self {
        Self {
            protocol,
            table,
            hardness_table,
            dimension_bounds: HashMap::new(),
            bounds: DimensionBounds::OVERWORLD,
            view_distance: DEFAULT_VIEW_DISTANCE,
            player_chunk: None,
            chunks: HashMap::new(),
        }
    }

    /// Returns `true` when block state lookup tables are available for this protocol.
    #[inline]
    pub fn is_supported(&self) -> bool {
        self.table.is_some()
    }

    #[inline]
    pub fn protocol(&self) -> i32 {
        self.protocol
    }

    #[inline]
    pub fn bounds(&self) -> DimensionBounds {
        self.bounds
    }

    #[inline]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Drops all tracked chunks (e.g. when switching servers or disabling world tracking).
    pub fn clear(&mut self) {
        self.chunks.clear();
        self.player_chunk = None;
    }

    /// Resets chunks and cached dimension definitions when entering Configuration.
    pub fn on_config_start(&mut self) {
        self.chunks.clear();
        self.dimension_bounds.clear();
        self.bounds = DimensionBounds::OVERWORLD;
        self.player_chunk = None;
    }

    /// Extracts `minecraft:dimension_type` vertical bounds from a `cfg_cb_registry` packet.
    pub fn on_registry_data(&mut self, data: &[u8]) {
        if self.table.is_none() {
            return;
        }
        parse_dimension_bounds_into(self.protocol, data, &mut self.dimension_bounds);
    }

    /// Replaces cached dimension bounds (used after a seamless switch captures registries).
    pub fn extend_dimension_bounds(&mut self, extra: HashMap<Vec<u8>, DimensionBounds>) {
        self.dimension_bounds.extend(extra);
    }

    /// Resets tracked chunks and configures dimension vertical bounds on `play_cb_login`.
    pub fn on_login(&mut self, dimension: Option<&Dimension>, view_distance: Option<i32>) {
        self.chunks.clear();
        self.player_chunk = None;
        if let Some(vd) = view_distance
            && vd > 0
        {
            self.view_distance = vd.clamp(2, DEFAULT_VIEW_DISTANCE);
        }
        self.bounds = self.resolve_bounds(dimension);
    }

    /// Resets tracked chunks and updates dimension vertical bounds on `play_cb_respawn`.
    pub fn on_respawn(&mut self, dimension: Option<&Dimension>) {
        self.chunks.clear();
        self.player_chunk = None;
        self.bounds = self.resolve_bounds(dimension);
    }

    /// Updates the tracked chunk center from `play_cb_update_view_position`.
    pub fn on_view_position(&mut self, data: &[u8]) {
        if self.table.is_none() {
            return;
        }
        let mut r = Reader::new(data);
        if let (Ok(cx), Ok(cz)) = (r.varint(), r.varint()) {
            self.set_player_chunk(cx, cz);
        }
    }

    /// Updates the tracked player chunk from world coordinates (`x`, `z`).
    pub fn on_player_pos(&mut self, x: f64, z: f64) {
        if self.table.is_none() || !x.is_finite() || !z.is_finite() {
            return;
        }
        if x.abs() > MAX_QUERY_COORD || z.abs() > MAX_QUERY_COORD {
            return;
        }
        let cx = (x.floor() as i32).div_euclid(16);
        let cz = (z.floor() as i32).div_euclid(16);
        self.set_player_chunk(cx, cz);
    }

    fn set_player_chunk(&mut self, cx: i32, cz: i32) {
        let prev = self.player_chunk;
        self.player_chunk = Some((cx, cz));
        if let Some((px, pz)) = prev {
            let moved = (cx.saturating_sub(px))
                .saturating_abs()
                .max((cz.saturating_sub(pz)).saturating_abs());
            if moved >= 4 {
                let keep = self.track_radius() + 2;
                self.chunks.retain(|&(x, z), _| {
                    (x.saturating_sub(cx))
                        .saturating_abs()
                        .max((z.saturating_sub(cz)).saturating_abs())
                        <= keep
                });
            }
        }
    }

    #[inline]
    fn track_radius(&self) -> i32 {
        self.view_distance.clamp(4, DEFAULT_VIEW_DISTANCE) + 2
    }

    fn resolve_bounds(&self, dimension: Option<&Dimension>) -> DimensionBounds {
        let Some(dim) = dimension else {
            return DimensionBounds::OVERWORLD;
        };
        if let Some(&b) = self.dimension_bounds.get(&dim.kind) {
            return b;
        }
        DimensionBounds::default_for_name(&dim.name)
    }

    /// Parses and stores a `play_cb_map_chunk` payload.
    ///
    /// Malformed chunks or chunks whose section count does not match the current
    /// dimension are dropped (and any previous entry at `(cx, cz)` is removed so
    /// queries treat it as unknown).
    pub fn on_chunk_data(&mut self, data: &[u8]) {
        let Some(table) = self.table else {
            return;
        };
        let mut r = Reader::new(data);
        let (Ok(cx), Ok(cz)) = (r.i32(), r.i32()) else {
            return;
        };
        if let Some((pcx, pcz)) = self.player_chunk {
            let dist = (cx.saturating_sub(pcx))
                .saturating_abs()
                .max((cz.saturating_sub(pcz)).saturating_abs());
            if dist > self.track_radius() {
                return;
            }
        }

        let expected_sections = self.bounds.section_count();
        let Some(column) = parse_chunk_body(
            &mut r,
            self.protocol,
            expected_sections,
            table,
            self.hardness_table,
        ) else {
            // Drop stale data so mismatched/malformed chunks report UNKNOWN.
            self.chunks.remove(&(cx, cz));
            return;
        };

        if !self.chunks.contains_key(&(cx, cz)) && self.chunks.len() >= MAX_TRACKED_CHUNKS {
            let center = self.player_chunk.unwrap_or((0, 0));
            let incoming_d2 = chunk_dist_sq((cx, cz), center);
            if let Some((&farthest_key, farthest_d2)) = self
                .chunks
                .keys()
                .map(|k| (k, chunk_dist_sq(*k, center)))
                .max_by_key(|&(_, d2)| d2)
            {
                if incoming_d2 > farthest_d2 {
                    return;
                }
                self.chunks.remove(&farthest_key);
            }
        }
        self.chunks.insert((cx, cz), column);
    }

    /// Removes an unloaded chunk on `play_cb_unload_chunk` (`chunk_z: i32, chunk_x: i32`).
    pub fn on_unload_chunk(&mut self, data: &[u8]) {
        if self.chunks.is_empty() {
            return;
        }
        let mut r = Reader::new(data);
        if let (Ok(cz), Ok(cx)) = (r.i32(), r.i32()) {
            self.chunks.remove(&(cx, cz));
        }
    }

    /// Applies a single block update from `play_cb_block_change`.
    pub fn on_block_change(&mut self, data: &[u8]) {
        let Some(table) = self.table else {
            return;
        };
        let mut r = Reader::new(data);
        let (Ok(packed), Ok(state_id)) = (r.i64(), r.varint()) else {
            return;
        };
        let x = (packed >> 38) as i32;
        let z = ((packed << 26) >> 38) as i32;
        let y = ((packed << 52) >> 52) as i32;
        let cell = lookup_cell(table, self.hardness_table, state_id);
        self.set_block(x, y, z, cell);
    }

    /// Applies a section block batch update from `play_cb_multi_block_change`.
    pub fn on_multi_block_change(&mut self, data: &[u8]) {
        let Some(table) = self.table else {
            return;
        };
        let mut r = Reader::new(data);
        let Ok(packed_sec) = r.i64() else {
            return;
        };
        let sx = (packed_sec >> 42) as i32;
        let sz = ((packed_sec << 22) >> 42) as i32;
        let sy = ((packed_sec << 44) >> 44) as i32;

        let Ok(count) = r.varint() else {
            return;
        };
        if count < 0 || (count as usize) > MAX_MULTI_BLOCK_RECORDS {
            return;
        }

        let min_sy = self.bounds.min_y.div_euclid(16);
        let sec_idx_i = sy.saturating_sub(min_sy);
        if sec_idx_i < 0 {
            return;
        }
        let sec_idx = sec_idx_i as usize;
        let Some(col) = self.chunks.get_mut(&(sx, sz)) else {
            return;
        };
        let Some(section) = col.sections.get_mut(sec_idx) else {
            return;
        };

        for _ in 0..count {
            let Some(rec) = read_varlong(&mut r) else {
                return;
            };
            let local = (rec & 0xFFF) as usize;
            let lx = (local >> 8) & 0xF;
            let lz = (local >> 4) & 0xF;
            let ly = local & 0xF;
            let state_raw = rec >> 12;
            let cell = if state_raw <= u64::from(u32::MAX) {
                let sid = state_raw as u32;
                Cell {
                    class: table.lookup(sid),
                    hardness_idx: self
                        .hardness_table
                        .map_or(UNKNOWN_PROFILE, |ht| ht.lookup_index(sid)),
                }
            } else {
                Cell::UNKNOWN
            };
            section.set(lx, ly, lz, cell);
        }
    }

    fn set_block(&mut self, x: i32, y: i32, z: i32, cell: Cell) {
        if y < self.bounds.min_y || y >= self.bounds.max_y() {
            return;
        }
        let cx = x.div_euclid(16);
        let cz = z.div_euclid(16);
        let Some(col) = self.chunks.get_mut(&(cx, cz)) else {
            return;
        };
        let rel_y = (y - self.bounds.min_y) as usize;
        let sec_idx = rel_y >> 4;
        let Some(section) = col.sections.get_mut(sec_idx) else {
            return;
        };
        let lx = x.rem_euclid(16) as usize;
        let ly = rel_y & 0xF;
        let lz = z.rem_euclid(16) as usize;
        section.set(lx, ly, lz, cell);
    }

    #[inline]
    fn cell_at(&self, x: i32, y: i32, z: i32) -> Option<Cell> {
        let cx = x.div_euclid(16);
        let cz = z.div_euclid(16);
        let col = self.chunks.get(&(cx, cz))?;
        let rel_y = (y - self.bounds.min_y) as usize;
        let sec = col.sections.get(rel_y >> 4)?;
        let lx = x.rem_euclid(16) as usize;
        let ly = rel_y & 0xF;
        let lz = z.rem_euclid(16) as usize;
        Some(sec.get(lx, ly, lz))
    }

    /// Returns the `BlockClass` at integer block coordinates `(x, y, z)`, or
    /// `None` if world tracking is unavailable or the chunk is not loaded.
    #[inline]
    pub fn class_at(&self, x: i32, y: i32, z: i32) -> Option<BlockClass> {
        self.table?;
        let cx = x.div_euclid(16);
        let cz = z.div_euclid(16);
        if !self.chunks.contains_key(&(cx, cz)) {
            return None;
        }
        if y < self.bounds.min_y || y >= self.bounds.max_y() {
            return Some(BlockClass::AIR);
        }
        self.cell_at(x, y, z).map(|c| c.class)
    }

    /// Returns the `BlockHardness` profile at integer block coordinates `(x, y, z)`,
    /// or `None` if world/hardness tracking is unavailable or the chunk is not loaded.
    #[inline]
    pub fn hardness_at(&self, x: i32, y: i32, z: i32) -> Option<BlockHardness> {
        self.table?;
        self.hardness_table?;
        let cx = x.div_euclid(16);
        let cz = z.div_euclid(16);
        if !self.chunks.contains_key(&(cx, cz)) {
            return None;
        }
        if y < self.bounds.min_y || y >= self.bounds.max_y() {
            return Some(BlockHardness {
                hardness_centi: 0,
                tool: ToolCategory::None,
            });
        }
        self.cell_at(x, y, z)
            .map(|c| hardness::profile(c.hardness_idx))
    }

    /// Casts a 3D voxel ray from `start` to `end`, checking whether any full-solid
    /// (`BlockClass::is_solid_full`) block lies strictly between `start` and `target`.
    pub fn raycast_solid_full(
        &self,
        start: (f64, f64, f64),
        end: (f64, f64, f64),
        target: (i32, i32, i32),
    ) -> RaycastHit {
        if self.table.is_none()
            || !start.0.is_finite()
            || !start.1.is_finite()
            || !start.2.is_finite()
            || !end.0.is_finite()
            || !end.1.is_finite()
            || !end.2.is_finite()
            || start.0.abs() > MAX_QUERY_COORD
            || start.1.abs() > MAX_QUERY_COORD
            || start.2.abs() > MAX_QUERY_COORD
            || end.0.abs() > MAX_QUERY_COORD
            || end.1.abs() > MAX_QUERY_COORD
            || end.2.abs() > MAX_QUERY_COORD
        {
            return RaycastHit::Unknown;
        }

        let dx = end.0 - start.0;
        let dy = end.1 - start.1;
        let dz = end.2 - start.2;
        let dist_sq = dx * dx + dy * dy + dz * dz;
        if dist_sq > 256.0 {
            return RaycastHit::Unknown;
        }

        let mut vx = start.0.floor() as i32;
        let mut vy = start.1.floor() as i32;
        let mut vz = start.2.floor() as i32;
        if (vx, vy, vz) == target || dist_sq < 1e-12 {
            return RaycastHit::Clear;
        }

        let axis_setup = |s: f64, d: f64, v: i32| -> (i32, f64, f64) {
            if d > 0.0 {
                (1, ((v + 1) as f64 - s) / d, 1.0 / d)
            } else if d < 0.0 {
                (-1, (v as f64 - s) / d, -1.0 / d)
            } else {
                (0, f64::INFINITY, f64::INFINITY)
            }
        };

        let (step_x, mut t_max_x, t_delta_x) = axis_setup(start.0, dx, vx);
        let (step_y, mut t_max_y, t_delta_y) = axis_setup(start.1, dy, vy);
        let (step_z, mut t_max_z, t_delta_z) = axis_setup(start.2, dz, vz);

        for _ in 0..64 {
            let t_next = t_max_x.min(t_max_y).min(t_max_z);
            if t_next >= 1.0 - 1e-6 {
                return RaycastHit::Clear;
            }
            if t_max_x <= t_next + 1e-9 {
                vx = vx.saturating_add(step_x);
                t_max_x += t_delta_x;
            }
            if t_max_y <= t_next + 1e-9 {
                vy = vy.saturating_add(step_y);
                t_max_y += t_delta_y;
            }
            if t_max_z <= t_next + 1e-9 {
                vz = vz.saturating_add(step_z);
                t_max_z += t_delta_z;
            }
            if (vx, vy, vz) == target {
                return RaycastHit::Clear;
            }
            match self.class_at(vx, vy, vz) {
                None => return RaycastHit::Unknown,
                Some(cls) if cls.is_unknown() => return RaycastHit::Unknown,
                Some(cls) if cls.is_solid_full() => return RaycastHit::Blocked(vx, vy, vz),
                Some(_) => {}
            }
        }
        RaycastHit::Clear
    }

    /// Returns the union of block classes for all cells intersecting the AABB
    /// `[min, max]` expanded by `0.001` on every face.
    ///
    /// Sets `unknown = true` if world tracking is unavailable, any intersected
    /// chunk is unloaded, any block has `BlockClass::UNKNOWN`, or bounds are invalid.
    pub fn touching(&self, min: (f64, f64, f64), max: (f64, f64, f64)) -> EnvFlags {
        let mut flags = EnvFlags::default();
        if self.table.is_none()
            || !min.0.is_finite()
            || !min.1.is_finite()
            || !min.2.is_finite()
            || !max.0.is_finite()
            || !max.1.is_finite()
            || !max.2.is_finite()
            || min.0 > max.0
            || min.1 > max.1
            || min.2 > max.2
            || min.0.abs() > MAX_QUERY_COORD
            || min.1.abs() > MAX_QUERY_COORD
            || min.2.abs() > MAX_QUERY_COORD
            || max.0.abs() > MAX_QUERY_COORD
            || max.1.abs() > MAX_QUERY_COORD
            || max.2.abs() > MAX_QUERY_COORD
        {
            flags.unknown = true;
            return flags;
        }

        const EPS: f64 = 0.001;
        let min_x = (min.0 - EPS).floor() as i32;
        let max_x = (max.0 + EPS).floor() as i32;
        let min_y = (min.1 - EPS).floor() as i32;
        let max_y = (max.1 + EPS).floor() as i32;
        let min_z = (min.2 - EPS).floor() as i32;
        let max_z = (max.2 + EPS).floor() as i32;

        if i64::from(max_x) - i64::from(min_x) > MAX_QUERY_SPAN
            || i64::from(max_y) - i64::from(min_y) > MAX_QUERY_SPAN
            || i64::from(max_z) - i64::from(min_z) > MAX_QUERY_SPAN
        {
            flags.unknown = true;
            return flags;
        }

        for bx in min_x..=max_x {
            for bz in min_z..=max_z {
                for by in min_y..=max_y {
                    match self.class_at(bx, by, bz) {
                        Some(cls) => flags.merge(cls),
                        None => flags.unknown = true,
                    }
                }
            }
        }
        flags
    }

    /// Convenience helper calling `touching` on a standard player AABB
    /// (`0.6` wide, `1.8` tall) anchored at feet `(x, y, z)`.
    pub fn touching_player(&self, x: f64, y: f64, z: f64) -> EnvFlags {
        self.touching(
            (x - PLAYER_HALF_WIDTH, y, z - PLAYER_HALF_WIDTH),
            (
                x + PLAYER_HALF_WIDTH,
                y + PLAYER_HEIGHT,
                z + PLAYER_HALF_WIDTH,
            ),
        )
    }

    /// Returns whether there is a solid/supportive block (`SOLID`, `SHORT`, `TALL`,
    /// `SLIME`, `HONEY`, `BED`, `ICE`, `SOUL_SAND`) under the player's feet box
    /// `[y - 0.5, y]` (and checks one cell deeper specifically for `TALL` blocks
    /// like 1.5-tall fences/walls).
    ///
    /// Returns `None` if world tracking is unavailable or if no supportive block is
    /// found and at least one queried cell is unloaded/unknown.
    pub fn solid_below(&self, x: f64, y: f64, z: f64, half_width: f64) -> Option<bool> {
        self.table?;
        if !x.is_finite()
            || !y.is_finite()
            || !z.is_finite()
            || !half_width.is_finite()
            || !(0.0..=4.0).contains(&half_width)
            || x.abs() > MAX_QUERY_COORD
            || y.abs() > MAX_QUERY_COORD
            || z.abs() > MAX_QUERY_COORD
        {
            return None;
        }

        let min_x = (x - half_width).floor() as i32;
        let max_x = (x + half_width).floor() as i32;
        let min_z = (z - half_width).floor() as i32;
        let max_z = (z + half_width).floor() as i32;
        let min_y = (y - 0.5).floor() as i32;
        let max_y = (y - 1e-4).floor() as i32;
        let tall_y = (y - 0.501).floor() as i32;

        let mut any_unknown = false;
        for bx in min_x..=max_x {
            for bz in min_z..=max_z {
                for by in min_y..=max_y {
                    match self.class_at(bx, by, bz) {
                        Some(cls) if cls.is_solid_support() => return Some(true),
                        Some(cls) if cls.is_unknown() => any_unknown = true,
                        Some(_) => {}
                        None => any_unknown = true,
                    }
                }
                if tall_y < min_y {
                    match self.class_at(bx, tall_y, bz) {
                        Some(cls) if cls.contains(BlockClass::TALL) => return Some(true),
                        Some(cls) if cls.is_unknown() => any_unknown = true,
                        Some(_) => {}
                        None => any_unknown = true,
                    }
                }
            }
        }
        if any_unknown { None } else { Some(false) }
    }

    /// Returns the union of block classes for cells immediately below the player's
    /// feet (`[y - 0.55, y - 1e-4]`) across `±half_width` in X/Z, for ground-type
    /// movement effects (ice, slime, bed, honey, soul sand, short/tall blocks).
    pub fn touching_below(&self, x: f64, y: f64, z: f64, half_width: f64) -> EnvFlags {
        let mut flags = EnvFlags::default();
        if self.table.is_none()
            || !x.is_finite()
            || !y.is_finite()
            || !z.is_finite()
            || !half_width.is_finite()
            || !(0.0..=4.0).contains(&half_width)
            || x.abs() > MAX_QUERY_COORD
            || y.abs() > MAX_QUERY_COORD
            || z.abs() > MAX_QUERY_COORD
        {
            flags.unknown = true;
            return flags;
        }

        let min_x = (x - half_width).floor() as i32;
        let max_x = (x + half_width).floor() as i32;
        let min_z = (z - half_width).floor() as i32;
        let max_z = (z + half_width).floor() as i32;
        let min_y = (y - 0.55).floor() as i32;
        let max_y = (y - 1e-4).floor() as i32;

        for bx in min_x..=max_x {
            for bz in min_z..=max_z {
                for by in min_y..=max_y {
                    match self.class_at(bx, by, bz) {
                        Some(cls) => flags.merge(cls),
                        None => flags.unknown = true,
                    }
                }
            }
        }
        flags
    }

    /// Returns whether the player's AABB shrunk by `0.05` on every face overlaps
    /// a full `SOLID` block (skipping `SHORT`/`TALL` blocks).
    ///
    /// Returns `None` if world tracking is unavailable, coordinates are invalid,
    /// or any intersected cell is unloaded/`UNKNOWN`.
    pub fn overlaps_solid_full(&self, x: f64, y: f64, z: f64, height: f64) -> Option<bool> {
        self.table?;
        if !x.is_finite()
            || !y.is_finite()
            || !z.is_finite()
            || !height.is_finite()
            || !(0.1..=4.0).contains(&height)
            || x.abs() > MAX_QUERY_COORD
            || y.abs() > MAX_QUERY_COORD
            || z.abs() > MAX_QUERY_COORD
        {
            return None;
        }

        const SHRINK: f64 = 0.05;
        let hw = (PLAYER_HALF_WIDTH - SHRINK).max(0.0);
        let min_x = (x - hw).floor() as i32;
        let max_x = (x + hw).floor() as i32;
        let min_y = (y + SHRINK).floor() as i32;
        let max_y = (y + height - SHRINK).floor() as i32;
        let min_z = (z - hw).floor() as i32;
        let max_z = (z + hw).floor() as i32;

        let mut any_solid = false;
        for bx in min_x..=max_x {
            for bz in min_z..=max_z {
                for by in min_y..=max_y {
                    let cls = self.class_at(bx, by, bz)?;
                    if cls.is_unknown() {
                        return None;
                    }
                    if cls.is_solid_full() {
                        any_solid = true;
                    }
                }
            }
        }
        Some(any_solid)
    }
}

#[inline]
fn chunk_dist_sq(a: (i32, i32), b: (i32, i32)) -> i64 {
    let dx = i64::from(a.0) - i64::from(b.0);
    let dz = i64::from(a.1) - i64::from(b.1);
    dx * dx + dz * dz
}

#[inline]
fn lookup_cell(table: &BlockTable, hardness_table: Option<&HardnessTable>, state_id: i32) -> Cell {
    if state_id < 0 {
        Cell::UNKNOWN
    } else {
        let sid = state_id as u32;
        Cell {
            class: table.lookup(sid),
            hardness_idx: hardness_table.map_or(UNKNOWN_PROFILE, |ht| ht.lookup_index(sid)),
        }
    }
}

fn read_varlong(r: &mut Reader<'_>) -> Option<u64> {
    let mut value: u64 = 0;
    for i in 0..10 {
        let b = r.bytes(1).ok()?[0];
        value |= u64::from(b & 0x7F) << (7 * i);
        if (b & 0x80) == 0 {
            return Some(value);
        }
    }
    None
}

fn parse_chunk_body(
    r: &mut Reader<'_>,
    protocol: i32,
    expected_sections: usize,
    table: &BlockTable,
    hardness_table: Option<&HardnessTable>,
) -> Option<ChunkColumn> {
    // 1. Skip heightmaps.
    if protocol < p::V1_21_5 {
        let tag = r.bytes(1).ok()?[0];
        skip_nbt(r, tag, 0)?;
    } else {
        let count = r.varint().ok()?;
        if count < 0 || (count as usize) > MAX_HEIGHTMAPS {
            return None;
        }
        for _ in 0..count {
            let _hm_type = r.varint().ok()?;
            let long_count = r.varint().ok()?;
            if long_count < 0 || (long_count as usize) > MAX_HEIGHTMAP_LONGS {
                return None;
            }
            r.bytes((long_count as usize).checked_mul(8)?).ok()?;
        }
    }

    // 2. Read chunk section buffer.
    let data = r.byte_array(MAX_CHUNK_PAYLOAD_BYTES).ok()?;
    let mut sr = Reader::new(data);
    let mut sections = Vec::with_capacity(expected_sections);
    for _ in 0..expected_sections {
        let _non_air_count = sr.bytes(2).ok()?;
        if protocol >= p::V26_1 {
            // 26.1+ (775+) LevelChunkSection.write serializes fluidCount (short) after nonEmptyBlockCount.
            let _fluid_count = sr.bytes(2).ok()?;
        }
        let sec = parse_block_section(&mut sr, protocol, table, hardness_table)?;
        skip_biome_container(&mut sr, protocol)?;
        sections.push(sec);
    }

    // Require exact section count match (no trailing unparsed sections).
    if !sr.remaining().is_empty() {
        return None;
    }

    Some(ChunkColumn { sections })
}

fn parse_block_section(
    sr: &mut Reader<'_>,
    protocol: i32,
    table: &BlockTable,
    hardness_table: Option<&HardnessTable>,
) -> Option<Section> {
    let bpe = sr.bytes(1).ok()?[0];
    if bpe == 0 {
        let state_id = sr.varint().ok()?;
        if protocol < p::V1_21_5 {
            let long_len = sr.varint().ok()?;
            if !(0..=4096).contains(&long_len) {
                return None;
            }
            sr.bytes((long_len as usize) * 8).ok()?;
        }
        return Some(Section::Uniform(lookup_cell(
            table,
            hardness_table,
            state_id,
        )));
    }

    if bpe <= 8 {
        let palette_len = sr.varint().ok()?;
        if !(1..=256).contains(&palette_len) {
            return None;
        }
        let palette_len = palette_len as usize;
        let mut cell_palette: Vec<Cell> = Vec::with_capacity(palette_len.min(16));
        let mut wire_to_cell = [0u8; 256];
        for slot in wire_to_cell.iter_mut().take(palette_len) {
            let sid = sr.varint().ok()?;
            let cell = lookup_cell(table, hardness_table, sid);
            let idx = if let Some(pos) = cell_palette.iter().position(|&c| c == cell) {
                pos
            } else {
                let pos = cell_palette.len();
                cell_palette.push(cell);
                pos
            };
            *slot = idx as u8;
        }

        let entries_per_long = 64 / usize::from(bpe);
        let expected_longs = 4096usize.div_ceil(entries_per_long);
        let long_bytes = read_paletted_longs(sr, protocol, expected_longs)?;

        // Fast path: all palette entries collapsed to a single Cell.
        if cell_palette.len() == 1 {
            return Some(Section::Uniform(cell_palette[0]));
        }

        let mask = (1u64 << bpe) - 1;
        if cell_palette.len() <= 16 {
            let mut data = Box::new([0u8; 2048]);
            let mut block_idx = 0usize;
            for chunk in long_bytes.as_chunks::<8>().0 {
                let mut word = u64::from_be_bytes(*chunk);
                for _ in 0..entries_per_long {
                    if block_idx >= 4096 {
                        break;
                    }
                    let wire_idx = (word & mask) as usize;
                    word >>= bpe;
                    if wire_idx >= palette_len {
                        return None;
                    }
                    write_nibble(&mut data, block_idx, wire_to_cell[wire_idx]);
                    block_idx += 1;
                }
            }
            Some(Section::Packed4 {
                palette: cell_palette,
                data,
            })
        } else {
            let mut data = Box::new([0u8; 4096]);
            let mut block_idx = 0usize;
            for chunk in long_bytes.as_chunks::<8>().0 {
                let mut word = u64::from_be_bytes(*chunk);
                for _ in 0..entries_per_long {
                    if block_idx >= 4096 {
                        break;
                    }
                    let wire_idx = (word & mask) as usize;
                    word >>= bpe;
                    if wire_idx >= palette_len {
                        return None;
                    }
                    data[block_idx] = wire_to_cell[wire_idx];
                    block_idx += 1;
                }
            }
            Some(Section::Packed8 {
                palette: cell_palette,
                data,
            })
        }
    } else if bpe <= 32 {
        // Direct palette: entries are global block state IDs.
        let entries_per_long = 64 / usize::from(bpe);
        let expected_longs = 4096usize.div_ceil(entries_per_long);
        let long_bytes = read_paletted_longs(sr, protocol, expected_longs)?;

        let mask = (1u64 << bpe) - 1;
        let mut cell_palette: Vec<Cell> = Vec::with_capacity(16);
        let mut indices = [0u8; 4096];
        let mut block_idx = 0usize;
        for chunk in long_bytes.as_chunks::<8>().0 {
            let mut word = u64::from_be_bytes(*chunk);
            for _ in 0..entries_per_long {
                if block_idx >= 4096 {
                    break;
                }
                let sid = (word & mask) as u32;
                word >>= bpe;
                let cell = Cell {
                    class: table.lookup(sid),
                    hardness_idx: hardness_table.map_or(UNKNOWN_PROFILE, |ht| ht.lookup_index(sid)),
                };
                let ci = if let Some(pos) = cell_palette.iter().position(|&c| c == cell) {
                    pos as u8
                } else if cell_palette.len() < 256 {
                    let pos = cell_palette.len() as u8;
                    cell_palette.push(cell);
                    pos
                } else {
                    0
                };
                indices[block_idx] = ci;
                block_idx += 1;
            }
        }

        if cell_palette.len() == 1 {
            Some(Section::Uniform(cell_palette[0]))
        } else if cell_palette.len() <= 16 {
            let mut data = Box::new([0u8; 2048]);
            for i in 0..2048 {
                data[i] = (indices[i * 2] & 0x0F) | ((indices[i * 2 + 1] & 0x0F) << 4);
            }
            Some(Section::Packed4 {
                palette: cell_palette,
                data,
            })
        } else {
            Some(Section::Packed8 {
                palette: cell_palette,
                data: Box::new(indices),
            })
        }
    } else {
        None
    }
}

fn skip_biome_container(sr: &mut Reader<'_>, protocol: i32) -> Option<()> {
    let bpe = sr.bytes(1).ok()?[0];
    if bpe == 0 {
        let _biome_id = sr.varint().ok()?;
        if protocol < p::V1_21_5 {
            let long_len = sr.varint().ok()?;
            if !(0..=64).contains(&long_len) {
                return None;
            }
            sr.bytes((long_len as usize) * 8).ok()?;
        }
        return Some(());
    }
    if bpe <= 3 {
        let palette_len = sr.varint().ok()?;
        if !(1..=64).contains(&palette_len) {
            return None;
        }
        for _ in 0..palette_len {
            let _ = sr.varint().ok()?;
        }
    } else if bpe > 32 {
        return None;
    }
    let entries_per_long = 64 / usize::from(bpe);
    let expected_longs = 64usize.div_ceil(entries_per_long);
    let _ = read_paletted_longs(sr, protocol, expected_longs)?;
    Some(())
}

fn read_paletted_longs<'a>(
    sr: &mut Reader<'a>,
    protocol: i32,
    expected_longs: usize,
) -> Option<&'a [u8]> {
    if protocol < p::V1_21_5 {
        let long_len = sr.varint().ok()?;
        if long_len < 0 || (long_len as usize) != expected_longs {
            return None;
        }
    }
    sr.bytes(expected_longs.checked_mul(8)?).ok()
}

/// Parses `minecraft:dimension_type` vertical bounds from a single `cfg_cb_registry` packet.
pub fn parse_dimension_bounds(protocol: i32, data: &[u8]) -> HashMap<Vec<u8>, DimensionBounds> {
    let mut out = HashMap::new();
    parse_dimension_bounds_into(protocol, data, &mut out);
    out
}

fn parse_dimension_bounds_into(
    protocol: i32,
    data: &[u8],
    out: &mut HashMap<Vec<u8>, DimensionBounds>,
) {
    if protocol < p::V1_20_5 {
        let _ = parse_legacy_registry_bounds(data, out);
    } else {
        let _ = parse_modern_registry_bounds(data, out);
    }
}

fn parse_legacy_registry_bounds(
    data: &[u8],
    out: &mut HashMap<Vec<u8>, DimensionBounds>,
) -> Option<()> {
    let mut r = Reader::new(data);
    let root_tag = r.bytes(1).ok()?[0];
    if root_tag != 0x0A {
        return None;
    }
    loop {
        let tag = r.bytes(1).ok()?[0];
        if tag == 0 {
            break;
        }
        let key = read_nbt_str(&mut r)?;
        if key == "minecraft:dimension_type" && tag == 0x0A {
            parse_legacy_dim_type_compound(&mut r, out)?;
        } else {
            skip_nbt(&mut r, tag, 1)?;
        }
    }
    Some(())
}

fn parse_legacy_dim_type_compound(
    r: &mut Reader<'_>,
    out: &mut HashMap<Vec<u8>, DimensionBounds>,
) -> Option<()> {
    loop {
        let tag = r.bytes(1).ok()?[0];
        if tag == 0 {
            break;
        }
        let key = read_nbt_str(r)?;
        if key == "value" && tag == 0x09 {
            let elem_tag = r.bytes(1).ok()?[0];
            let count = r.i32().ok()?;
            if count < 0 || (count as usize) > MAX_REGISTRY_ENTRIES {
                return None;
            }
            for _ in 0..count {
                if elem_tag == 0x0A {
                    parse_legacy_dim_entry(r, out)?;
                } else {
                    skip_nbt(r, elem_tag, 2)?;
                }
            }
        } else {
            skip_nbt(r, tag, 2)?;
        }
    }
    Some(())
}

fn parse_legacy_dim_entry(
    r: &mut Reader<'_>,
    out: &mut HashMap<Vec<u8>, DimensionBounds>,
) -> Option<()> {
    let mut name: Option<String> = None;
    let mut bounds: Option<DimensionBounds> = None;
    loop {
        let tag = r.bytes(1).ok()?[0];
        if tag == 0 {
            break;
        }
        let key = read_nbt_str(r)?;
        match (key.as_str(), tag) {
            ("name", 0x08) => name = Some(read_nbt_str(r)?),
            ("element", 0x0A) => bounds = read_bounds_from_compound(r)?,
            _ => skip_nbt(r, tag, 3)?,
        }
    }
    if let Some(name) = name {
        let b = bounds.unwrap_or_else(|| DimensionBounds::default_for_name(&name));
        let mut w = crate::protocol::Writer::new();
        w.string(&name);
        out.insert(w.0, b);
    }
    Some(())
}

fn parse_modern_registry_bounds(
    data: &[u8],
    out: &mut HashMap<Vec<u8>, DimensionBounds>,
) -> Option<()> {
    let mut r = Reader::new(data);
    let registry_id = r.string(32767).ok()?;
    if registry_id != "minecraft:dimension_type" {
        return Some(());
    }
    let count = r.varint().ok()?;
    if count < 0 || (count as usize) > MAX_REGISTRY_ENTRIES {
        return None;
    }
    for idx in 0..count {
        let key = r.string(32767).ok()?;
        let has_data = r.bool().ok()?;
        let bounds = if has_data {
            let tag = r.bytes(1).ok()?[0];
            if tag == 0x0A {
                read_bounds_from_compound(&mut r)?
                    .unwrap_or_else(|| DimensionBounds::default_for_name(&key))
            } else {
                skip_nbt(&mut r, tag, 1)?;
                DimensionBounds::default_for_name(&key)
            }
        } else {
            DimensionBounds::default_for_name(&key)
        };
        let mut w = crate::protocol::Writer::new();
        w.varint(idx);
        out.insert(w.0, bounds);
    }
    Some(())
}

fn read_bounds_from_compound(r: &mut Reader<'_>) -> Option<Option<DimensionBounds>> {
    let mut min_y: Option<i32> = None;
    let mut height: Option<i32> = None;
    loop {
        let tag = r.bytes(1).ok()?[0];
        if tag == 0 {
            break;
        }
        let key = read_nbt_str(r)?;
        match (key.as_str(), tag) {
            ("min_y", 0x03) => min_y = Some(r.i32().ok()?),
            ("height", 0x03) => height = Some(r.i32().ok()?),
            _ => skip_nbt(r, tag, 4)?,
        }
    }
    if let (Some(my), Some(h)) = (min_y, height)
        && DimensionBounds::is_valid(my, h)
    {
        return Some(Some(DimensionBounds {
            min_y: my,
            height: h,
        }));
    }
    Some(None)
}

fn read_nbt_str(r: &mut Reader<'_>) -> Option<String> {
    let len = usize::from(r.u16().ok()?);
    let bytes = r.bytes(len).ok()?;
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn skip_nbt(r: &mut Reader<'_>, tag: u8, depth: usize) -> Option<()> {
    if depth > MAX_NBT_DEPTH {
        return None;
    }
    match tag {
        0 => Some(()),
        1 => r.bytes(1).ok().map(|_| ()),
        2 => r.bytes(2).ok().map(|_| ()),
        3 | 5 => r.bytes(4).ok().map(|_| ()),
        4 | 6 => r.bytes(8).ok().map(|_| ()),
        7 => {
            let n = r.i32().ok()?;
            if n < 0 {
                return None;
            }
            r.bytes(n as usize).ok().map(|_| ())
        }
        8 => {
            let n = usize::from(r.u16().ok()?);
            r.bytes(n).ok().map(|_| ())
        }
        9 => {
            let elem = r.bytes(1).ok()?[0];
            let n = r.i32().ok()?;
            if !(0..=1_048_576).contains(&n) || (elem == 0 && n > 0) {
                return None;
            }
            for _ in 0..n {
                skip_nbt(r, elem, depth + 1)?;
            }
            Some(())
        }
        10 => loop {
            let t = r.bytes(1).ok()?[0];
            if t == 0 {
                return Some(());
            }
            let name_len = usize::from(r.u16().ok()?);
            r.bytes(name_len).ok()?;
            skip_nbt(r, t, depth + 1)?;
        },
        11 => {
            let n = r.i32().ok()?;
            if n < 0 {
                return None;
            }
            r.bytes((n as usize).checked_mul(4)?).ok().map(|_| ())
        }
        12 => {
            let n = r.i32().ok()?;
            if n < 0 {
                return None;
            }
            r.bytes((n as usize).checked_mul(8)?).ok().map(|_| ())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Writer;

    // 1.21.11 (774) block state IDs verified against reports/blocks.json.
    const STATE_AIR: i32 = 0;
    const STATE_STONE: i32 = 1;
    const STATE_WATER: i32 = 86;
    const STATE_LAVA: i32 = 102;
    const STATE_RED_BED: i32 = 1958;
    const STATE_OAK_STAIRS_WATERLOGGED: i32 = 3706;
    const STATE_OAK_STAIRS_DRY: i32 = 3707;
    const STATE_LADDER: i32 = 5519;
    const STATE_SOUL_SAND: i32 = 6797;
    const STATE_SOUL_SOIL: i32 = 6798;
    const STATE_FENCE_GATE_OPEN: i32 = 8450;
    const STATE_FENCE_GATE_CLOSED: i32 = 8452;
    const STATE_SLIME: i32 = 12330;
    const STATE_BLUE_ICE: i32 = 15073;
    const STATE_BUBBLE_COLUMN: i32 = 15093;
    const STATE_COBWEB: i32 = 2047;
    const STATE_SWEET_BERRY: i32 = 20739;
    const STATE_HONEY: i32 = 21614;
    const STATE_POWDER_SNOW: i32 = 24487;

    fn write_single_section(buf: &mut Writer, protocol: i32, state_id: i32) {
        buf.bytes(&0i16.to_be_bytes());
        if protocol >= p::V26_1 {
            buf.bytes(&0i16.to_be_bytes()); // fluidCount
        }
        // Block states: single-valued palette (bpe = 0)
        buf.bytes(&[0u8]).varint(state_id);
        if protocol < p::V1_21_5 {
            buf.varint(0);
        }
        // Biomes: single-valued palette (bpe = 0)
        buf.bytes(&[0u8]).varint(0);
        if protocol < p::V1_21_5 {
            buf.varint(0);
        }
    }

    fn write_indirect_section(
        buf: &mut Writer,
        protocol: i32,
        bpe: u8,
        palette: &[i32],
        blocks: &[u8; 4096],
    ) {
        let non_air = blocks.iter().filter(|&&i| palette[i as usize] != 0).count() as i16;
        buf.bytes(&non_air.to_be_bytes());
        if protocol >= p::V26_1 {
            buf.bytes(&0i16.to_be_bytes()); // fluidCount
        }
        buf.bytes(&[bpe]).varint(palette.len() as i32);
        for &sid in palette {
            buf.varint(sid);
        }
        let entries_per_long = 64 / usize::from(bpe);
        let long_count = 4096usize.div_ceil(entries_per_long);
        if protocol < p::V1_21_5 {
            buf.varint(long_count as i32);
        }
        let mut idx = 0usize;
        for _ in 0..long_count {
            let mut word = 0u64;
            for slot in 0..entries_per_long {
                if idx >= 4096 {
                    break;
                }
                word |= u64::from(blocks[idx]) << (slot * usize::from(bpe));
                idx += 1;
            }
            buf.bytes(&word.to_be_bytes());
        }
        // Biomes: single-valued palette
        buf.bytes(&[0u8]).varint(0);
        if protocol < p::V1_21_5 {
            buf.varint(0);
        }
    }

    fn build_chunk_packet(protocol: i32, cx: i32, cz: i32, section_bytes: &[u8]) -> Vec<u8> {
        let mut w = Writer::new();
        w.bytes(&cx.to_be_bytes()).bytes(&cz.to_be_bytes());
        if protocol < p::V1_21_5 {
            // Non-empty heightmaps compound NBT: { "MOTION_BLOCKING": LongArray[1] }
            w.bytes(&[0x0A]); // root compound
            w.bytes(&[0x0C]); // TAG_Long_Array
            let name = b"MOTION_BLOCKING";
            w.u16(name.len() as u16).bytes(name);
            w.bytes(&1i32.to_be_bytes());
            w.bytes(&0i64.to_be_bytes());
            w.bytes(&[0x00]); // TAG_End
        } else {
            // 1.21.5+ heightmaps array: 1 entry (type=4, 1 long)
            w.varint(1).varint(4).varint(1).bytes(&0i64.to_be_bytes());
        }
        w.byte_array(section_bytes);
        w.varint(0); // block entities
        w.varint(0)
            .varint(0)
            .varint(0)
            .varint(0)
            .varint(0)
            .varint(0);
        w.0
    }

    fn pack_block_pos(x: i32, y: i32, z: i32) -> i64 {
        (((x as i64) & 0x3FF_FFFF) << 38) | (((z as i64) & 0x3FF_FFFF) << 12) | ((y as i64) & 0xFFF)
    }

    fn pack_section_pos(sx: i32, sy: i32, sz: i32) -> i64 {
        (((sx as i64) & 0x3F_FFFF) << 42)
            | (((sz as i64) & 0x3F_FFFF) << 20)
            | ((sy as i64) & 0xF_FFFF)
    }

    fn write_varlong(w: &mut Writer, mut v: u64) {
        loop {
            if (v & !0x7F) == 0 {
                w.bytes(&[v as u8]);
                return;
            }
            w.bytes(&[((v as u8) & 0x7F) | 0x80]);
            v >>= 7;
        }
    }

    #[test]
    fn generator_table_spot_checks() {
        let table = blocks::table_for_protocol(774).expect("774 table must exist");
        for proto in 764..=777 {
            assert!(blocks::table_for_protocol(proto).is_some(), "{proto}");
        }
        assert!(blocks::table_for_protocol(778).is_none());

        // 26.2 (776) new blocks: sulfur_spike (SHORT), potent_sulfur (SOLID), cinnabar_slab, sulfur_wall (TALL).
        let t776 = blocks::table_for_protocol(p::V26_2).unwrap();
        assert_eq!(t776.lookup(30229), BlockClass::WATER | BlockClass::SHORT);
        assert_eq!(t776.lookup(30248), BlockClass::SHORT);
        assert_eq!(t776.lookup(24688), BlockClass::SOLID);
        assert_eq!(t776.lookup(24779), BlockClass::WATER | BlockClass::TALL);
        assert_eq!(t776.lookup(25102), BlockClass::TALL);

        // 26.3 (777) new blocks: red_shrub (AIR), shelf_mushroom (BED|SHORT), straw_bed (BED|SHORT),
        // poplar_shelf (SHORT), poplar_fence_gate (open=AIR, closed=TALL), water shifted to 89.
        let t777 = blocks::table_for_protocol(p::V26_3).unwrap();
        assert_eq!(t777.lookup(89), BlockClass::WATER);
        assert_eq!(t777.lookup(2367), BlockClass::AIR);
        assert_eq!(t777.lookup(11227), BlockClass::BED | BlockClass::SHORT);
        assert_eq!(t777.lookup(2286), BlockClass::BED | BlockClass::SHORT);
        assert_eq!(t777.lookup(4732), BlockClass::WATER | BlockClass::SHORT);
        assert_eq!(t777.lookup(4795), BlockClass::SHORT);
        assert_eq!(t777.lookup(15587), BlockClass::AIR);
        assert_eq!(t777.lookup(15618), BlockClass::TALL);

        assert_eq!(table.lookup(STATE_AIR as u32), BlockClass::AIR);
        assert_eq!(table.lookup(STATE_STONE as u32), BlockClass::SOLID);
        // Thin full-height blocks are partial (never full cubes for `phase`).
        for state in [
            5454u32, /* oak_door */
            8099,    /* glass_pane */
            7757,    /* iron_bars */
        ] {
            let class = table.lookup(state);
            assert!(class.contains(BlockClass::SHORT), "{state}");
            assert!(!class.is_solid_full(), "{state}");
        }
        assert_eq!(table.lookup(STATE_WATER as u32), BlockClass::WATER);
        assert_eq!(
            table.lookup(STATE_OAK_STAIRS_WATERLOGGED as u32),
            BlockClass::WATER | BlockClass::SHORT
        );
        assert_eq!(table.lookup(STATE_OAK_STAIRS_DRY as u32), BlockClass::SHORT);
        assert_eq!(table.lookup(STATE_LADDER as u32), BlockClass::CLIMBABLE);
        assert_eq!(table.lookup(STATE_SLIME as u32), BlockClass::SLIME);
        assert_eq!(
            table.lookup(STATE_BUBBLE_COLUMN as u32),
            BlockClass::WATER | BlockClass::BUBBLE_COLUMN
        );
        assert_eq!(table.lookup(STATE_LAVA as u32), BlockClass::LAVA);
        assert_eq!(table.lookup(STATE_HONEY as u32), BlockClass::HONEY);
        assert_eq!(
            table.lookup(STATE_RED_BED as u32),
            BlockClass::BED | BlockClass::SHORT
        );
        assert_eq!(table.lookup(STATE_BLUE_ICE as u32), BlockClass::ICE);
        assert_eq!(table.lookup(STATE_COBWEB as u32), BlockClass::COBWEB);
        assert_eq!(
            table.lookup(STATE_POWDER_SNOW as u32),
            BlockClass::POWDER_SNOW
        );
        assert_eq!(table.lookup(STATE_SOUL_SAND as u32), BlockClass::SOUL_SAND);
        assert_eq!(table.lookup(STATE_SOUL_SOIL as u32), BlockClass::SOLID);
        assert_eq!(
            table.lookup(STATE_SWEET_BERRY as u32),
            BlockClass::SWEET_BERRY
        );
        assert_eq!(table.lookup(STATE_FENCE_GATE_OPEN as u32), BlockClass::AIR);
        assert_eq!(
            table.lookup(STATE_FENCE_GATE_CLOSED as u32),
            BlockClass::TALL
        );
        assert_eq!(table.lookup(999_999), BlockClass::UNKNOWN);
    }

    #[test]
    fn chunk_parsing_layouts_764_770_774_and_updates() {
        let table = blocks::table_for_protocol(774).unwrap();

        for proto in [p::V1_20_2, p::V1_21_5, 774, p::V26_1, p::V26_2, p::V26_3] {
            let mut world = World::with_table(proto, Some(table));

            // Build 24-section overworld chunk at (-1, 2):
            // sections 0..7 (y=-64..63): single-valued stone
            // section 8 (y=64..79): indirect palette with air, water, waterlogged oak stairs, ladder, slime
            // sections 9..24 (y=80..319): single-valued air
            let mut sec_buf = Writer::new();
            for _ in 0..8 {
                write_single_section(&mut sec_buf, proto, STATE_STONE);
            }
            let palette = [
                STATE_AIR,
                STATE_WATER,
                STATE_OAK_STAIRS_WATERLOGGED,
                STATE_LADDER,
                STATE_SLIME,
            ];
            let mut blocks = [0u8; 4096];
            blocks[Section::block_index(1, 0, 2)] = 1; // water at (-15, 64, 34)
            blocks[Section::block_index(3, 1, 4)] = 2; // waterlogged oak_stairs at (-13, 65, 36)
            blocks[Section::block_index(5, 2, 6)] = 3; // ladder at (-11, 66, 38)
            blocks[Section::block_index(7, 0, 8)] = 4; // slime at (-9, 64, 40)
            write_indirect_section(&mut sec_buf, proto, 4, &palette, &blocks);
            for _ in 9..24 {
                write_single_section(&mut sec_buf, proto, STATE_AIR);
            }

            let chunk_pkt = build_chunk_packet(proto, -1, 2, &sec_buf.0);
            world.on_chunk_data(&chunk_pkt);
            assert_eq!(world.chunk_count(), 1);

            // Verify single-valued and indirect sections.
            assert_eq!(world.class_at(-16, -64, 32), Some(BlockClass::SOLID));
            assert_eq!(world.class_at(-15, 63, 34), Some(BlockClass::SOLID));
            assert_eq!(world.class_at(-15, 64, 34), Some(BlockClass::WATER));
            assert_eq!(
                world.class_at(-13, 65, 36),
                Some(BlockClass::WATER | BlockClass::SHORT)
            );
            assert_eq!(world.class_at(-11, 66, 38), Some(BlockClass::CLIMBABLE));
            assert_eq!(world.class_at(-9, 64, 40), Some(BlockClass::SLIME));
            assert_eq!(world.class_at(-1, 100, 47), Some(BlockClass::AIR));
            // Out of vertical range in a loaded chunk is AIR.
            assert_eq!(world.class_at(-1, 320, 32), Some(BlockClass::AIR));
            assert_eq!(world.class_at(-1, -65, 32), Some(BlockClass::AIR));
            // Unloaded chunk is None.
            assert_eq!(world.class_at(0, 64, 0), None);

            // block_change: place lava at (-15, 64, 34) and honey into a Uniform stone section (-16, 0, 32).
            let mut bc = Writer::new();
            bc.bytes(&pack_block_pos(-15, 64, 34).to_be_bytes())
                .varint(STATE_LAVA);
            world.on_block_change(&bc.0);
            assert_eq!(world.class_at(-15, 64, 34), Some(BlockClass::LAVA));

            let mut bc2 = Writer::new();
            bc2.bytes(&pack_block_pos(-16, 0, 32).to_be_bytes())
                .varint(STATE_HONEY);
            world.on_block_change(&bc2.0);
            assert_eq!(world.class_at(-16, 0, 32), Some(BlockClass::HONEY));
            assert_eq!(world.class_at(-15, 0, 32), Some(BlockClass::SOLID));

            // multi_block_change in section (-1, 4, 2) -> y = 64..79.
            let mut mbc = Writer::new();
            mbc.bytes(&pack_section_pos(-1, 4, 2).to_be_bytes())
                .varint(2);
            // local (2, 3, 4) -> (-14, 67, 36) = cobweb
            let rec1 = ((STATE_COBWEB as u64) << 12) | ((2 << 8) | (4 << 4) | 3);
            // local (15, 15, 15) -> (-1, 79, 47) = blue_ice
            let rec2 = ((STATE_BLUE_ICE as u64) << 12) | ((15 << 8) | (15 << 4) | 15);
            write_varlong(&mut mbc, rec1);
            write_varlong(&mut mbc, rec2);
            world.on_multi_block_change(&mbc.0);
            assert_eq!(world.class_at(-14, 67, 36), Some(BlockClass::COBWEB));
            assert_eq!(world.class_at(-1, 79, 47), Some(BlockClass::ICE));

            // unload_chunk: (chunk_z, chunk_x) order!
            let mut unload = Writer::new();
            unload
                .bytes(&2i32.to_be_bytes())
                .bytes(&(-1i32).to_be_bytes());
            world.on_unload_chunk(&unload.0);
            assert_eq!(world.chunk_count(), 0);
            assert_eq!(world.class_at(-15, 64, 34), None);
        }
    }

    #[test]
    fn touching_solid_below_and_unknown_handling() {
        let mut world = World::new(774);
        assert!(world.is_supported());

        // Before any chunk is loaded: everything is unknown.
        let env = world.touching_player(0.5, 64.0, 0.5);
        assert!(env.unknown);
        assert!(!env.any_special());
        assert_eq!(world.solid_below(0.5, 64.0, 0.5, PLAYER_HALF_WIDTH), None);

        // Unsupported protocol always reports unknown.
        let unsupported = World::new(778);
        assert!(!unsupported.is_supported());
        assert_eq!(unsupported.class_at(0, 64, 0), None);
        assert!(unsupported.touching_player(0.5, 64.0, 0.5).unknown);
        assert_eq!(
            unsupported.solid_below(0.5, 64.0, 0.5, PLAYER_HALF_WIDTH),
            None
        );

        // Load chunk (0, 0): stone for y < 64, air for y >= 64.
        let mut sec_buf = Writer::new();
        for _ in 0..8 {
            write_single_section(&mut sec_buf, 774, STATE_STONE);
        }
        for _ in 8..24 {
            write_single_section(&mut sec_buf, 774, STATE_AIR);
        }
        world.on_chunk_data(&build_chunk_packet(774, 0, 0, &sec_buf.0));

        // Standing on stone at (5.5, 64.0, 5.5): solid=true, no specials, solid_below=Some(true).
        let env = world.touching_player(5.5, 64.0, 5.5);
        assert!(env.solid);
        assert!(!env.unknown);
        assert!(!env.any_special());
        assert_eq!(
            world.solid_below(5.5, 64.0, 5.5, PLAYER_HALF_WIDTH),
            Some(true)
        );

        // Floating in mid-air at y = 66.0: solid=false, solid_below=Some(false).
        let env_air = world.touching_player(5.5, 66.0, 5.5);
        assert!(!env_air.solid);
        assert!(!env_air.unknown);
        assert_eq!(
            world.solid_below(5.5, 66.0, 5.5, PLAYER_HALF_WIDTH),
            Some(false)
        );

        // Place waterlogged oak stairs at (5, 64, 5) and a closed fence gate at (8, 64, 8).
        let mut bc = Writer::new();
        bc.bytes(&pack_block_pos(5, 64, 5).to_be_bytes())
            .varint(STATE_OAK_STAIRS_WATERLOGGED);
        world.on_block_change(&bc.0);
        let env_stairs = world.touching_player(5.5, 64.0, 5.5);
        assert!(env_stairs.water);
        assert!(env_stairs.short);
        assert!(env_stairs.any_special());

        let mut bc_gate = Writer::new();
        bc_gate
            .bytes(&pack_block_pos(8, 64, 8).to_be_bytes())
            .varint(STATE_FENCE_GATE_CLOSED);
        world.on_block_change(&bc_gate.0);
        // Standing on top of 1.5-tall fence gate at y = 65.5 -> solid_below detects TALL at y=64!
        assert_eq!(
            world.solid_below(8.5, 65.5, 8.5, PLAYER_HALF_WIDTH),
            Some(true)
        );
        // Hovering at y = 65.5 over plain air (no fence at (10, 64, 10)): false.
        assert_eq!(
            world.solid_below(10.5, 65.5, 10.5, PLAYER_HALF_WIDTH),
            Some(false)
        );

        // Player at chunk boundary (0.1, 64.0, 5.5) overlaps unloaded chunk (-1, 0): unknown=true.
        let env_edge = world.touching_player(0.1, 64.0, 5.5);
        assert!(env_edge.unknown);
        assert!(env_edge.solid);
    }

    #[test]
    fn mismatched_section_count_and_malformed_chunks_dropped() {
        let mut world = World::new(774);
        // Send only 16 sections when overworld expects 24 -> dropped!
        let mut sec_buf = Writer::new();
        for _ in 0..16 {
            write_single_section(&mut sec_buf, 774, STATE_STONE);
        }
        world.on_chunk_data(&build_chunk_packet(774, 0, 0, &sec_buf.0));
        assert_eq!(world.chunk_count(), 0);
        assert_eq!(world.class_at(0, 64, 0), None);

        // Garbage bytes must never panic.
        world.on_chunk_data(&[]);
        world.on_chunk_data(&[0xFF; 32]);
        world.on_block_change(&[0x01, 0x02]);
        world.on_multi_block_change(&[0xFF; 16]);
        world.on_registry_data(&[0xFF; 16]);
        assert_eq!(world.chunk_count(), 0);
    }

    #[test]
    fn dimension_registry_bounds_and_eviction() {
        let mut world = World::new(774);
        // Send a modern 1.20.5+ registry_data packet defining custom dimension (min_y = 0, height = 128 -> 8 sections).
        let mut reg = Writer::new();
        reg.string("minecraft:dimension_type")
            .varint(1)
            .string("custom:tiny")
            .bool(true);
        // Compound { "min_y": 0i32, "height": 128i32 }
        reg.bytes(&[0x0A]);
        reg.bytes(&[0x03])
            .u16(5)
            .bytes(b"min_y")
            .bytes(&0i32.to_be_bytes());
        reg.bytes(&[0x03])
            .u16(6)
            .bytes(b"height")
            .bytes(&128i32.to_be_bytes());
        reg.bytes(&[0x00]);
        world.on_registry_data(&reg.0);

        let mut kind = Writer::new();
        kind.varint(0);
        let dim = Dimension {
            kind: kind.0,
            name: "custom:tiny".into(),
        };
        world.on_login(Some(&dim), Some(6));
        assert_eq!(
            world.bounds(),
            DimensionBounds {
                min_y: 0,
                height: 128
            }
        );

        let mut sec_buf = Writer::new();
        for _ in 0..8 {
            write_single_section(&mut sec_buf, 774, STATE_STONE);
        }
        world.on_player_pos(0.0, 0.0);
        // Within view distance (6 + 2 = 8): accepted.
        world.on_chunk_data(&build_chunk_packet(774, 0, 0, &sec_buf.0));
        assert_eq!(world.class_at(0, 0, 0), Some(BlockClass::SOLID));
        assert_eq!(world.class_at(0, 128, 0), Some(BlockClass::AIR));
        // Outside view distance: ignored.
        world.on_chunk_data(&build_chunk_packet(774, 20, 20, &sec_buf.0));
        assert_eq!(world.chunk_count(), 1);
    }
}
