//! What moves a pipeline's vertices. The chains' error is measured on a mesh as it is stored: its positions, normals and
//! joints. Whatever else a vertex shader moves vertices by is not in it, so those draws keep the engine's index list.

/// tools/virtual_geometry/vertex_shaders.py: 9 bytes for every vertex shader of the game, sorted by hash.
static SHADERS: &[u8] = include_bytes!("vertex_shaders.bin");
const RECORD: usize = 9;

/// The table's kinds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Motion {
    /// The stored position, the instance's transform and its joints.
    Plain = 0,
    /// Pushed along the stored normal, as far as the material says.
    Normal = 1,
    /// A garment: every vertex pushed out by its own amount, which the engine works out for what is worn with it, along the
    /// vector stored with it and no farther than the joints' spheres have room for.
    Garment = 2,
    /// A vehicle: towards a second stored position where it is dented.
    Dents = 3,
    /// Rigid pieces, each with a transform of its own.
    Pieces = 4,
    /// By the material: wind, waves, textures; or bent: not by an affine map of the stored position.
    Moved = 5,
    /// Not a shader of the game's.
    Unknown = 6,
}
pub const KINDS: usize = 7;
impl Motion {
    pub fn of(hash: u64) -> Self {
        let record = |i: usize| &SHADERS[i * RECORD..(i + 1) * RECORD];
        let key = |i: usize| u64::from_le_bytes(record(i)[..8].try_into().unwrap_or_default());
        let (mut low, mut high) = (0, SHADERS.len() / RECORD);
        while low < high {
            let middle = (low + high) / 2;
            if key(middle) < hash { low = middle + 1 } else { high = middle }
        }
        if low == SHADERS.len() / RECORD || key(low) != hash {
            return Motion::Unknown;
        }
        match record(low)[8] {
            0 => Motion::Plain,
            1 => Motion::Normal,
            2 => Motion::Garment,
            3 => Motion::Dents,
            4 => Motion::Pieces,
            _ => Motion::Moved,
        }
    }
    /// Of a shader's container: hashed once, then known by the checksum in its header.
    pub fn of_code(code: &[u8]) -> Self {
        use std::{collections::HashMap, sync::Mutex};
        static SEEN: Mutex<Option<HashMap<[u8; 16], Motion>>> = Mutex::new(None);
        let Some(sum) = code.get(4..20).and_then(|s| <[u8; 16]>::try_from(s).ok()) else { return Motion::Unknown };
        let hash = || Motion::of(code.iter().fold(1_469_598_103_934_665_603, |h: u64, &b| (h ^ u64::from(b)).wrapping_mul(1_099_511_628_211)));
        if sum == [0; 16] {
            return hash();
        }
        *SEEN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).entry(sum).or_insert_with(hash)
    }
    /// The error the levels claim is all there is.
    #[inline]
    pub fn measured(self) -> bool {
        self == Motion::Plain
    }
    /// What lies outside the view by its joints' spheres and `Entry::loose` does so as it is drawn.
    #[inline]
    pub fn bounded(self) -> bool {
        matches!(self, Motion::Plain | Motion::Garment)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_table_is_sorted_and_answers() {
        assert_eq!(SHADERS.len() % RECORD, 0);
        let keys: Vec<u64> = SHADERS.chunks(RECORD).map(|r| u64::from_le_bytes(r[..8].try_into().unwrap())).collect();
        assert!(keys.len() > 4000 && keys.windows(2).all(|w| w[0] < w[1]));
        for (r, &k) in SHADERS.chunks(RECORD).zip(&keys) {
            assert_eq!(Motion::of(k) as u8, r[8]);
        }
        assert_eq!(Motion::of(0), Motion::Unknown);
        assert_eq!(Motion::of(u64::MAX), Motion::Unknown);
        assert_eq!(Motion::of(0x755f_f392_556d_ce48), Motion::Plain, "an ordinary skinned mesh");
        assert_eq!(Motion::of(0x0c28_32a5_4bff_f16c), Motion::Dents);
        assert_eq!(Motion::of(0x04ee_24b4_7e8a_4e67), Motion::Moved, "a tree in the wind");
    }
}
