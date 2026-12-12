//! The render threads' state (formerly C++ thread-locals of SyncStereo.cpp, NodeDispatch.cpp, ViewReuse.cpp,
//! DeviceHooks.cpp and VisionLayer.cpp, lent to Rust by index through Capture.cpp's CaptureTls): one block per thread.
//! include/Stereo/RenderTls.hpp gives the C++ half of the Rust build each name as this block's field (a macro over an
//! inline reference function), so its uses read and write the same storage; capture_hooks.rs's Tls indexes the fields.

use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ptr::{addr_of_mut, null_mut};

/// D3D12_RESOURCE_STATE_RENDER_TARGET.
const RENDER_TARGET: u32 = 0x4;

/// The block (include/Stereo/RenderTls.hpp's RenderTls), in capture_hooks.rs's Tls order.
#[repr(C)]
pub struct RenderTls {
    pub current_node_work: usize,
    pub cascade_idx: i32,
    pub vrcam_node_active: bool,
    pub cur_rt_w: u32,
    pub cur_rt_h: u32,
    pub mirror_copy_node_active: bool,
    pub in_vrcam_2rt: bool,
    pub cb_armed_2rt: bool,
    pub tm_rt0: *mut c_void,
    pub tm_from_final: bool,
    pub tm_rt0_list: *mut c_void,
    pub tm_rt0_state: u32,
    pub tm_rt0_state_seen: bool,
    pub tm_consumed: bool,
    pub mirror_copy_rtv: *mut c_void,
    pub mirror_copy_rtv_format: u32,
    pub mirror_copy_list: *mut c_void,
    pub mirror_src_state: u32,
    pub mirror_src_state_seen: bool,
    pub final_res: *mut c_void,
    pub final_state: u32,
    pub final_list: *mut c_void,
    pub active_view_known: bool,
    pub active_view_key: u64,
    pub vision_node: usize,
    pub vision_ord: i32,
    pub last_disp: [u32; 3],
    pub current_node_view: usize,
    pub view_side: i32,
    pub prof_disp_depth: i32,
    pub prof_child_ticks: i64,
}
const _: () = assert!(core::mem::size_of::<RenderTls>() == 184 && core::mem::offset_of!(RenderTls, view_side) == 168);
const INIT: RenderTls = RenderTls {
    current_node_work: 0,
    cascade_idx: -1,
    vrcam_node_active: false,
    cur_rt_w: 0,
    cur_rt_h: 0,
    mirror_copy_node_active: false,
    in_vrcam_2rt: false,
    cb_armed_2rt: false,
    tm_rt0: null_mut(),
    tm_from_final: false,
    tm_rt0_list: null_mut(),
    tm_rt0_state: RENDER_TARGET,
    tm_rt0_state_seen: false,
    tm_consumed: true,
    mirror_copy_rtv: null_mut(),
    mirror_copy_rtv_format: 0,
    mirror_copy_list: null_mut(),
    mirror_src_state: RENDER_TARGET,
    mirror_src_state_seen: false,
    final_res: null_mut(),
    final_state: 0,
    final_list: null_mut(),
    active_view_known: false,
    active_view_key: 0,
    vision_node: 0,
    vision_ord: 0,
    last_disp: [0; 3],
    current_node_view: 0,
    view_side: -1,
    prof_disp_depth: 0,
    prof_child_ticks: 0,
};
thread_local! {
    static BLOCK: UnsafeCell<RenderTls> = const { UnsafeCell::new(INIT) };
}
/// This thread's block.
#[no_mangle]
pub extern "C" fn cvr_render_tls() -> *mut RenderTls {
    BLOCK.with(UnsafeCell::get)
}
// SAFETY (all): this thread's live block, a plain field read or write.
/// t_view_side: the view this thread's node dispatch renders (-1 none, 0 main, 1 the second).
pub fn view_side() -> i32 {
    unsafe { (*cvr_render_tls()).view_side }
}
/// t_current_node_work: the render node this thread works.
pub fn current_node_work() -> usize {
    unsafe { (*cvr_render_tls()).current_node_work }
}
/// t_current_node_view: the view of that node.
pub fn current_node_view() -> usize {
    unsafe { (*cvr_render_tls()).current_node_view }
}
/// t_vrcam_node_active: inside a node dispatch of the second view on this thread.
pub fn vrcam_node_active() -> bool {
    unsafe { (*cvr_render_tls()).vrcam_node_active }
}
/// t_cascade_idx and its write.
pub fn cascade_idx() -> i32 {
    unsafe { (*cvr_render_tls()).cascade_idx }
}
pub fn set_cascade_idx(index: i32) {
    unsafe { (*cvr_render_tls()).cascade_idx = index };
}
/// This thread's field `which` (capture_hooks.rs's Tls), null past them.
pub fn field(which: u32) -> *mut c_void {
    let p = cvr_render_tls();
    // SAFETY: this thread's live block; only field addresses are formed.
    unsafe {
        match which {
        0 => addr_of_mut!((*p).current_node_work).cast(),
        1 => addr_of_mut!((*p).cascade_idx).cast(),
        2 => addr_of_mut!((*p).vrcam_node_active).cast(),
        3 => addr_of_mut!((*p).cur_rt_w).cast(),
        4 => addr_of_mut!((*p).cur_rt_h).cast(),
        5 => addr_of_mut!((*p).mirror_copy_node_active).cast(),
        6 => addr_of_mut!((*p).in_vrcam_2rt).cast(),
        7 => addr_of_mut!((*p).cb_armed_2rt).cast(),
        8 => addr_of_mut!((*p).tm_rt0).cast(),
        9 => addr_of_mut!((*p).tm_from_final).cast(),
        10 => addr_of_mut!((*p).tm_rt0_list).cast(),
        11 => addr_of_mut!((*p).tm_rt0_state).cast(),
        12 => addr_of_mut!((*p).tm_rt0_state_seen).cast(),
        13 => addr_of_mut!((*p).tm_consumed).cast(),
        14 => addr_of_mut!((*p).mirror_copy_rtv).cast(),
        15 => addr_of_mut!((*p).mirror_copy_rtv_format).cast(),
        16 => addr_of_mut!((*p).mirror_copy_list).cast(),
        17 => addr_of_mut!((*p).mirror_src_state).cast(),
        18 => addr_of_mut!((*p).mirror_src_state_seen).cast(),
        19 => addr_of_mut!((*p).final_res).cast(),
        20 => addr_of_mut!((*p).final_state).cast(),
        21 => addr_of_mut!((*p).final_list).cast(),
        22 => addr_of_mut!((*p).active_view_known).cast(),
        23 => addr_of_mut!((*p).active_view_key).cast(),
        24 => addr_of_mut!((*p).vision_node).cast(),
        25 => addr_of_mut!((*p).vision_ord).cast(),
        26 => addr_of_mut!((*p).last_disp).cast(),
        27 => addr_of_mut!((*p).current_node_view).cast(),
        28 => addr_of_mut!((*p).view_side).cast(),
        29 => addr_of_mut!((*p).prof_disp_depth).cast(),
        30 => addr_of_mut!((*p).prof_child_ticks).cast(),
            _ => null_mut(),
        }
    }
}

