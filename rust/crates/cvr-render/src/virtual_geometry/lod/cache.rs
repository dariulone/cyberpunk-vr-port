//! What was built once is not built again: the levels and trees of chunks, by their content, kept from one start of the game
//! to the next.
//!
//! One file: a header with the version of the format and of the builder (build.rs: its sources), then records, one behind the
//! other: key, length, a hash of what follows, that. A record that is cut short or damaged is nobody's, and so is what lies
//! behind it. Nothing in it is an address, a slot or a handle. It is read and written by the builder's thread alone. When it
//! would grow over `LIMIT`, what this start of the game did not use goes first, then the oldest.
//!
//! Without a file (no room, another process has it) everything is built, as before.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Error, ErrorKind};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

pub type Key = [u64; 2];
pub const LIMIT: u64 = 256 << 20;
const FORMAT: u64 = 1;
const MAGIC: u64 = 0x3143_4756_5256_4343; // "CCVRVGC1"
const HEAD: u64 = 24;
const RECORD: u64 = 40;

/// 128 bits of any bytes: not against anybody who wants two of the same.
#[derive(Clone, Copy)]
pub struct Hasher {
    a: u64,
    b: u64,
    n: u64,
}
const K: [u64; 4] = [0xA076_1D64_78BD_642F, 0xE703_7ED1_A0B4_28DB, 0x8EBC_6AF0_9C88_C6E3, 0x5899_65CC_7537_4CC3];
#[inline]
fn fold(a: u64, b: u64) -> u64 {
    let p = u128::from(a) * u128::from(b);
    p as u64 ^ (p >> 64) as u64
}
impl Hasher {
    pub fn new(seed: u64) -> Self {
        Hasher { a: seed ^ K[0], b: seed.rotate_left(32) ^ K[2], n: 0 }
    }
    fn two(&mut self, x: u64, y: u64) {
        let (a, b) = (self.a, self.b);
        self.a = fold(a ^ x ^ K[0], y ^ K[1]).wrapping_add(b);
        self.b = fold(b ^ y ^ K[2], x ^ K[3]).wrapping_add(a.rotate_left(23));
    }
    /// The bytes, and that they end here.
    pub fn bytes(&mut self, bytes: &[u8]) {
        let word = |c: &[u8]| u64::from_le_bytes(c.try_into().unwrap());
        let mut blocks = bytes.chunks_exact(16);
        for c in &mut blocks {
            self.two(word(&c[..8]), word(&c[8..]));
        }
        let mut last = [0u8; 16];
        last[..blocks.remainder().len()].copy_from_slice(blocks.remainder());
        self.two(word(&last[..8]), word(&last[8..]));
        self.number(bytes.len() as u64);
    }
    pub fn number(&mut self, n: u64) {
        self.n = self.n.wrapping_add(1);
        self.two(n, self.n);
    }
    pub fn key(mut self) -> Key {
        self.two(self.n, K[1]);
        self.two(K[3], self.a);
        [self.a, self.b]
    }
}
fn check(bytes: &[u8]) -> u64 {
    let mut h = Hasher::new(FORMAT);
    h.bytes(bytes);
    h.key()[0]
}

