//! Per-protocol entity hitbox dimensions used by combat checks.

#[path = "entity_sizes.rs"]
mod entity_sizes;

/// Default assumed slime / magma cube size when metadata index 16 has not been observed yet.
pub const DEFAULT_SLIME_SIZE: u8 = 4;

/// Maximum clamped slime / magma cube size from entity metadata.
pub const MAX_SLIME_SIZE: u8 = 127;

/// Base hitbox specification for a Minecraft entity type.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EntitySize {
    /// Fixed adult bounding box `(width, height)` in blocks.
    Fixed { width: f32, height: f32 },
    /// Slime / magma cube whose width and height scale as `base * size`
    /// (metadata index 16 VarInt; defaults to size 4 when unknown).
    Scalable { base: f32 },
    /// Multipart or dynamically sized entity exempt from reach/hitbox checks
    /// (e.g. Ender Dragon, Interaction).
    Exempt,
}

impl EntitySize {
    /// Resolves effective `(width, height)` in blocks given an optional slime size,
    /// returning `None` if this entity type is exempt.
    pub fn resolve(self, slime_size: Option<u8>) -> Option<(f64, f64)> {
        match self {
            Self::Fixed { width, height } => Some((f64::from(width), f64::from(height))),
            Self::Scalable { base } => {
                let scale = slime_size
                    .unwrap_or(DEFAULT_SLIME_SIZE)
                    .clamp(1, MAX_SLIME_SIZE);
                let dim = f64::from(base) * f64::from(scale);
                Some((dim, dim))
            }
            Self::Exempt => None,
        }
    }

    pub fn is_scalable(self) -> bool {
        matches!(self, Self::Scalable { .. })
    }
}

/// Looks up the entity hitbox specification for `(protocol, entity_type_id)`.
///
/// Returns `None` for unsupported protocols or unknown entity type IDs so callers
/// can leniently skip reach/hitbox checks.
pub fn entity_size(protocol: i32, type_id: i32) -> Option<EntitySize> {
    let idx = usize::try_from(type_id).ok()?;
    entity_sizes::table_for(protocol)?.get(idx).copied()
}