/// 2.51 inlined `GetCurrentRenderContext` (formerly 2.5 `0x337230`): reads `TLS[0]+0x198`, invoking
/// `__dyn_tls_on_demand_init` (`0x3AC2628`) if `*(u8*)(TLS[0]+0x14) == 0`. Verified in `0x38E8C80`, `0x38F5A30`, `0x3901BB0`.
///
/// # Safety
/// `base` must be the loaded `Cyberpunk2077.exe` 2.51 image base.
pub unsafe fn current_render_context(base: usize) -> usize {
    if base == 0 {
        return 0;
    }
    let tls_array: *const usize;
    unsafe {
        core::arch::asm!(
            "mov {}, gs:[0x58]",
            out(reg) tls_array,
            options(nostack, readonly, preserves_flags),
        );
    }
    if tls_array.is_null() {
        return 0;
    }
    let tls0 = unsafe { *tls_array };
    if tls0 == 0 {
        return 0;
    }
    if unsafe { *((tls0 + 0x14) as *const u8) } == 0 {
        let init: unsafe extern "C" fn() = unsafe { core::mem::transmute(base + 0x3AC_2628) };
        unsafe { init() };
    }
    unsafe { *((tls0 + 0x198) as *const usize) }
}

unsafe extern "C" fn current_render_context_seh(base: *mut c_void) -> *mut c_void {
    unsafe { current_render_context(base as usize) as *mut c_void }
}

