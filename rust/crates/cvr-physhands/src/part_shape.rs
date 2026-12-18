//! THE EXACT SHAPE OF A LOOSE THING: grips/CyberpunkVR_WeaponShapes.bin, made by tools/weapon_shapes (C++) from the game's
//! weapon meshes -- one closed concave mesh each (a trigger guard is a hole), its volume, centre of mass and inertia.
//! Read here by the mesh's depot path's hash; a gun is its mesh components' shapes put together (`Compound`), asked for
//! the nearest surface to a point: the spheres of a hand against it (hand_contact.rs).
use std::collections::HashMap;
use std::sync::Arc;

pub type V3 = [f32; 3];
pub type Q = [f32; 4];

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn scale(a: V3, k: f32) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
pub fn qrot(q: Q, v: V3) -> V3 {
    let t = scale(cross([q[0], q[1], q[2]], v), 2.0);
    add(add(v, scale(t, q[3])), cross([q[0], q[1], q[2]], t))
}
fn qconj(q: Q) -> Q {
    [-q[0], -q[1], -q[2], q[3]]
}

struct Node {
    lo: V3,
    hi: V3,
    /// a leaf's first triangle and count; an inner node's right child (the left one follows it) and 0
    a: u32,
    n: u32,
}
/// One mesh's closed shape, in the mesh's own frame.
pub struct Part {
    pub verts: Vec<V3>,
    tris: Vec<[u32; 3]>,
    normals: Vec<V3>,
    /// the corners' normals weighted by the faces' angles, and each triangle's edges' (ab, bc, ca): which side of the
    /// surface a point is on, when the nearest of it is a corner or an edge (Baerentzen and Aanaes)
    corner: Vec<V3>,
    edge: Vec<[V3; 3]>,
    nodes: Vec<Node>,
    /// m^3, the centre of mass, and the inertia per unit mass about it (xx yy zz xy xz yz)
    pub volume: f32,
    pub com: V3,
    pub inertia: [f32; 6],
    /// the farthest points along 26 directions
    pub support: Vec<V3>,
    pub lo: V3,
    pub hi: V3,
}

struct R<'a>(&'a [u8], usize);
impl R<'_> {
    fn u16(&mut self) -> Option<u16> {
        let b = self.0.get(self.1..self.1 + 2)?;
        self.1 += 2;
        Some(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        let b = self.0.get(self.1..self.1 + 4)?;
        self.1 += 4;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from(self.u32()?) | (u64::from(self.u32()?) << 32))
    }
    fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits).filter(|v| v.is_finite())
    }
    fn v3(&mut self) -> Option<V3> {
        Some([self.f32()?, self.f32()?, self.f32()?])
    }
}

