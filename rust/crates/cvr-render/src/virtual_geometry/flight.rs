//! The flight recorder (CyberpunkVR_VirtualGeometryFlight 1): in the main view's scene stages the GPU itself writes the
//! number of every draw it starts and of every one it is through with. When the device is lost, what it was drawing is
//! written to log/vg_flight.txt: the engine's own report names a pass of hundreds of draws at best.

use core::cell::Cell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};
use std::sync::OnceLock;

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;

/// 1: on (takes effect with the next frame; its buffers stay); 2: the file is written once as if the device was lost;
/// 3: the device is lost (ID3D12Device5::RemoveDevice, the recorder's own test: the game ends);
/// 4: the driver's binaries of the pipelines go to log/vg_blobs;
/// 5: on, and every draw waits for the one before it: the one that never ends is the culprit, not one of thirty.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryFlight: AtomicU32 = AtomicU32::new(0);

const LISTS: usize = 1024;
const DRAWS: usize = 1 << 16;

/// The batch a draw belongs to, as the engine had it in memory.
#[derive(Clone, Copy, Default)]
pub struct Batch {
    pub stage: u32,
    pub packet: [u64; 2],
    pub record: [u64; 8],
    pub plain: u32,
    pub skinned: u32,
    pub planned: bool,
    /// The first skinned instance whose pose is not where one can be, and its last 16 bytes.
    pub bad: Option<(u32, [u32; 4])>,
    pub first: [u32; 16],
    pub pose_bytes: u32,
}
#[derive(Clone, Copy)]
struct Draw {
    id: u32,
    list: usize,
    pso: usize,
    args: [u32; 5],
    ib: D3D12_INDEX_BUFFER_VIEW,
    vb: [D3D12_VERTEX_BUFFER_VIEW; 8],
    /// Of the vertex stage, then of the pixel stage.
    tables: [u64; 36],
    frame: u64,
    /// The descriptor of the joints' matrices: its GPU handle and which one it was a copy of when the draw was recorded.
    poses: (u64, u64),
    batch: Batch,
    /// The render targets' and the depth's descriptors, both eyes' viewports, the node (RVA).
    targets: ([usize; 8], usize),
    views: [[u32; 4]; 2],
    node: usize,
    /// The engine's list of packets it is of (`listed`) and the stencil reference.
    of: (u32, u32),
    stencil: u32,
}
thread_local! {
    static OF: Cell<(u32, u32)> = const { Cell::new((u32::MAX, 0)) };
}
/// sub_1434EEE80 is about to record the packets of one of the engine's lists: ten a stage, one for each plane a proxy may be
/// on. `arguments`: the record's (its first word: the node's).
///
/// # Safety
/// The engine's arguments.
pub unsafe fn listed(arguments: *const u8, list: u64) {
    if !on() || arguments.is_null() {
        return;
    }
    let of = |at: usize| cvr_engine::code::read::<usize>(at).filter(|p| *p != 0);
    let first = of(arguments as usize).and_then(|a| of(a + 24)).and_then(|v| of(v + 11328));
    let flags = cvr_engine::code::read::<u32>(arguments as usize + 20).unwrap_or(0);
    OF.set((first.map_or(u32::MAX, |f| ((list as usize).wrapping_sub(f + 64) / 448) as u32), flags));
}
/// Lists given to a queue, in their order: which, and the number the next draw would have had then.
static GIVEN: std::sync::Mutex<Vec<(usize, u32)>> = std::sync::Mutex::new(Vec::new());
/// # Safety
/// The queue's own arguments.
pub unsafe fn given(count: u32, lists: *const *mut c_void) {
    if !on() || count == 0 {
        return;
    }
    let mut given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    let next = NEXT.load(Relaxed);
    given.extend(core::slice::from_raw_parts(lists, count as usize).iter().map(|l| (*l as usize, next)));
}
struct Recorder {
    va: u64,
    data: *const AtomicU32,
    draws: Box<[std::sync::Mutex<Option<Draw>>]>,
    _resource: ID3D12Resource,
}
// SAFETY: `data` points to mapped readback memory alive as long as `_resource`, and each `draws` slot is synchronized by its Mutex.
unsafe impl Send for Recorder {}
// SAFETY: as above.
unsafe impl Sync for Recorder {}
static RECORDER: OnceLock<Option<Recorder>> = OnceLock::new();
static NEXT: AtomicU32 = AtomicU32::new(1);
static SLOTS: [AtomicUsize; LISTS] = [const { AtomicUsize::new(0) }; LISTS];
thread_local! {
    static BATCH: Cell<Batch> = const { Cell::new(Batch { stage: 0, packet: [0; 2], record: [0; 8], plain: 0, skinned: 0, planned: false, bad: None, first: [0; 16], pose_bytes: 0 }) };
}

