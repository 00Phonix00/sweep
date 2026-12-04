//! Tracks client-side state a backend created that survives a server switch (tab list
//! entries, boss bars, tab header/footer) so it can be cleared when the player moves.

use std::collections::HashSet;

use anyhow::{Result, bail};
use uuid::Uuid;

use crate::component::Text;
use crate::protocol::{Packet, Reader, Writer};
use crate::versions::{Ids, p};

#[derive(Default)]
pub struct Leftovers {
    tab: HashSet<Uuid>,
    boss_bars: HashSet<Uuid>,
    header_footer: bool,
}

impl Leftovers {
    /// Looks at a clientbound play packet. Parse errors are ignored: tracking is best-effort.
    pub fn observe(&mut self, ids: &Ids, protocol: i32, pk: &Packet) {
        let result = if pk.id == ids.play_cb_player_info_update {
            self.player_info_update(pk, protocol)
        } else if pk.id == ids.play_cb_player_info_remove {
            self.player_info_remove(pk)
        } else if pk.id == ids.play_cb_boss_bar {
            self.boss_bar(pk)
        } else if pk.id == ids.play_cb_header_footer {
            self.header_footer = true;
            Ok(())
        } else {
            Ok(())
        };
        if let Err(e) = result {
            tracing::debug!("could not track packet 0x{:02X}: {e:#}", pk.id);
        }
    }

    fn player_info_update(&mut self, pk: &Packet, protocol: i32) -> Result<()> {
        let mut r = pk.reader();
        let actions = r.bytes(1)?[0]; // <= 8 actions in every supported version
        if actions & 0x01 == 0 {
            return Ok(()); // no ADD_PLAYER: nothing new to track
        }
        let count = r.varint()?;
        for _ in 0..count {
            self.tab.insert(r.uuid()?);
            skip_player_actions(&mut r, actions, protocol)?;
        }
        Ok(())
    }

    fn player_info_remove(&mut self, pk: &Packet) -> Result<()> {
        let mut r = pk.reader();
        for _ in 0..r.varint()? {
            self.tab.remove(&r.uuid()?);
        }
        Ok(())
    }

    fn boss_bar(&mut self, pk: &Packet) -> Result<()> {
        let mut r = pk.reader();
        let id = r.uuid()?;
        match r.varint()? {
            0 => self.boss_bars.insert(id),
            1 => self.boss_bars.remove(&id),
            _ => false,
        };
        Ok(())
    }

    /// Packets that undo everything tracked so far, then forgets it.
    pub fn cleanup(&mut self, ids: &Ids, protocol: i32) -> Vec<Packet> {
        let mut out = Vec::new();
        if !self.tab.is_empty() {
            let mut w = Writer::new();
            w.varint(self.tab.len() as i32);
            for id in &self.tab {
                w.uuid(id);
            }
            out.push(w.packet(ids.play_cb_player_info_remove));
        }
        for id in &self.boss_bars {
            let mut w = Writer::new();
            w.uuid(id).varint(1);
            out.push(w.packet(ids.play_cb_boss_bar));
        }
        if self.header_footer {
            let empty = Text::new().encode(protocol);
            let mut w = Writer::new();
            w.bytes(&empty).bytes(&empty);
            out.push(w.packet(ids.play_cb_header_footer));
        }
        let mut w = Writer::new();
        w.bool(true); // also reset title timings
        out.push(w.packet(ids.play_cb_title_clear));
        *self = Self::default();
        out
    }
}

/// Skips the per-player data of a Player Info Update entry.
fn skip_player_actions(r: &mut Reader<'_>, actions: u8, protocol: i32) -> Result<()> {
    let has = |bit: u8| actions & (1 << bit) != 0;
    if has(0) {
        // ADD_PLAYER: name + properties
        r.string(16)?;
        for _ in 0..r.varint()? {
            r.string(64)?;
            r.string(32767)?;
            if r.bool()? {
                r.string(1024)?;
            }
        }
    }
    if has(1) && r.bool()? {
        // INITIALIZE_CHAT: session id, key expiry, public key, key signature
        r.uuid()?;
        r.i64()?;
        r.byte_array(512)?;
        r.byte_array(4096)?;
    }
    if has(2) {
        r.varint()?; // game mode
    }
    if has(3) {
        r.bool()?; // listed
    }
    if has(4) {
        r.varint()?; // latency
    }
    if has(5) && r.bool()? {
        skip_component(r, protocol)?; // display name
    }
    if has(6) {
        r.varint()?; // list order (1.21.2+)
    }
    if has(7) {
        r.bool()?; // show hat (1.21.4+)
    }
    Ok(())
}

pub fn skip_component(r: &mut Reader<'_>, protocol: i32) -> Result<()> {
    if protocol < p::V1_20_3 {
        r.string(262144)?;
        return Ok(());
    }
    let tag = r.bytes(1)?[0];
    skip_nbt(r, tag, 0)
}