impl Part {
    fn parse(b: &[u8]) -> Option<Part> {
        let mut r = R(b, 0);
        let (lo, step) = (r.v3()?, r.v3()?);
        let volume = r.f32()?;
        let com = r.v3()?;
        let mut inertia = [0.0; 6];
        for k in &mut inertia {
            *k = r.f32()?;
        }
        let support: Vec<V3> = (0..26).map(|_| r.v3()).collect::<Option<_>>()?;
        let (nv, nt) = (usize::from(r.u16()?), usize::from(r.u16()?));
        let mut verts = Vec::with_capacity(nv);
        for _ in 0..nv {
            let q = [r.u16()?, r.u16()?, r.u16()?];
            verts.push([0, 1, 2].map(|k| lo[k] + step[k] * f32::from(q[k])));
        }
        let mut tris = Vec::with_capacity(nt);
        for _ in 0..nt {
            let t = [r.u16()?, r.u16()?, r.u16()?].map(u32::from);
            if t.iter().any(|i| *i as usize >= nv) {
                return None;
            }
            tris.push(t);
        }
        Part::build(verts, tris, volume, com, inertia, support)
    }
    fn build(verts: Vec<V3>, mut tris: Vec<[u32; 3]>, volume: f32, com: V3, inertia: [f32; 6], support: Vec<V3>) -> Option<Part> {
        if tris.is_empty() {
            return None;
        }
        let mut nodes = Vec::with_capacity(tris.len());
        let n = tris.len();
        split(&verts, &mut tris, 0, n, &mut nodes);
        let unit = |v: [f64; 3]| {
            let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if l > 1e-30 { v.map(|x| x / l) } else { [0.0; 3] }
        };
        let d3 = |a: V3, b: V3| [0, 1, 2].map(|k| f64::from(a[k]) - f64::from(b[k]));
        let cr = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
        let normals64: Vec<[f64; 3]> = tris
            .iter()
            .map(|t| {
                let [a, b, c] = t.map(|i| verts[i as usize]);
                unit(cr(d3(b, a), d3(c, a)))
            })
            .collect();
        let mut corner = vec![[0.0f64; 3]; verts.len()];
        let mut sides: HashMap<(u32, u32), [f64; 3]> = HashMap::with_capacity(tris.len() * 2);
        for (t, n) in tris.iter().zip(&normals64) {
            for k in 0..3 {
                let (i, j, l) = (t[k], t[(k + 1) % 3], t[(k + 2) % 3]);
                let (u, w) = (unit(d3(verts[j as usize], verts[i as usize])), unit(d3(verts[l as usize], verts[i as usize])));
                let angle = (u[0] * w[0] + u[1] * w[1] + u[2] * w[2]).clamp(-1.0, 1.0).acos();
                let s = sides.entry((i.min(j), i.max(j))).or_default();
                for a in 0..3 {
                    corner[i as usize][a] += angle * n[a];
                    s[a] += n[a];
                }
            }
        }
        let f = |v: [f64; 3]| unit(v).map(|x| x as f32);
        let edge = tris.iter().map(|t| [0, 1, 2].map(|k| f(sides[&(t[k].min(t[(k + 1) % 3]), t[k].max(t[(k + 1) % 3]))]))).collect();
        let corner = corner.into_iter().map(f).collect();
        let normals = normals64.into_iter().map(|n| n.map(|x| x as f32)).collect();
        let (lo, hi) = (nodes[0].lo, nodes[0].hi);
        Some(Part { verts, tris, normals, corner, edge, nodes, volume, com, inertia, support, lo, hi })
    }
    /// The nearest surface point within `within` of p: the point, the direction from the surface out to where the
    /// surface faces p (the outward normal at it), and the distance, negative inside.
    pub fn nearest(&self, p: V3, within: f32) -> Option<(V3, V3, f32)> {
        let mut best = within * within;
        let mut at: Option<(V3, usize, Near)> = None;
        let mut stack = [0u32; 48];
        let mut n = 1;
        while n > 0 {
            n -= 1;
            let i = stack[n] as usize;
            let nd = &self.nodes[i];
            if box_d2(nd, p) > best + 1e-12 {
                continue;
            }
            if nd.n > 0 {
                for t in nd.a as usize..(nd.a + nd.n) as usize {
                    let tri = self.tris[t].map(|k| self.verts[k as usize]);
                    let (q, near) = closest(p, tri);
                    let d = sub(p, q);
                    let d2 = dot(d, d);
                    if d2 < best || (at.is_none() && d2 <= best) {
                        best = d2;
                        at = Some((q, t, near));
                    }
                }
            } else if n + 2 <= stack.len() {
                let (l, r) = (i as u32 + 1, nd.a);
                // the nearer child last, so it is taken first
                if box_d2(&self.nodes[l as usize], p) < box_d2(&self.nodes[r as usize], p) {
                    (stack[n], stack[n + 1]) = (r, l);
                } else {
                    (stack[n], stack[n + 1]) = (l, r);
                }
                n += 2;
            }
        }
        let (q, t, near) = at?;
        let d = sub(p, q);
        let l = dot(d, d).sqrt();
        let nm = match near {
            Near::Face => self.normals[t],
            Near::Edge(k) => self.edge[t][k],
            Near::Corner(k) => self.corner[self.tris[t][k] as usize],
        };
        let side = if dot(d, nm) < 0.0 { -1.0 } else { 1.0 };
        let dir = if l > 1e-5 { scale(d, side / l) } else { nm };
        Some((q, dir, side * l))
    }
    #[cfg(test)]
    fn open_edges(&self) -> usize {
        let mut e: HashMap<(u32, u32), i32> = HashMap::new();
        for t in &self.tris {
            for k in 0..3 {
                let (a, b) = (t[k], t[(k + 1) % 3]);
                *e.entry((a.min(b), a.max(b))).or_default() += if a < b { 1 } else { -1 };
            }
        }
        e.values().filter(|v| **v != 0).count()
    }
}
fn box_d2(n: &Node, p: V3) -> f32 {
    let mut s = 0.0;
    for k in 0..3 {
        let d = (n.lo[k] - p[k]).max(p[k] - n.hi[k]).max(0.0);
        s += d * d;
    }
    s
}
fn split(v: &[V3], t: &mut [[u32; 3]], from: usize, n: usize, nodes: &mut Vec<Node>) {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    let (mut clo, mut chi) = (lo, hi);
    for f in &t[from..from + n] {
        let mut c = [0.0; 3];
        for i in f {
            let p = v[*i as usize];
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
                c[k] += p[k] / 3.0;
            }
        }
        for k in 0..3 {
            clo[k] = clo[k].min(c[k]);
            chi[k] = chi[k].max(c[k]);
        }
    }
    let i = nodes.len();
    if n <= 4 {
        nodes.push(Node { lo, hi, a: from as u32, n: n as u32 });
        return;
    }
    let ax = (0..3).max_by(|a, b| (chi[*a] - clo[*a]).total_cmp(&(chi[*b] - clo[*b]))).unwrap_or(0);
    let mid = n / 2;
    let key = |f: &[u32; 3]| f.iter().map(|i| v[*i as usize][ax]).sum::<f32>();
    t[from..from + n].select_nth_unstable_by(mid, |a, b| key(a).total_cmp(&key(b)));
    nodes.push(Node { lo, hi, a: 0, n: 0 });
    split(v, t, from, mid, nodes);
    nodes[i].a = nodes.len() as u32;
    split(v, t, from + mid, n - mid, nodes);
}
#[derive(Clone, Copy, Debug)]
enum Near {
    Face,
    Edge(usize),
    Corner(usize),
}
/// The closest point of a triangle to p, and what of the triangle it is on (Ericson).
fn closest(p: V3, [a, b, c]: [V3; 3]) -> (V3, Near) {
    let (ab, ac, ap) = (sub(b, a), sub(c, a), sub(p, a));
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, Near::Corner(0));
    }
    let bp = sub(p, b);
    let (d3, d4) = (dot(ab, bp), dot(ac, bp));
    if d3 >= 0.0 && d4 <= d3 {
        return (b, Near::Corner(1));
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return (add(a, scale(ab, d1 / (d1 - d3).max(1e-20))), Near::Edge(0));
    }
    let cp = sub(p, c);
    let (d5, d6) = (dot(ab, cp), dot(ac, cp));
    if d6 >= 0.0 && d5 <= d6 {
        return (c, Near::Corner(2));
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return (add(a, scale(ac, d2 / (d2 - d6).max(1e-20))), Near::Edge(2));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
        return (add(b, scale(sub(c, b), (d4 - d3) / ((d4 - d3) + (d5 - d6)).max(1e-20))), Near::Edge(1));
    }
    let k = 1.0 / (va + vb + vc).max(1e-30);
    (add(a, add(scale(ab, vb * k), scale(ac, vc * k))), Near::Face)
}