#[derive(Clone, Copy)]
struct Place {
    at: u64,
    bytes: u32,
    used: bool,
}
pub struct Cache {
    file: File,
    end: u64,
    limit: u64,
    known: HashMap<Key, Place>,
    /// Records that were damaged when they were read, writes that failed.
    pub failed: u64,
}
fn read(file: &File, at: u64, to: &mut [u8]) -> std::io::Result<()> {
    let mut done = 0;
    while done < to.len() {
        match file.seek_read(&mut to[done..], at + done as u64)? {
            0 => return Err(ErrorKind::UnexpectedEof.into()),
            n => done += n,
        }
    }
    Ok(())
}
fn write(file: &File, at: u64, from: &[u8]) -> std::io::Result<()> {
    let mut done = 0;
    while done < from.len() {
        match file.seek_write(&from[done..], at + done as u64)? {
            0 => return Err(ErrorKind::WriteZero.into()),
            n => done += n,
        }
    }
    Ok(())
}
fn words<const N: usize>(b: &[u8]) -> [u64; N] {
    core::array::from_fn(|i| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap()))
}
impl Cache {
    /// `builder`: what made the records; those of another are gone.
    pub fn open(path: &Path, builder: u64, limit: u64) -> std::io::Result<Self> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        const READ: u32 = 1; // FILE_SHARE_READ: one process writes it
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(READ).open(path)?;
        let size = file.metadata()?.len();
        let mut c = Cache { file, end: HEAD, limit, known: HashMap::new(), failed: 0 };
        let mut head = [0u8; HEAD as usize];
        if size < HEAD || read(&c.file, 0, &mut head).is_err() || words::<3>(&head) != [MAGIC, FORMAT, builder] {
            c.file.set_len(0)?;
            let head: Vec<u8> = [MAGIC, FORMAT, builder].iter().flat_map(|w| w.to_le_bytes()).collect();
            write(&c.file, 0, &head)?;
            return Ok(c);
        }
        while c.end + RECORD <= size {
            let mut r = [0u8; RECORD as usize];
            read(&c.file, c.end, &mut r)?;
            let [a, b, bytes, _, of_these] = words::<5>(&r);
            if of_these != check(&r[..32]) || bytes > u64::from(u32::MAX) || bytes > size - c.end - RECORD {
                break;
            }
            // (the later one of two is right)
            c.known.insert([a, b], Place { at: c.end + RECORD, bytes: bytes as u32, used: false });
            c.end += RECORD + bytes;
        }
        if c.end != size {
            c.file.set_len(c.end)?;
        }
        Ok(c)
    }
    pub fn bytes(&self) -> u64 {
        self.end
    }
    pub fn len(&self) -> usize {
        self.known.len()
    }
    pub fn get(&mut self, key: Key) -> Option<Vec<u8>> {
        let place = self.known.get_mut(&key)?;
        place.used = true;
        let (at, n) = (place.at, place.bytes);
        let mut r = [0u8; RECORD as usize];
        let mut out = vec![0u8; n as usize];
        let sound = read(&self.file, at - RECORD, &mut r).is_ok() && read(&self.file, at, &mut out).is_ok() && words::<5>(&r)[3] == check(&out);
        if !sound {
            self.failed += 1;
            self.known.remove(&key);
        }
        sound.then_some(out)
    }
    pub fn put(&mut self, key: Key, what: &[u8]) {
        let need = RECORD + what.len() as u64;
        if self.known.contains_key(&key) || need > self.limit / 8 {
            return;
        }
        if self.end + need > self.limit && self.shrink(self.limit / 4 * 3 - need).is_err() {
            self.failed += 1;
            return;
        }
        match self.append(key, what) {
            Ok(place) => {
                self.known.insert(key, place);
            }
            Err(_) => self.failed += 1,
        }
    }
    fn append(&mut self, key: Key, what: &[u8]) -> std::io::Result<Place> {
        let bytes = u32::try_from(what.len()).map_err(|_| Error::from(ErrorKind::InvalidInput))?;
        let mut r: Vec<u8> = [key[0], key[1], bytes.into(), check(what)].iter().flat_map(|w| w.to_le_bytes()).collect();
        r.extend(check(&r).to_le_bytes());
        // (what it says first, then that it is there)
        write(&self.file, self.end + RECORD, what)?;
        write(&self.file, self.end, &r)?;
        let place = Place { at: self.end + RECORD, bytes, used: true };
        self.end += RECORD + u64::from(bytes);
        Ok(place)
    }
    /// No more than `to` bytes: what was not used since the start goes first, then the oldest. What stays moves down in its
    /// order, over what is gone.
    fn shrink(&mut self, to: u64) -> std::io::Result<()> {
        let mut all: Vec<(Key, Place)> = self.known.iter().map(|(k, p)| (*k, *p)).collect();
        all.sort_unstable_by_key(|(_, p)| (core::cmp::Reverse(p.used), core::cmp::Reverse(p.at)));
        let mut sum = HEAD;
        all.retain(|(_, p)| {
            let with = sum + RECORD + u64::from(p.bytes);
            let stays = with <= to;
            sum = if stays { with } else { sum };
            stays
        });
        all.sort_unstable_by_key(|(_, p)| p.at);
        self.known.clear();
        self.end = HEAD;
        for (key, p) in all {
            let mut record = vec![0u8; (RECORD + u64::from(p.bytes)) as usize];
            if let Err(e) = read(&self.file, p.at - RECORD, &mut record).and_then(|()| write(&self.file, self.end, &record)) {
                let _ = self.file.set_len(self.end);
                return Err(e);
            }
            self.known.insert(key, Place { at: self.end + RECORD, ..p });
            self.end += record.len() as u64;
        }
        self.file.set_len(self.end)
    }
}