fn skip_nbt(r: &mut Reader<'_>, tag: u8, depth: usize) -> Result<()> {
    if depth > 512 {
        bail!("NBT too deep");
    }
    let len = |r: &mut Reader<'_>| -> Result<usize> {
        let n = r.i32()?;
        if n < 0 {
            bail!("negative NBT length");
        }
        Ok(n as usize)
    };
    match tag {
        0 => {}
        1 => drop(r.bytes(1)?),
        2 => drop(r.bytes(2)?),
        3 | 5 => drop(r.bytes(4)?),
        4 | 6 => drop(r.bytes(8)?),
        7 => {
            let n = len(r)?;
            r.bytes(n)?;
        }
        8 => {
            let n = r.u16()? as usize;
            r.bytes(n)?;
        }
        9 => {
            let elem = r.bytes(1)?[0];
            for _ in 0..len(r)? {
                skip_nbt(r, elem, depth + 1)?;
            }
        }
        10 => loop {
            let t = r.bytes(1)?[0];
            if t == 0 {
                break;
            }
            let n = r.u16()? as usize;
            r.bytes(n)?;
            skip_nbt(r, t, depth + 1)?;
        },
        11 => {
            let n = len(r)?;
            r.bytes(n * 4)?;
        }
        12 => {
            let n = len(r)?;
            r.bytes(n * 8)?;
        }
        t => bail!("unknown NBT tag {t}"),
    }
    Ok(())
}

/// Copies one NBT payload of type `tag` from `r` to `out`, sorting compound keys.
pub fn canonical_nbt(r: &mut Reader<'_>, tag: u8, out: &mut Vec<u8>, depth: usize) -> Result<()> {
    if depth > 512 {
        bail!("NBT too deep");
    }
    match tag {
        9 => {
            let elem = r.bytes(1)?[0];
            let n = r.i32()?;
            if n < 0 {
                bail!("negative NBT length");
            }
            out.push(elem);
            out.extend_from_slice(&n.to_be_bytes());
            for _ in 0..n {
                canonical_nbt(r, elem, out, depth + 1)?;
            }
        }
        10 => {
            let mut entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
            loop {
                let t = r.bytes(1)?[0];
                if t == 0 {
                    break;
                }
                let n = r.u16()? as usize;
                let name = r.bytes(n)?;
                let mut key = vec![t];
                key.extend_from_slice(&(n as u16).to_be_bytes());
                key.extend_from_slice(name);
                let mut value = Vec::new();
                canonical_nbt(r, t, &mut value, depth + 1)?;
                entries.push((key, value));
            }
            // Sort by name (bytes after the type and length prefix).
            entries.sort_by(|a, b| a.0[3..].cmp(&b.0[3..]));
            for (k, v) in entries {
                out.extend_from_slice(&k);
                out.extend_from_slice(&v);
            }
            out.push(0);
        }
        _ => {
            let before = r.remaining();
            skip_nbt(r, tag, depth)?;
            let used = before.len() - r.remaining().len();
            out.extend_from_slice(&before[..used]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::versions::ids;

    #[test]
    fn canonical_nbt_ignores_key_order() {
        let compound = |pairs: &[(&str, &str)]| {
            let mut b = vec![];
            for (k, v) in pairs {
                b.push(8);
                b.extend_from_slice(&(k.len() as u16).to_be_bytes());
                b.extend_from_slice(k.as_bytes());
                b.extend_from_slice(&(v.len() as u16).to_be_bytes());
                b.extend_from_slice(v.as_bytes());
            }
            b.push(0);
            b
        };
        let a = compound(&[("x", "1"), ("y", "2")]);
        let b = compound(&[("y", "2"), ("x", "1")]);
        let canon = |d: &[u8]| {
            let mut out = vec![];
            canonical_nbt(&mut Reader::new(d), 10, &mut out, 0).unwrap();
            out
        };
        assert_ne!(a, b);
        assert_eq!(canon(&a), canon(&b));
        assert_eq!(canon(&a), a);
    }

    #[test]
    fn tracks_and_clears_tab_and_boss_bars() {
        let pr = 774;
        let ids = ids(pr).unwrap();
        let mut l = Leftovers::default();
        let a = Uuid::from_u128(1);

        // ADD_PLAYER | UPDATE_LISTED | UPDATE_DISPLAY_NAME, one entry
        let mut w = Writer::new();
        w.bytes(&[0b0010_1001]).varint(1).uuid(&a);
        w.string("Steve")
            .varint(1)
            .string("textures")
            .string("abc")
            .bool(false);
        w.bool(true);
        w.bool(true)
            .bytes(&Text::new().push("Steve", "gold").encode(pr));
        l.observe(&ids, pr, &w.packet(ids.play_cb_player_info_update));
        assert!(l.tab.contains(&a));

        let mut w = Writer::new();
        w.uuid(&Uuid::from_u128(9)).varint(0);
        l.observe(&ids, pr, &w.packet(ids.play_cb_boss_bar));
        assert_eq!(l.boss_bars.len(), 1);

        let out = l.cleanup(&ids, pr);
        let id_list: Vec<i32> = out.iter().map(|p| p.id).collect();
        assert_eq!(
            id_list,
            vec![
                ids.play_cb_player_info_remove,
                ids.play_cb_boss_bar,
                ids.play_cb_title_clear
            ]
        );
        assert!(l.tab.is_empty() && l.boss_bars.is_empty());
    }
}