/// The file: where each mesh's record is.
pub struct Library {
    bytes: Vec<u8>,
    at: HashMap<u64, (usize, usize)>,
    made: HashMap<u64, Option<Arc<Part>>>,
}
impl Library {
    pub fn new(bytes: Vec<u8>) -> Option<Library> {
        let mut r = R(&bytes, 0);
        if r.u32()? != u32::from_le_bytes(*b"CVRW") || r.u32()? != 1 {
            return None;
        }
        let n = r.u32()? as usize;
        let mut at = HashMap::with_capacity(n);
        for _ in 0..n {
            let (h, o, l) = (r.u64()?, r.u32()? as usize, r.u32()? as usize);
            if o.checked_add(l)? > bytes.len() {
                return None;
            }
            at.insert(h, (o, l));
        }
        Some(Library { bytes, at, made: HashMap::new() })
    }
    /// The shape of the mesh with that depot path's hash (FNV-1a 64).
    pub fn part(&mut self, hash: u64) -> Option<Arc<Part>> {
        if let Some(p) = self.made.get(&hash) {
            return p.clone();
        }
        let p = self.at.get(&hash).and_then(|(o, l)| Part::parse(&self.bytes[*o..*o + *l])).map(Arc::new);
        self.made.insert(hash, p.clone());
        p
    }
    /// Non-blocking cache lookup: `Some(Some(p))` ready, `Some(None)` known-absent/failed, `None` not built yet.
    pub fn part_cached(&self, hash: u64) -> Option<Option<Arc<Part>>> {
        if let Some(p) = self.made.get(&hash) {
            return Some(p.clone());
        }
        if !self.at.contains_key(&hash) {
            return Some(None);
        }
        None
    }
    /// Raw record slice cloned for off-thread `Part::parse` without holding any lock during BVH construction.
    pub fn record_bytes(&self, hash: u64) -> Option<Vec<u8>> {
        self.at.get(&hash).map(|&(o, l)| self.bytes[o..o + l].to_vec())
    }
    /// Build a `Part` from raw record bytes (pure CPU, safe on any background worker thread).
    pub fn parse_record(bytes: &[u8]) -> Option<Arc<Part>> {
        Part::parse(bytes).map(Arc::new)
    }
    /// Store a background-built `Part` into the library cache.
    pub fn insert_built(&mut self, hash: u64, part: Option<Arc<Part>>) {
        self.made.insert(hash, part);
    }
    pub fn len(&self) -> usize {
        self.at.len()
    }
    pub fn is_empty(&self) -> bool {
        self.at.is_empty()
    }
}