/// SEH-guarded wrapper around `current_render_context`.
pub fn current_render_context_guarded(base: usize) -> Option<usize> {
    if base == 0 {
        return None;
    }
    // SAFETY: guarded_call4 runs current_render_context_seh inside SEH.
    unsafe {
        cvr_engine::code::guarded_call4(
            current_render_context_seh as *const () as usize,
            base as *mut c_void,
            null_mut(),
            null_mut(),
            null_mut(),
        )
    }
    .map(|p| p as usize)
}

/// 2.51 inlined descriptor table binder (formerly 2.5 `0x336D3C`): writes a CPU descriptor handle into
/// `state`'s descriptor table for `(stage, kind, slot)` and marks its root range dirty.
/// Verified against `0x38E86E0` (kind 0 SRV: `+1219 + 256*stage + 2*slot`),
/// `0x38F60B0` (kind 1 UAV: `+2243 + 38*stage + 2*slot`),
/// and `0x38E8C80` (kind 2 CBV: `+1107 + 28*stage + 2*slot`).
///
/// # Safety
/// `state` must be a live engine binding state (`*(render_context + 0x60)`) and `descriptor_ptr` readable.
pub unsafe fn bind_descriptor(
    state: usize,
    stage: u8,
    kind: u32,
    slot: u32,
    descriptor_ptr: *const usize,
    force: bool,
) {
    if state == 0 || descriptor_ptr.is_null() {
        return;
    }
    let descriptor = unsafe { *descriptor_ptr } as u64;
    let st = state as *mut u64;
    let layout = unsafe { *st.add(13) } as usize;
    if layout == 0 {
        return;
    }
    let offset = match kind {
        0 => 1219usize + 256 * stage as usize + 2 * slot as usize,
        1 => 2243usize + 38 * stage as usize + 2 * slot as usize,
        2 => 1107usize + 28 * stage as usize + 2 * slot as usize,
        _ => return,
    };
    let range = unsafe { *((layout + offset) as *const u8) };
    if range == 0xFF {
        return;
    }
    let entry = layout + 56 + 16 * range as usize;
    let base_idx = unsafe { *((entry + 4) as *const u32) };
    let start_reg = unsafe { *((entry + 8) as *const u16) } as u32;
    let idx = slot.wrapping_add(base_idx).wrapping_sub(start_reg) as usize;
    let mask = 1u64 << (range as u32);
    unsafe { *st.add(15) &= !mask };
    let slot_flag = (state + 128 + 4 * range as usize) as *mut i32;
    let handles = unsafe { *st.add(5) } as *mut u64;
    if handles.is_null() {
        return;
    }
    let dirty = if unsafe { *slot_flag } >= 0 {
        unsafe { *slot_flag = -1 };
        true
    } else {
        force || unsafe { *handles.add(idx) != descriptor }
    };
    if dirty {
        if descriptor != 0 {
            unsafe { *handles.add(idx) = descriptor };
        }
        unsafe { *st.add(14) |= mask };
    }
}

/// 2.51 inlined pending-barrier flush (formerly 2.5 `0x3E3BB4`): submits queued D3D12 resource barriers on
/// `*(ctx + 0x30)` (count at `+0x534`, array at `+0x528`) via `ResourceBarrier` (slot 26) and clears the count.
/// Verified in `0x38FC920` and `0x38FCC20`.
///
/// # Safety
/// `native_context` must be the thread's live engine command context.
pub unsafe fn flush_barriers(native_context: *mut c_void) {
    let ctx = native_context as usize;
    if ctx == 0 {
        return;
    }
    let count = unsafe { core::ptr::read_volatile((ctx + 0x534) as *const u32) };
    if count != 0 {
        let list = unsafe { core::ptr::read_volatile((ctx + 0x30) as *const usize) };
        let barriers = unsafe { core::ptr::read_volatile((ctx + 0x528) as *const usize) };
        if list != 0 && barriers != 0 {
            let vt = unsafe { *(list as *const *const usize) };
            let resource_barrier: unsafe extern "system" fn(usize, u32, usize) =
                unsafe { core::mem::transmute(*vt.add(26)) };
            unsafe { resource_barrier(list, count, barriers) };
        }
        unsafe { core::ptr::write_volatile((ctx + 0x534) as *mut u32, 0) };
    }
}