#[inline]
pub fn on() -> bool {
    CyberpunkVR_VirtualGeometryFlight.load(Relaxed) != 0
}
/// The batch this thread is about to draw.
pub fn batch(b: Batch) {
    BATCH.with(|c| c.set(b));
}

unsafe fn create() -> Option<Recorder> {
    let raw = crate::device_creation::game_objects::game_device();
    let device = ID3D12Device::from_raw_borrowed(&raw)?.clone();
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: (LISTS * 8) as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut resource: Option<ID3D12Resource> = None;
    device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut resource).ok()?;
    let resource = resource?;
    let mut data: *mut c_void = core::ptr::null_mut();
    resource.Map(0, None, Some(&mut data)).ok()?;
    // A lost device signals every fence with its last value: the thread that waits for one is awake before the engine has
    // seen an error and its crash handler has stopped the process' threads (one that looked every 50 ms never wrote).
    let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
    let lost = windows_sys::Win32::System::Threading::CreateEventW(core::ptr::null(), 1, 0, core::ptr::null());
    fence.SetEventOnCompletion(u64::MAX, windows::Win32::Foundation::HANDLE(lost)).ok()?;
    let (device, fence, lost) = (device.into_raw() as usize, fence.into_raw() as usize, lost as usize);
    let _ = std::thread::Builder::new().name("cvr-vg-flight".into()).spawn(move || {
        use windows_sys::Win32::System::Threading::*;
        let (raw, _fence) = (device as *mut c_void, fence);
        // SAFETY: this thread's own priority; an event, a device and a fence nobody gives back.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            WaitForSingleObject(lost as _, INFINITE);
            let Some(device) = ID3D12Device::from_raw_borrowed(&raw) else { return };
            let why = device.GetDeviceRemovedReason().err().map_or("no reason".into(), |e| format!("{:X}", e.code().0));
            if let Some(Some(r)) = RECORDER.get() {
                write(r, &why);
            }
        }
    });
    Some(Recorder {
        va: resource.GetGPUVirtualAddress(),
        data: data.cast(),
        draws: (0..DRAWS).map(|_| std::sync::Mutex::new(None)).collect(),
        _resource: resource,
    })
}

fn slot(list: usize) -> Option<usize> {
    let start = (list >> 4).wrapping_mul(0x9E37_79B1) >> 7;
    (0..LISTS).map(|i| (start + i) % LISTS).find(|&i| {
        let held = SLOTS[i].load(Relaxed);
        held == list || (held == 0 && SLOTS[i].compare_exchange(0, list, Relaxed, Relaxed).map_or_else(|now| now == list, |_| true))
    })
}