/// A loose thing: its parts, each at its place in the thing's frame.
#[derive(Clone, Default)]
pub struct Compound {
    pub parts: Vec<(Arc<Part>, V3, Q)>,
}
impl Compound {
    pub fn nearest(&self, p: V3, within: f32) -> Option<(V3, V3, f32)> {
        let mut best: Option<(V3, V3, f32)> = None;
        for (part, at, q) in &self.parts {
            let l = qrot(qconj(*q), sub(p, *at));
            let d: f32 = (0..3).map(|k| (part.lo[k] - l[k]).max(l[k] - part.hi[k]).max(0.0)).map(|v| v * v).sum();
            if d > within * within {
                continue;
            }
            if let Some((c, n, dist)) = part.nearest(l, within) {
                if best.as_ref().is_none_or(|b| dist < b.2) {
                    best = Some((add(qrot(*q, c), *at), qrot(*q, n), dist));
                }
            }
        }
        best
    }
    /// The volume, the centre of mass and the inertia tensor per unit mass about it, of one density.
    pub fn mass(&self) -> Option<(f64, [f64; 3], [[f64; 3]; 3])> {
        let vol: f64 = self.parts.iter().map(|p| f64::from(p.0.volume)).sum();
        if vol < 1e-9 {
            return None;
        }
        let coms: Vec<[f64; 3]> = self.parts.iter().map(|(p, at, q)| add(qrot(*q, p.com), *at).map(f64::from)).collect();
        let mut com = [0.0; 3];
        for ((p, _, _), c) in self.parts.iter().zip(&coms) {
            for k in 0..3 {
                com[k] += c[k] * f64::from(p.volume) / vol;
            }
        }
        let mut out = [[0.0; 3]; 3];
        for ((p, _, q), c) in self.parts.iter().zip(&coms) {
            let w = f64::from(p.volume) / vol;
            let i = p.inertia.map(f64::from);
            let m = [[i[0], i[3], i[4]], [i[3], i[1], i[5]], [i[4], i[5], i[2]]];
            let own = crate::loose_body::to_world(q.map(f64::from), &m);
            let d = [0, 1, 2].map(|k| c[k] - com[k]);
            let dd: f64 = d.iter().map(|x| x * x).sum();
            for a in 0..3 {
                for b in 0..3 {
                    out[a][b] += w * (own[a][b] + if a == b { dd } else { 0.0 } - d[a] * d[b]);
                }
            }
        }
        Some((vol, com, out))
    }
    /// Its extreme points along 26 directions.
    pub fn extremes(&self) -> Vec<V3> {
        let all: Vec<V3> = self.parts.iter().flat_map(|(p, at, q)| p.support.iter().map(|s| add(qrot(*q, *s), *at))).collect();
        let mut out: Vec<V3> = Vec::new();
        for x in [-1.0f32, 0.0, 1.0] {
            for y in [-1.0f32, 0.0, 1.0] {
                for z in [-1.0f32, 0.0, 1.0] {
                    if x == 0.0 && y == 0.0 && z == 0.0 {
                        continue;
                    }
                    let best = all.iter().copied().max_by(|a, b| dot(*a, [x, y, z]).total_cmp(&dot(*b, [x, y, z])));
                    if let Some(b) = best.filter(|b| !out.iter().any(|o| dot(sub(*o, *b), sub(*o, *b)) < 0.01 * 0.01)) {
                        out.push(b);
                    }
                }
            }
        }
        out
    }
}