/// Numbers and lists of them one behind the other.
#[derive(Default)]
pub struct Pack(pub Vec<u8>);
impl Pack {
    pub fn word(&mut self, w: u32) {
        self.0.extend(w.to_le_bytes());
    }
    pub fn list<T: Copy>(&mut self, list: &[T]) {
        self.word(list.len() as u32);
        // SAFETY: plain numbers without gaps (`Plain` of whoever calls).
        self.0.extend(unsafe { core::slice::from_raw_parts(list.as_ptr().cast::<u8>(), size_of_val(list)) });
    }
}
pub struct Unpack<'a>(pub &'a [u8]);
impl Unpack<'_> {
    pub fn word(&mut self) -> Option<u32> {
        let (w, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        Some(u32::from_le_bytes(*w))
    }
    /// A list of plain numbers, of which every pattern of bits is one.
    pub fn list<T: Copy + Default>(&mut self) -> Option<Vec<T>> {
        let n = self.word()? as usize;
        let bytes = n.checked_mul(size_of::<T>()).filter(|b| *b <= self.0.len())?;
        let mut out = vec![T::default(); n];
        // SAFETY: as many bytes as the list has, both checked.
        unsafe { core::ptr::copy_nonoverlapping(self.0.as_ptr(), out.as_mut_ptr().cast::<u8>(), bytes) };
        self.0 = &self.0[bytes..];
        Some(out)
    }
    pub fn over(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn file(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("cvr_vg_cache_{}_{name}.bin", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }
    fn content(k: u64, n: usize) -> Vec<u8> {
        (0..n).map(|i| (i as u64 * 31 + k * 7) as u8).collect()
    }

    #[test]
    fn what_was_put_is_there_after_the_next_start_and_not_for_another_builder() {
        let p = file("again");
        let mut c = Cache::open(&p, 5, LIMIT).unwrap();
        (0..40).for_each(|k| c.put([k, !k], &content(k, 100 * k as usize)));
        assert!(c.get([7, 0]).is_none());
        // one process has it
        assert!(Cache::open(&p, 5, LIMIT).is_err());
        drop(c);
        let mut c = Cache::open(&p, 5, LIMIT).unwrap();
        assert_eq!(c.len(), 40);
        assert!((0..40).all(|k| c.get([k, !k]) == Some(content(k, 100 * k as usize))));
        drop(c);
        assert_eq!(Cache::open(&p, 6, LIMIT).unwrap().len(), 0);
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn a_damaged_record_is_not_given_and_a_cut_one_ends_the_file() {
        let p = file("damage");
        let mut c = Cache::open(&p, 1, LIMIT).unwrap();
        (0..4).for_each(|k| c.put([k, k], &content(k, 1000)));
        let end = c.bytes();
        drop(c);
        let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        // in the second one's content; and the last one is cut short
        f.seek_write(&[0xEE; 3], HEAD + (RECORD + 1000) + RECORD + 500).unwrap();
        f.set_len(end - 1).unwrap();
        drop(f);
        let mut c = Cache::open(&p, 1, LIMIT).unwrap();
        assert_eq!((c.get([0, 0]).is_some(), c.get([1, 1]), c.get([2, 2]).is_some(), c.get([3, 3])), (true, None, true, None));
        assert_eq!(c.failed, 1);
        // both are made anew
        c.put([1, 1], &content(1, 1000));
        c.put([3, 3], &content(3, 1000));
        drop(c);
        let mut c = Cache::open(&p, 1, LIMIT).unwrap();
        assert!((0..4).all(|k| c.get([k, k]) == Some(content(k, 1000))));
        drop(c);
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn it_does_not_grow_over_its_limit_and_keeps_what_is_used() {
        let p = file("limit");
        let limit = 100_000;
        let mut c = Cache::open(&p, 1, limit).unwrap();
        (0..60).for_each(|k| c.put([k, 0], &content(k, 1500)));
        drop(c);
        let mut c = Cache::open(&p, 1, limit).unwrap();
        // (two old ones are used by this start)
        assert!(c.get([3, 0]).is_some() && c.get([9, 0]).is_some());
        for k in 100..140 {
            c.put([k, 0], &content(k, 1500));
            assert!(c.bytes() <= limit && std::fs::metadata(&p).unwrap().len() <= limit);
        }
        assert!([3, 9, 139].iter().all(|k| c.get([*k, 0]) == Some(content(*k, 1500))));
        assert!(c.get([0, 0]).is_none());
        let n = c.len();
        drop(c);
        assert_eq!(Cache::open(&p, 1, limit).unwrap().len(), n);
        // nothing takes all of it
        let mut c = Cache::open(&p, 1, limit).unwrap();
        c.put([999, 0], &content(1, 50_000));
        assert!(c.get([999, 0]).is_none() && c.len() == n);
        drop(c);
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn a_hash_tells_where_one_part_ends() {
        let key = |parts: &[&[u8]]| {
            let mut h = Hasher::new(0);
            parts.iter().for_each(|p| h.bytes(p));
            h.key()
        };
        assert_eq!(key(&[b"abc", b"d"]), key(&[b"abc", b"d"]));
        assert_ne!(key(&[b"abc", b"d"]), key(&[b"ab", b"cd"]));
        assert_ne!(key(&[&[0; 16]]), key(&[&[0; 17]]));
        assert_ne!(key(&[&[0; 16]]), key(&[&[0; 32]]));
    }
}