/// The list's next draw, with what the engine bound for it.
///
/// # Safety
/// A list this thread records; `barrier` is its ResourceBarrier below the port's own hooks.
pub unsafe fn draw(list: *mut c_void, pso: usize, args: &[u32; 5], ib: &D3D12_INDEX_BUFFER_VIEW, vb: &[D3D12_VERTEX_BUFFER_VIEW], tables: &[u64], barrier: usize, root: usize, heaps: &[usize]) {
    let Some(r) = RECORDER.get_or_init(|| create()).as_ref() else { return };
    if CyberpunkVR_VirtualGeometryFlight.compare_exchange(2, 1, Relaxed, Relaxed).is_ok() {
        write(r, "asked for");
    }
    if CyberpunkVR_VirtualGeometryFlight.compare_exchange(3, 1, Relaxed, Relaxed).is_ok() {
        let raw = crate::device_creation::game_objects::game_device();
        if let Some(Ok(device)) = ID3D12Device::from_raw_borrowed(&raw).map(|d| d.cast::<ID3D12Device5>()) {
            device.RemoveDevice();
        }
    }
    let Some(slot) = slot(list as usize) else { return };
    let id = NEXT.fetch_add(1, Relaxed);
    let mut d = Draw { id, list: list as usize, pso, args: *args, ib: *ib, vb: Default::default(), tables: core::array::from_fn(|i| tables.get(i).copied().unwrap_or(0)), frame: crate::engine_single_pass::frame(), poses: (0, 0), batch: BATCH.with(Cell::get), targets: ([0; 8], 0), views: Default::default(), node: 0, of: OF.get(), stencil: crate::single_pass::stencil_of(list) };
    let (targets, depth) = crate::single_pass::targets_of(list);
    d.targets.0.iter_mut().zip(targets).for_each(|(to, t)| *to = t);
    d.targets.1 = depth;
    d.views = crate::single_pass::eye_views(list).unwrap_or_default();
    d.node = crate::render_tls::current_node_work().wrapping_sub(crate::stereo_shared::g_exe_base as usize);
    super::heap_shadow::follow(heaps);
    if d.batch.skinned != 0 {
        if let Some((table, at)) = pose_place(root) {
            let handle = tables.get(table).map_or(0, |t| t + at * super::heap_shadow::descriptor_stride());
            if let Some(source) = super::heap_shadow::uses(handle, id, slot) {
                d.poses = (handle, source);
            }
        }
    }
    // the first view of each of the vertex stage's tables
    for &t in &tables[..tables.len().min(11)] {
        super::heap_shadow::uses(t, id, slot);
    }
    let n = vb.len().min(8);
    d.vb[..n].copy_from_slice(&vb[..n]);
    *r.draws[id as usize % DRAWS].lock().unwrap_or_else(|e| e.into_inner()) = Some(d);
    for v in d.vb[4..n.max(4)].iter().filter(|v| v.BufferLocation != 0 && v.SizeInBytes >= 1 << 21) {
        reused(r, v.BufferLocation, slot, id);
    }
    let at = r.va + slot as u64 * 8;
    let writes = [D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at, Value: id }, D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at + 4, Value: id }];
    let modes = [D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN, D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT];
    let _own = cvr_host::probe::Internal::new();
    if CyberpunkVR_VirtualGeometryFlight.load(Relaxed) == 5 && barrier != 0 {
        let all = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
        // a UAV barrier of no resource: for all there are
        let f: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RESOURCE_BARRIER) = core::mem::transmute(barrier);
        f(list, 1, &all);
    }
    // ID3D12GraphicsCommandList2::WriteBufferImmediate
    let f: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_WRITEBUFFERIMMEDIATE_PARAMETER, *const D3D12_WRITEBUFFERIMMEDIATE_MODE) =
        core::mem::transmute(*(*(list as *const *const usize)).add(66));
    f(list, 2, writes.as_ptr(), modes.as_ptr());
}