/// FNV-1a 64 of a depot path, as the engine hashes resources (lower case, backslashes).
pub fn depot_hash(path: &str) -> u64 {
    path.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    pub fn file() -> Library {
        let b = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../mods/config/CyberpunkVR_WeaponShapes.bin")).expect("the shipped file");
        Library::new(b).expect("its header")
    }
    pub const UNITY: &str = r"base\weapons\firearms\handgun\constitutional_unity\entities\meshes\w_handgun__constitutional_unity__base1_01.mesh";
    #[test]
    fn every_shape_is_closed_and_has_a_mass() {
        let mut l = file();
        let all: Vec<u64> = l.at.keys().copied().collect();
        assert!(all.len() > 350);
        for h in all {
            let p = l.part(h).unwrap_or_else(|| panic!("{h:#x} does not parse"));
            assert_eq!(p.open_edges(), 0, "{h:#x} is open");
            assert!(p.volume > 0.0 && p.inertia[0] > 0.0);
            let v: f32 = p.tris.iter().map(|t| { let [a, b, c] = t.map(|i| p.verts[i as usize]); dot(a, cross(b, c)) / 6.0 }).sum();
            assert!(v > 0.0, "{h:#x} faces inward");
        }
    }
    #[test]
    fn the_unitys_trigger_guard_is_a_hole() {
        let p = file().part(depot_hash(UNITY)).expect("the Unity");
        // the middle of the guard, ahead of the trigger
        let (_, _, d) = p.nearest([0.0, 0.082, -0.012], 0.05).expect("near");
        assert!(d > 0.009, "{d}");
        // the guard's bow under it and the frame over it are solid
        assert!(p.nearest([0.0, 0.082, -0.0352], 0.05).unwrap().2 < 0.0015);
        assert!(p.nearest([0.0, 0.082, 0.02], 0.05).unwrap().2 < 0.0);
        // the slide's top, and the normal there
        let (c, n, d) = p.nearest([0.0, 0.14, 0.06], 0.05).unwrap();
        assert!(d > 0.005 && d < 0.02 && n[2] > 0.95, "{c:?} {n:?} {d}");
    }
    #[test]
    fn the_nearest_point_is_the_brute_force_one() {
        let p = file().part(depot_hash(UNITY)).unwrap();
        let mut s = 12345u32;
        let mut rnd = || {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 8) as f32 / (1u32 << 24) as f32
        };
        for _ in 0..300 {
            let x = [0, 1, 2].map(|k| p.lo[k] - 0.01 + (p.hi[k] - p.lo[k] + 0.02) * rnd());
            let brute = p.tris.iter().map(|t| { let d = sub(x, closest(x, t.map(|i| p.verts[i as usize])).0); dot(d, d) }).fold(f32::MAX, f32::min).sqrt();
            let (_, _, d) = p.nearest(x, 0.2).unwrap();
            assert!((d.abs() - brute).abs() < 2e-5, "{d} {brute}");
            // the winding number says which side
            let mut w = 0.0f64;
            for t in &p.tris {
                let [a, b, c] = t.map(|i| sub(p.verts[i as usize], x).map(f64::from));
                let l = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
                let dt = |u: [f64; 3], v: [f64; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
                let det = a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0]) + a[2] * (b[0] * c[1] - b[1] * c[0]);
                w += 2.0 * det.atan2(l(a) * l(b) * l(c) + dt(a, b) * l(c) + dt(b, c) * l(a) + dt(c, a) * l(b));
            }
            let inside = w / (4.0 * std::f64::consts::PI) > 0.5;
            if brute > 3e-4 {
                assert_eq!(d < 0.0, inside, "{x:?} {d} {w}");
            }
        }
    }
}