fn write(r: &Recorder, why: &str) {
    use std::fmt::Write;
    let mut pipelines = std::collections::BTreeSet::new();
    let mut out = format!("device lost: {why}; {} draws recorded\n", NEXT.load(Relaxed) - 1);
    // SAFETY: the mapped buffer; its memory is the process' own.
    let last = (0..LISTS * 2).map(|i| unsafe { (*r.data.add(i)).load(Relaxed) }).max().unwrap_or(0);
    let _ = writeln!(out, "the last draw the GPU began: {last}; {} lists", SLOTS.iter().filter(|s| s.load(Relaxed) != 0).count());
    for i in 0..LISTS {
        // SAFETY: the mapped buffer; its memory is the process' own.
        let (started, through) = unsafe { ((*r.data.add(i * 2)).load(Relaxed), (*r.data.add(i * 2 + 1)).load(Relaxed)) };
        let list = SLOTS[i].load(Relaxed);
        if list == 0 || started == through {
            continue;
        }
        let _ = writeln!(out, "\nlist {list:X}: started {started}, everything before {through} is through");
        for id in through..=started {
            let Some(d) = r.draws[id as usize % DRAWS].try_lock().ok().and_then(|g| *g).filter(|d| d.id == id && d.list == list) else { continue };
            let b = &d.batch;
            let _ = writeln!(
                out,
                "  draw {id} pso {:X} args {:?} ib {:X}+{} planned {} stage {} packet {:X} {:X} record {:X?} plain {} skinned {} bad {:X?} pose bytes {} first {:X?}",
                d.pso, d.args, d.ib.BufferLocation, d.ib.SizeInBytes, b.planned, b.stage, b.packet[0], b.packet[1], b.record, b.plain, b.skinned, b.bad, b.pose_bytes, b.first
            );
            let _ = writeln!(out, "    vertex tables {:X?}", &d.tables[..18]);
            if d.poses.0 != 0 {
                let now = super::heap_shadow::now(d.poses.0).unwrap_or_default();
                let _ = writeln!(out, "    poses at {:X}: a copy of {:X} when recorded, {}", d.poses.0, d.poses.1, if now == d.poses.1 { "the same now".into() } else { format!("of {now:X} NOW") });
            }
            pipelines.insert(d.pso);
            for (n, v) in d.vb.iter().enumerate().filter(|(_, v)| v.BufferLocation != 0) {
                let _ = writeln!(out, "    vb{n} {:X}+{} stride {}", v.BufferLocation, v.SizeInBytes, v.StrideInBytes);
            }
        }
    }
    // Every frame's tables have the descriptor anew: is it one and the same?
    let mut poses = std::collections::BTreeMap::<u64, (u32, u32, u32)>::new();
    for d in r.draws.iter().filter_map(|m| m.try_lock().ok().and_then(|g| *g)).filter(|d| d.poses.0 != 0) {
        let e = poses.entry(d.poses.1).or_insert((0, d.id, d.id));
        *e = (e.0 + 1, e.1.min(d.id), e.2.max(d.id));
    }
    let _ = writeln!(out, "\ndescriptors of the poses, as recorded:");
    for (source, (n, first, last)) in &poses {
        let _ = writeln!(out, "  a copy of {source:X}: {n} draws {first}..{last}");
    }
    out.push_str(&super::heap_shadow::report());
    let path = super::diagnostics::mapping_log_path().with_file_name("vg_flight.txt");
    let _ = std::fs::write(&path, &out);
    // What had no pose lately, whether the GPU is through with it or not: is it usual?
    let mut without = std::collections::BTreeMap::<(usize, u64, u32, u32), (u32, u32, u32)>::new();
    let (mut skinned, mut oldest) = (0, u32::MAX);
    for d in r.draws.iter().filter_map(|m| m.try_lock().ok().and_then(|g| *g)) {
        oldest = oldest.min(d.id);
        skinned += u32::from(d.batch.skinned != 0);
        if d.batch.bad.is_some() {
            let e = without.entry((d.pso, d.batch.record[1], d.args[0], d.batch.stage)).or_insert((0, d.id, d.id));
            *e = (e.0 + 1, e.1.min(d.id), e.2.max(d.id));
        }
    }
    let _ = writeln!(out, "\nsince draw {oldest}: {skinned} skinned draws, without a pose:");
    for ((pso, mesh, indices, stage), (n, first, last)) in &without {
        pipelines.insert(*pso);
        let _ = writeln!(out, "  {n} times pso {pso:X} mesh {mesh:X} indices {indices} stage {stage} draws {first}..{last}");
    }
    let _ = std::fs::write(&path, &out);
    if let Ok(wrong) = WRONG.try_lock() {
        let _ = writeln!(out, "\ntwins' tables: {} kinds of trouble", wrong.len());
        for ((what, which), (n, first)) in wrong.iter() {
            let _ = writeln!(out, "  {n} times {what} {which:X}: {first}");
        }
    }
    if let Ok(all) = REUSED.try_lock() {
        let _ = writeln!(out, "\ninstance buffers used again:");
        let mut last = 0;
        for (buffer, _) in all.keys().filter(|k| core::mem::replace(&mut last, k.0) != k.0) {
            // SAFETY: a registered buffer.
            if let Some((resource, at, size, _)) = unsafe { super::buffers::lookup_engine_buffer(*buffer, 64) } {
                let mut heap = D3D12_HEAP_PROPERTIES::default();
                let mut flags = D3D12_HEAP_FLAGS::default();
                // SAFETY: as above.
                let desc = unsafe {
                    let _ = resource.GetHeapProperties(Some(&mut heap), Some(&mut flags));
                    resource.GetDesc()
                };
                let _ = writeln!(out, "  {buffer:X}: byte {at} of {size}, heap type {} page {} pool {} flags {:X}, resource flags {:X}, {:X}", heap.Type.0, heap.CPUPageProperty.0, heap.MemoryPoolPreference.0, flags.0, desc.Flags.0, resource.as_raw() as usize);
            } else {
                let _ = writeln!(out, "  {buffer:X}: not a buffer the port knows");
            }
        }
        for ((buffer, frames), (n, early, _, example)) in all.iter() {
            let _ = writeln!(out, "  {buffer:X} after {frames} frames: {n} times, {early} before the GPU was through; {example}");
        }
    }
    // This asks for a lock, and by now the thread that has it may stand still for good: what is written so far stays.
    out.push('\n');
    for pso in pipelines {
        let _ = writeln!(out, "pso {pso:X}: {}", crate::single_pass_pipelines::shaders_of(pso));
    }
    let _ = std::fs::write(&path, &out);
    // Last, for the crash handler may end the game any time. Where every draw's instances were: draw, frame, buffer, stride, first, number, whether it is through.
    let mut ring = String::new();
    for d in r.draws.iter().filter_map(|m| m.try_lock().ok().and_then(|g| *g)) {
        if let Some(v) = d.vb[4..].iter().find(|v| v.BufferLocation != 0 && v.SizeInBytes >= 1 << 21) {
            let _ = writeln!(ring, "{},{},{:X},{},{},{},{:X}", d.id, d.frame, v.BufferLocation, v.StrideInBytes, d.args[4], d.args[1], d.list);
        }
    }
    let _ = std::fs::write(path.with_file_name("vg_flight_ring.csv"), ring);
    let mut tables = String::new();
    for d in r.draws.iter().filter_map(|m| m.try_lock().ok().and_then(|g| *g)) {
        let _ = write!(tables, "{},{},{:X},{}", d.id, d.frame, d.list, d.batch.skinned);
        for t in &d.tables[..18] {
            let _ = write!(tables, ",{t:X}");
        }
        tables.push('\n');
    }
    let _ = std::fs::write(path.with_file_name("vg_flight_tables.csv"), tables);
    if why == "asked for" {
        // Everything a draw was made with, frame by frame: what could share one command (tools/virtual_geometry/groups.py).
        let mut draws = String::from("draw,frame,list,stage,pso,packet0,packet1,record0,mesh,indices,plain,skinned,instances,first,ib,targets,depth,views,node,of,flags,stencil,order,vbs,tables\n");
        let given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
        for d in r.draws.iter().filter_map(|m| m.try_lock().ok().and_then(|g| *g)) {
            let _ = write!(draws, "{},{},{:X},{},{:X},{:X},{:X},{:X},{:X},{},{},{},{},{},{:X},", d.id, d.frame, d.list, d.batch.stage, d.pso, d.batch.packet[0], d.batch.packet[1], d.batch.record[0], d.batch.record[1], d.args[0], d.batch.plain, d.batch.skinned, d.args[1], d.args[4], d.ib.BufferLocation);
            d.targets.0.iter().for_each(|t| {
                let _ = write!(draws, "{t:X}|");
            });
            let order = given.iter().position(|g| g.0 == d.list && g.1 > d.id).map_or(-1, |i| i as i64);
            let _ = write!(draws, ",{:X},{},{:X},{},{:X},{},{order},", d.targets.1, d.views.as_flattened().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|"), d.node, d.of.0, d.of.1, d.stencil);
            for v in &d.vb {
                let _ = write!(draws, "{:X}:{}|", v.BufferLocation, v.StrideInBytes);
            }
            draws.push(',');
            for t in d.tables {
                let _ = write!(draws, "{t:X}|");
            }
            draws.push('\n');
        }
        let _ = std::fs::write(path.with_file_name("vg_flight_draws.csv"), draws);
    }
}

/// Where a root has the joints' matrices (t10): the table and the place in it.
fn pose_place(root: usize) -> Option<(usize, u64)> {
    thread_local! {
        static PLACE: Cell<(usize, usize, u64)> = const { Cell::new((0, 0, 0)) };
    }
    let known = PLACE.with(Cell::get);
    if known.0 == root {
        return Some((known.1, known.2));
    }
    let (table, at) = crate::single_pass_pipelines::pose_place(root)?;
    PLACE.with(|p| p.set((root, table, at)));
    Some((table, at))
}
/// Whether the GPU is through with a draw of the list in `slot`.
pub fn through(slot: usize, draw: u32) -> bool {
    // SAFETY: the mapped buffer.
    RECORDER.get().and_then(Option::as_ref).is_none_or(|r| unsafe { (*r.data.add(slot * 2 + 1)).load(Relaxed) } >= draw)
}
pub fn drawn() -> u32 {
    NEXT.load(Relaxed)
}

/// The engine's per-frame instance buffers: the frame that used one last, and its last draw on every list.
struct Used {
    frame: u64,
    lists: Vec<(usize, u32)>,
}
static USED: std::sync::Mutex<std::collections::BTreeMap<u64, Used>> = std::sync::Mutex::new(std::collections::BTreeMap::new());
/// By how many frames lay between two uses of a buffer: how often, how often the GPU was not through with the older one,
/// the most draws' lists it still had to draw then, and an example.
static REUSED: std::sync::Mutex<std::collections::BTreeMap<(u64, u64), (u64, u64, usize, String)>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// A draw reads its instances from `buffer`: when that is the first of a frame, is the GPU through with the frame that
/// had the buffer before? What is written into it now is what those draws would read.
fn reused(r: &Recorder, buffer: u64, slot: usize, id: u32) {
    let now = crate::engine_single_pass::frame();
    let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
    let u = used.entry(buffer).or_insert_with(|| Used { frame: now, lists: Vec::new() });
    if u.frame != now {
        // SAFETY: the mapped buffer.
        let behind: Vec<_> = u.lists.iter().filter(|l| unsafe { (*r.data.add(l.0 * 2 + 1)).load(Relaxed) } < l.1).collect();
        let mut all = REUSED.lock().unwrap_or_else(|e| e.into_inner());
        let e = all.entry((buffer, now - u.frame)).or_insert((0, 0, 0, String::new()));
        e.0 += 1;
        if !behind.is_empty() {
            e.1 += 1;
            if behind.len() > e.2 {
                e.2 = behind.len();
                let l = behind[0];
                // SAFETY: as above.
                let through = unsafe { (*r.data.add(l.0 * 2 + 1)).load(Relaxed) };
                e.3 = format!("frame {now}: {} of {} lists of frame {} not through, one at {through} of {}", behind.len(), u.lists.len(), u.frame, l.1);
            }
        }
        *u = Used { frame: now, lists: Vec::new() };
    }
    match u.lists.iter_mut().find(|l| l.0 == slot) {
        Some(l) => l.1 = l.1.max(id),
        None => u.lists.push((slot, id)),
    }
}

/// What was wrong with the tables of a twin's draws: how often, and the first such draw.
static WRONG: std::sync::Mutex<std::collections::BTreeMap<(&'static str, u64), (u64, String)>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Whether a twin's draw has every table its root signature has, each in a descriptor heap that is set on the list.
///
/// # Safety
/// `heaps` are the list's.
pub unsafe fn check_tables(heaps: &[usize], tables: &[u64], mask: u64, pso: usize) {
    thread_local! {
        static HEAPS: core::cell::RefCell<Vec<(usize, u64, u64)>> = const { core::cell::RefCell::new(Vec::new()) };
    }
    let ranges = HEAPS.with(|known| {
        let mut known = known.borrow_mut();
        let mut of = |heap: usize| {
            if let Some(&(_, from, to)) = known.iter().find(|k| k.0 == heap) {
                return (from, to);
            }
            let raw = heap as *mut c_void;
            let Some(h) = ID3D12DescriptorHeap::from_raw_borrowed(&raw) else { return (0, 0) };
            let desc = h.GetDesc();
            let mut device: Option<ID3D12Device> = None;
            let _ = h.GetDevice(&mut device);
            let step = device.map_or(0, |d| d.GetDescriptorHandleIncrementSize(desc.Type));
            let from = h.GetGPUDescriptorHandleForHeapStart().ptr;
            let range = (from, from + u64::from(desc.NumDescriptors) * u64::from(step));
            known.push((heap, range.0, range.1));
            range
        };
        [heaps.first().map_or((0, 0), |&h| of(h)), heaps.get(1).map_or((0, 0), |&h| of(h))]
    });
    let note = |what: &'static str, which: u64, text: &dyn Fn() -> String| {
        let mut wrong = WRONG.lock().unwrap_or_else(|e| e.into_inner());
        if wrong.len() < 200 || wrong.contains_key(&(what, which)) {
            wrong.entry((what, which)).or_insert_with(|| (0, text())).0 += 1;
        }
    };
    if heaps.is_empty() {
        note("no heap known", 0, &|| format!("pso {pso:X}"));
        return;
    }
    let missing = !mask & ((1 << tables.len().min(38)) - 1);
    if missing != 0 {
        note("tables never set", missing, &|| format!("pso {pso:X}: {missing:X}"));
    }
    for (i, &t) in tables.iter().enumerate().filter(|(i, _)| mask >> i & 1 != 0) {
        if !ranges.iter().any(|r| (r.0..r.1).contains(&t)) {
            note("table outside the heaps", i as u64, &|| format!("pso {pso:X}: {t:X}, heaps {ranges:X?}"));
        }
    }
}

/// A test (0: off): every this many frames the driver is told to act on what it measured so far. It may compile pipelines
/// anew in the background from measurements (D3D12 background processing); Aftermath calls the shaders the GPU stopped in
/// on 2026-12-22 internal ones. If those are such pipelines, this brings the hang sooner.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryRetune: AtomicU32 = AtomicU32::new(0);

/// Once a frame, on the present thread.
pub fn retune() {
    if CyberpunkVR_VirtualGeometryFlight.compare_exchange(4, 1, Relaxed, Relaxed).is_ok() {
        let folder = super::diagnostics::mapping_log_path().with_file_name("vg_blobs");
        let n = crate::single_pass_pipelines::write_driver_blobs(&folder);
        cvr_host::log!("[flight] {n} driver binaries written\n");
    }
    static FRAMES: AtomicU32 = AtomicU32::new(0);
    static SAID: AtomicU32 = AtomicU32::new(0);
    let every = CyberpunkVR_VirtualGeometryRetune.load(Relaxed);
    if every == 0 || FRAMES.fetch_add(1, Relaxed) % every != 0 {
        return;
    }
    let raw = crate::device_creation::game_objects::game_device();
    // SAFETY: the game's device.
    unsafe {
        let Some(Ok(device)) = ID3D12Device::from_raw_borrowed(&raw).map(|d| d.cast::<ID3D12Device6>()) else { return };
        let mut more = windows::core::BOOL(0);
        let done = device.SetBackgroundProcessingMode(
            D3D12_BACKGROUND_PROCESSING_MODE_ALLOW_INTRUSIVE_MEASUREMENTS,
            D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS,
            None,
            Some(&mut more),
        );
        if SAID.fetch_add(1, Relaxed) < 40 {
            let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
            let _ = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS6, (&raw mut o).cast(), core::mem::size_of_val(&o) as u32);
            cvr_host::log!("[flight] retune: supported {} result {:?} more wanted {}\n", o.BackgroundProcessingSupported.as_bool(), done, more.as_bool());
        }
    }
}
