//! THE HUD IN THE ENGINE'S FRAME: the HUD channels' canvases (cvr-gpu hud_panel: the engine's own separate HUD windows,
//! styled) drawn as panels of the tracking space into the frame the engine renders -- no OpenXR layer carries any of it.
//!
//! * THE ENGINE'S LIST (engine stereo). The frame's last pass, the final 2D node, binds the swapchain's back buffer and
//!   draws the composed frame into it, in MAIN's view: the bind marks the list with the pose the frame was rendered
//!   from (target_bound), its barriers are followed (note_barriers), and at its end -- nothing of the engine's follows
//!   on it, no engine state needs restoring -- the panels are drawn into both eyes' halves through those eyes
//!   (before_close). What the capture copies out, what CAS sharpens, what the monitor shows: the frame with its HUD.
//!   (The Present node after it binds the back buffer too, but only on lists other code records there: an overlay's.)
//! * THE EYE'S IMAGE (frame generation, VRCAM, AFW, mono, a frame the list above did not draw into): the panels go into
//!   the picture on its way to the headset, after its copy (XrPlan), so a generated frame has its HUD drawn, not
//!   interpolated, and AFW does not warp it.
//!
//! Where a panel stands is cvr-body's hud_place; each captured frame carries whether the HUD is in it already
//! (xr_capture_state's `hud`).
use core::ffi::c_void;
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard};

use cvr_body::hud_place::{self as place, Panel, Placer};
use cvr_body::vehicle_minimap::VehicleMinimapAnchor;
use cvr_body::xr::{Quat, Vec3};
use cvr_gpu::hud_panel::{self, Frame as CanvasFrame};
use cvr_gpu::space_quad::{self, Blend, SpaceQuad, SpaceQuads, Target};
use cvr_settings::lc;
use openxr_sys as xr;
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain;

use crate::xr_capture::{rebase_image_eye_pose, PoseIdentity};

/// The captured frame's HUD was decided by the engine's list (it may have had nothing to show).
pub const HANDLED: u32 = 1;
/// The main panel is in the picture.
pub const MAIN_SHOWN: u32 = 2;

/// The vehicle's map is projected over the hood or the bars (0: at its tile's place in the HUD, or not shown).
#[no_mangle]
pub static CyberpunkVR_VehicleMinimapProjected: AtomicU32 = AtomicU32::new(0);
/// Whose frames carry the HUD, for the log and the tests: 1 the engine's list, 2 the eye's image.
static SITE: AtomicI32 = AtomicI32::new(0);

/// cvr::hud::PoseDebug (the exported read-out).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PoseDebug {
    pub frames: u64,
    pub display_time: i64,
    pub head_yaw: f32,
    pub panel_yaw: f32,
    pub dt: f32,
    pub eye_error: f32,
    pub mode: i32,
    pub tracked: i32,
    /// How many views the panel has: 1 one place in space, 2 one direction from each eye.
    pub layers: i32,
    pub head: [f32; 3],
    pub left: [f32; 3],
    pub right: [f32; 3],
    pub source_serial: u64,
    pub source_tick: u64,
}
const _: () = assert!(core::mem::size_of::<PoseDebug>() == 96 && core::mem::offset_of!(PoseDebug, source_serial) == 80);

extern "C" {
    /// The body's follow offset (cvr-rig).
    fn cvr_body_yaw_follow_offset() -> f32;
    /// The wheel's anchor for the vehicle's map (cvr-rig): false when nothing is being driven or it is stale.
    fn cvr_anim_wheel_read_minimap_anchor(origin: u64, out: *mut VehicleMinimapAnchor) -> bool;
    fn cvr_pose_node_current(out: *mut c_void);
    fn cvr_capture_rtv_resource_lookup(handle: usize) -> *mut c_void;
    static CyberpunkVR_InteractionAnchor: i32;
    static CyberpunkVR_HudClearance: core::sync::atomic::AtomicI32;
    static CyberpunkVR_HudClearanceGrow: f32;
    static CyberpunkVR_HudClearanceHands: i32;
    static CyberpunkVR_HudClearanceHandsScale: f32;
    static CyberpunkVR_RuntimeDiagnostics: i32;
    static CyberpunkVR_BindPoseToImage: i32;
}
fn read<T: Copy>(v: *const T) -> T {
    // SAFETY: an export of the plugin, read as it changes.
    unsafe { core::ptr::read_volatile(v) }
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}
fn q(o: xr::Quaternionf) -> Quat {
    Quat { x: o.x, y: o.y, z: o.z, w: o.w }
}
fn v(p: xr::Vector3f) -> Vec3 {
    Vec3 { x: p.x, y: p.y, z: p.z }
}

// ---- what a frame shows and where

/// A panel of one frame: where it stands and the canvas on it (held until the frame's commands are queued).
struct Shown {
    panel: Panel,
    canvas: Arc<CanvasFrame>,
}
/// One frame's HUD.
pub struct Plan {
    head: xr::Posef,
    shown: Vec<Shown>,
    main: bool,
}
impl Plan {
    /// The main panel is drawn with it.
    pub fn main_shown(&self) -> bool {
        self.main
    }
}

struct State {
    placer: Placer,
    /// The main channel's last canvas: the vehicle's map keeps its tile's place while the main channel shows nothing.
    main_size: (u32, u32),
}
static STATE: Mutex<State> = Mutex::new(State { placer: Placer::new(), main_size: (0, 0) });

fn settings() -> place::Settings {
    place::Settings {
        follow_mode: lc!(xrHudFollowMode),
        stereo_depth: lc!(xrHudStereoDepth) != 0,
        follow_deg: lc!(xrHudFollowDeg),
        interaction_follow_deg: lc!(xrInteractionFollowDeg),
        loot_follow_deg: lc!(xrLootFollowDeg),
        interaction_distance: lc!(xrInteractionDistance),
        interaction_fov: lc!(xrInteractionFov),
        fov: lc!(xrHudFov),
        distance: lc!(xrHudDistance),
        interaction_anchor: read(&raw const CyberpunkVR_InteractionAnchor) != 0,
        clearance: unsafe { CyberpunkVR_HudClearance.load(core::sync::atomic::Ordering::Relaxed) } != 0,
        clearance_grow: read(&raw const CyberpunkVR_HudClearanceGrow),
        clearance_hands: !cvr_xr::hud_natives::hud_preview() && read(&raw const CyberpunkVR_HudClearanceHands) != 0,
        clearance_hands_scale: read(&raw const CyberpunkVR_HudClearanceHandsScale),
    }
}
/// Whether the channel's panel is switched on (xr_hud_panel; the prompts' xr_interaction_panel).
fn switched_on(channel: u32) -> bool {
    lc!(xrHudPanel) != 0 && (channel != place::INTERACTION || lc!(xrInteractionPanel) != 0)
}
fn tick_ms() -> u64 {
    // SAFETY: a plain Win32 query.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}
fn canvas_size(f: &CanvasFrame) -> (u32, u32) {
    f.canvas.as_ref().map_or((0, 0), |c| {
        // SAFETY: the frame's live canvas.
        let d = unsafe { c.GetDesc() };
        (d.Width as u32, d.Height)
    })
}

/// A game-metre depth in tracking metres: the eyes' separation is scaled by the world, IPD and stereo scales, so
/// a surface's stereo depth is its game depth over them. 0 (none) and the far sentinel pass through.
fn to_tracking_depth(depth: f32) -> f32 {
    if !(depth > 0.0 && depth < 99.0) {
        return depth;
    }
    let positive = |s: f32| if s > 0.0 { s } else { 1.0 };
    let scale = cvr_camera::world_scale::world_scale(lc!(xrWorldScale)) * positive(lc!(xrIpdScale)) * positive(lc!(xrStereoScale));
    depth / scale.clamp(0.25, 4.0)
}

/// The frame's panels placed against `head` (the pose the picture is drawn for, or seen at), and each channel's game
/// slots told whether the panel carries it. `finished`: only canvases the game's queue is done with (a reader on
/// another queue).
fn plan(head: &xr::Posef, finished: bool) -> Plan {
    let mut out = Plan { head: *head, shown: Vec::new(), main: false };
    let origin = cvr_xr::tracking::origin_serial();
    let tick = tick_ms();
    let body_yaw = cvr_xr::tracking::base_and_origin().map_or(0.0, |(b, _)| {
        let q = b.orientation;
        cvr_body::cmath::atan2(2.0 * (q.w * q.y + q.x * q.z), 1.0 - 2.0 * (q.x * q.x + q.y * q.y))
        // SAFETY: cvr-rig's getter.
    }) + unsafe { cvr_body_yaw_follow_offset() };
    let frame = place::Frame {
        orientation: q(head.orientation),
        position: v(head.position),
        origin,
        time_ns: (cvr_xr::tracking::now_ms() * 1.0e6) as i64,
        body_yaw,
        gaze_y: cvr_xr::gaze::read().0,
        interaction_depth: to_tracking_depth(cvr_xr::hud_natives::interaction_target_depth(tick)),
        clearance: to_tracking_depth(cvr_xr::hud_natives::clearance_published(tick)),
        hands: core::array::from_fn(|h| {
            let mut hand = cvr_xr::tracking::HeadPose::EMPTY;
            // SAFETY: a local pose.
            unsafe { cvr_xr::tracking::cvr_xr_get_hand_pose(h as i32, &mut hand) }.then_some(hand.pos)
        }),
    };
    let s = settings();
    let mut state = lock(&STATE);
    let State { placer, main_size } = &mut *state;
    let mut main: Option<Panel> = None;
    let mut projected_map = 0;
    for channel in 0..place::CHANNELS as u32 {
        if !switched_on(channel) {
            // Switched off: the game's slots come back.
            hud_panel::cvr_hud_panel_drop_consumer(channel);
            placer.rest(channel);
            continue;
        }
        let Some(canvas) = hud_panel::latest(channel, finished) else {
            hud_panel::cvr_hud_panel_set_consumer_ready(false, channel);
            continue;
        };
        if channel == place::VEHICLE_MINIMAP {
            projected_map = map_panel(&mut out, &frame, canvas, main) as u32;
            continue;
        }
        // Nothing visible: nothing drawn, but the channel stays ready, so the game's slots stay masked.
        hud_panel::cvr_hud_panel_set_consumer_ready(true, channel);
        if channel == place::MAIN && !canvas.empty {
            *main_size = canvas_size(&canvas);
        }
        let (width, height) = if channel == place::MAIN { *main_size } else { canvas_size(&canvas) };
        if canvas.empty && channel != place::MAIN {
            continue;
        }
        let panel = placer.place(channel, &s, &frame, &place::Canvas { width, height, loot_visible: canvas.loot_visible });
        let Some(panel) = panel.filter(Panel::drawable) else { continue };
        if channel == place::MAIN {
            main = Some(panel);
        }
        if !canvas.empty && canvas.masked {
            if channel == place::MAIN {
                out.main = true;
                note_main(&out.head, &panel, placer, &canvas, &frame);
            }
            out.shown.push(Shown { panel, canvas });
        }
    }
    CyberpunkVR_VehicleMinimapProjected.store(projected_map, Relaxed);
    out
}
/// The vehicle's map, where its picture belongs: the windshield's on the anchor the wheel publishes, the HUD's at its
/// tile's place on the main panel (so it stays there on entry until the windshield's picture is made); whether it is
/// shown projected. Nowhere to show it: the channel is dropped, and the game's own map comes back.
fn map_panel(out: &mut Plan, frame: &place::Frame, canvas: Arc<CanvasFrame>, main: Option<Panel>) -> bool {
    let channel = place::VEHICLE_MINIMAP;
    if canvas.empty {
        hud_panel::cvr_hud_panel_set_consumer_ready(true, channel);
        return false;
    }
    let mut anchor = VehicleMinimapAnchor::default();
    let projected = canvas.windshield_map;
    // SAFETY: a local anchor.
    if projected && !unsafe { cvr_anim_wheel_read_minimap_anchor(frame.origin, &mut anchor) } {
        // Not the transparent windshield image in the HUD on exit: the channel kept ready while the HUD's reaches us.
        hud_panel::cvr_hud_panel_set_consumer_ready(true, channel);
        return false;
    }
    let panel = if projected {
        Some(place::projected_map(anchor.orientation, anchor.position, anchor.bike, canvas.windshield_split, anchor.world_scale))
    } else {
        main.map(|m| m.part(canvas.hud_rect))
    };
    let Some(panel) = panel else {
        hud_panel::cvr_hud_panel_drop_consumer(channel);
        return false;
    };
    hud_panel::cvr_hud_panel_set_consumer_ready(panel.drawable(), channel);
    if !panel.drawable() || !canvas.masked {
        return false;
    }
    out.shown.push(Shown { panel, canvas });
    projected
}
/// The main panel's read-out (CyberpunkVR_HudPoseDebug), with the runtime diagnostics on.
fn note_main(head: &xr::Posef, panel: &Panel, placer: &Placer, canvas: &CanvasFrame, frame: &place::Frame) {
    if read(&raw const CyberpunkVR_RuntimeDiagnostics) == 0 {
        return;
    }
    let offsets = eye_offsets(head);
    let eyes = offsets.map(|o| Vec3 { x: head.position.x + o.x, y: head.position.y + o.y, z: head.position.z + o.z });
    let seen = eyes.map(|e| panel.for_eye(e, v(head.position)).position);
    let seq = &crate::render_moved_exports::CyberpunkVR_HudPoseDebugSeq;
    seq.fetch_add(1, AcqRel);
    // SAFETY: the export's one writer (under STATE), its readers told by the sequence.
    let d = unsafe { &mut *(&raw mut crate::render_moved_exports::CyberpunkVR_HudPoseDebug) };
    d.frames += 1;
    d.dt = (frame.time_ns - d.display_time) as f32 * 1.0e-9;
    d.display_time = frame.time_ns;
    d.panel_yaw = placer.yaw(place::MAIN);
    let o = frame.orientation;
    d.head_yaw = cvr_body::hud::cvr_hud_head_yaw(o.x, o.y, o.z, o.w, d.panel_yaw);
    d.mode = placer.mode(place::MAIN);
    d.tracked = 1;
    d.layers = if panel.infinity { 2 } else { 1 };
    d.head = [head.position.x, head.position.y, head.position.z];
    d.left = [seen[0].x, seen[0].y, seen[0].z];
    d.right = [seen[1].x, seen[1].y, seen[1].z];
    d.eye_error = if panel.infinity {
        let (l, r) = (offsets[0], offsets[1]);
        let (x, y, z) = ((seen[0].x - l.x) - (seen[1].x - r.x), (seen[0].y - l.y) - (seen[1].y - r.y), (seen[0].z - l.z) - (seen[1].z - r.z));
        (x * x + y * y + z * z).sqrt()
    } else {
        0.0
    };
    d.source_serial = canvas.serial;
    d.source_tick = canvas.stamp;
    seq.fetch_add(1, Release);
}
/// A menu, a splash, a loading screen: no HUD. The channels pause (a switched off one is let go), their follow starts
/// afresh after it. `one_picture`: the game shows its own HUD in that picture, so its slots must not stay masked.
pub fn pause(one_picture: bool) {
    let mut state = lock(&STATE);
    for channel in 0..place::CHANNELS as u32 {
        if one_picture || !switched_on(channel) {
            hud_panel::cvr_hud_panel_drop_consumer(channel);
        } else {
            hud_panel::cvr_hud_panel_set_consumer_ready(false, channel);
        }
        state.placer.rest(channel);
    }
    CyberpunkVR_VehicleMinimapProjected.store(0, Relaxed);
}
/// The headset still gets frames with their HUD in them while the game makes none (a hitch): the channels stay primed.
pub fn alive() {
    for channel in 0..place::CHANNELS as u32 {
        hud_panel::consumer_alive(channel);
    }
}

// ---- the panels drawn

/// One eye of the picture: where it looks from and its rectangle in the target.
struct Eye {
    pose: xr::Posef,
    fov: xr::Fovf,
    rect: RECT,
}
fn space_pose(p: &xr::Posef) -> space_quad::Pose {
    let (o, t) = (p.orientation, p.position);
    space_quad::Pose {
        orientation: space_quad::Quat { x: o.x, y: o.y, z: o.z, w: o.w },
        position: space_quad::Vec3 { x: t.x, y: t.y, z: t.z },
    }
}
/// The plan's panels drawn into `target` (in RENDER_TARGET) as `eye` sees them. The canvases hold sRGB-coded
/// premultiplied colour: read as light, composed as light, as the compositor composed the layers.
fn draw(quads: &mut SpaceQuads, device: &ID3D12Device, list: &ID3D12GraphicsCommandList, target: *mut c_void, view: i32, eye: &Eye, plan: &Plan) {
    let pose = space_pose(&eye.pose);
    let fov = space_quad::Fov {
        angle_left: eye.fov.angle_left,
        angle_right: eye.fov.angle_right,
        angle_up: eye.fov.angle_up,
        angle_down: eye.fov.angle_down,
    };
    let target = Target { resource: target, view, rect: eye.rect, mip: 0 };
    for shown in &plan.shown {
        let panel = shown.panel.for_eye(v(eye.pose.position), v(plan.head.position));
        let quad = SpaceQuad {
            pose: space_quad::Pose {
                orientation: space_quad::Quat { x: panel.orientation.x, y: panel.orientation.y, z: panel.orientation.z, w: panel.orientation.w },
                position: space_quad::Vec3 { x: panel.position.x, y: panel.position.y, z: panel.position.z },
            },
            width: panel.width,
            height: panel.height,
            uv: [0.0, 0.0, 1.0, 1.0],
        };
        quads.draw(
            Some(device),
            Some(list),
            &target,
            &pose,
            &fov,
            shown.canvas.canvas.as_ref(),
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB.0,
            &quad,
            Blend::Panel,
            1.0,
            0.0,
        );
    }
}
fn note_site(site: i32) {
    if SITE.swap(site, Relaxed) != site {
        cvr_host::log!(
            "[hud-frame] the HUD is drawn {}\n",
            if site == 1 { "in the engine's frame, at the end of its last list" } else { "into the eyes' images" }
        );
    }
}

// ---- the engine's list

/// The frame's last render node, which draws the composed frame into the back buffer.
const FINAL_2D_NODE: u32 = 0x33F_97F0;
const BUFFERS: usize = 4;
/// The swapchain's buffers as the last Present knew them, and what the frame in each was given (HANDLED | MAIN_SHOWN).
static BACK: [AtomicUsize; BUFFERS] = [const { AtomicUsize::new(0) }; BUFFERS];
static DRAWN: [AtomicU32; BUFFERS] = [const { AtomicU32::new(0) }; BUFFERS];

/// The eyes as the last Present located them: their poses and FOVs, the head they were located with.
#[derive(Clone, Copy)]
struct Located {
    poses: [xr::Posef; 2],
    heads: [xr::Posef; 2],
    fovs: [xr::Fovf; 2],
}
static LOCATED: Mutex<Option<Located>> = Mutex::new(None);
/// The eyes' offsets from the head, turned with `head`.
fn eye_offsets(head: &xr::Posef) -> [Vec3; 2] {
    let Some(l) = *lock(&LOCATED) else { return [Vec3::default(); 2] };
    [0, 1].map(|eye| {
        let e = rebase_image_eye_pose(&l.heads[eye], &l.poses[eye], head).position;
        Vec3 { x: e.x - head.position.x, y: e.y - head.position.y, z: e.z - head.position.z }
    })
}

/// The list the frame's back buffer was bound on, the pose it was rendered from, the buffer's state on that list.
struct Mark {
    buffer: usize,
    index: usize,
    label: PoseIdentity,
    state: D3D12_RESOURCE_STATES,
}
static MARKED: AtomicUsize = AtomicUsize::new(0);
static MARK: Mutex<Option<Mark>> = Mutex::new(None);

/// The game presents: its swapchain's buffers.
///
/// # Safety
/// `chain` is null or the game's swapchain.
pub unsafe fn present(chain: *mut c_void) {
    // SAFETY: the caller's swapchain.
    let Some(chain) = (unsafe { IDXGISwapChain::from_raw_borrowed(&chain) }) else { return };
    for (i, slot) in BACK.iter().enumerate() {
        // SAFETY: a live swapchain; the reference is dropped at once (a resize needs every one gone).
        let buffer = unsafe { chain.GetBuffer::<ID3D12Resource>(i as u32) }.map_or(0, |b| b.as_raw() as usize);
        slot.store(buffer, Relaxed);
    }
}
/// Clear cached swapchain backbuffer pointers and pending list marks before `ResizeBuffers*` or swapchain recreation.
pub fn invalidate() {
    MARKED.store(0, Release);
    *lock(&MARK) = None;
    for slot in &BACK {
        slot.store(0, Relaxed);
    }
    for slot in &DRAWN {
        slot.store(0, Relaxed);
    }
}
/// The frame's eyes as this Present located them, for the next frames' panels.
pub fn located(poses: &[xr::Posef; 2], heads: &[xr::Posef; 2], fovs: &[xr::Fovf; 2]) {
    *lock(&LOCATED) = Some(Located { poses: *poses, heads: *heads, fovs: *fovs });
}
/// What the presented buffer was given (HANDLED | MAIN_SHOWN), once.
pub fn take_drawn(back_buffer: *mut c_void) -> u32 {
    BACK.iter().position(|b| b.load(Relaxed) == back_buffer as usize).map_or(0, |i| DRAWN[i].swap(0, Relaxed))
}
/// A colour target bound by the engine (before the bind is recorded): the final 2D node's back buffer, in MAIN's view,
/// marks its list -- the bind the frame's own label is taken from (image_pose's).
///
/// # Safety
/// The bind's own list and handles.
pub unsafe fn target_bound(list: *mut c_void, count: u32, handles: *const usize, node: u32, side: i32) {
    if node != FINAL_2D_NODE || side != 0 || count != 1 || handles.is_null() {
        return;
    }
    // SAFETY: the bind's handle.
    let target = unsafe { cvr_capture_rtv_resource_lookup(*handles) } as usize;
    let Some(index) = BACK.iter().position(|b| target != 0 && b.load(Relaxed) == target) else { return };
    // SAFETY: all-zero is an empty identity; the getter fills it.
    let mut label: PoseIdentity = unsafe { core::mem::zeroed() };
    unsafe { cvr_pose_node_current((&raw mut label).cast()) };
    if !label.present() || label.view != 1 {
        return;
    }
    *lock(&MARK) = Some(Mark { buffer: target, index, label, state: D3D12_RESOURCE_STATE_RENDER_TARGET });
    MARKED.store(list as usize, Release);
}
/// The engine's barriers on a marked list: the back buffer's state followed.
///
/// # Safety
/// `barriers` holds `count` barriers.
pub unsafe fn note_barriers(list: *mut c_void, count: u32, barriers: *const D3D12_RESOURCE_BARRIER) {
    if MARKED.load(Acquire) != list as usize || barriers.is_null() || cvr_host::probe::internal() {
        return;
    }
    let mut guard = lock(&MARK);
    let Some(mark) = guard.as_mut() else { return };
    for i in 0..count as usize {
        // SAFETY: the caller's barriers; a transition's member and its pointer's bits.
        unsafe {
            let b = &*barriers.add(i);
            if b.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
                continue;
            }
            let t = &b.Anonymous.Transition;
            let resource: usize = core::mem::transmute_copy(&t.pResource);
            if resource == mark.buffer {
                mark.state = t.StateAfter;
            }
        }
    }
}
/// The engine draws both eyes into the back buffer and its frame goes to the headset as it is: not a menu's or a
/// loading screen's one picture, no generated frames in between.
fn engine_draws() -> bool {
    crate::engine_stereo::cvr_engine_stereo_enabled()
        && crate::engine_stereo::cvr_engine_stereo_rendering()
        && lc!(xrHudPanel) != 0
        && !cvr_gpu::framegen_core::cvr_framegen_enabled()
        && !crate::xr_capture::shared_menu_frame()
        && !crate::menu_lobby::cvr_menu_lobby_loading_in_space()
        && cvr_xr::published::bind_pose_to_image(read(&raw const CyberpunkVR_BindPoseToImage), || cvr_xr::published::external_reset_pending())
}
static QUADS: Mutex<Option<SpaceQuads>> = Mutex::new(None);
/// The canvases the last recorded list reads, and when it was recorded: held until the next is, when that one has long
/// been queued (the capture that refills a canvas runs on the same queue, after it).
static HELD: Mutex<(u64, Vec<Arc<CanvasFrame>>)> = Mutex::new((0, Vec::new()));

/// The engine closes a list: the marked one gets the panels at its end.
///
/// # Safety
/// `list` is the engine's live list, being recorded on this thread.
pub unsafe fn before_close(list: *mut c_void) {
    if list.is_null() || MARKED.load(Acquire) != list as usize || cvr_host::probe::internal() {
        return;
    }
    MARKED.store(0, Release);
    let Some(mark) = lock(&MARK).take() else { return };
    DRAWN[mark.index].store(0, Relaxed);
    if !engine_draws() {
        return;
    }
    let Some(located) = *lock(&LOCATED) else { return };
    // SAFETY (whole body): the engine's live list; the game's device; the swapchain's buffer, alive while it is bound.
    unsafe {
        let Some(l) = ID3D12GraphicsCommandList::from_raw_borrowed(&list) else { return };
        let device = *cvr_xr::submit_state::SUBMIT.device.get();
        let Some(device) = ID3D12Device::from_raw_borrowed(&device) else { return };
        let buffer = mark.buffer as *mut c_void;
        let Some(resource) = ID3D12Resource::from_raw_borrowed(&buffer) else { return };
        let desc = resource.GetDesc();
        if desc.Width < 2 || !(mark.state == D3D12_RESOURCE_STATE_PRESENT || mark.state == D3D12_RESOURCE_STATE_RENDER_TARGET) {
            return;
        }
        // The capture's own rule: the label of the pose the engine rendered from, in the tracking space of now (a frame
        // of another is not submitted with it; its eyes' images get the panels).
        if mark.label.head.origin_serial != cvr_xr::tracking::origin_serial() {
            return;
        }
        let head = mark.label.local_head;
        let plan = plan(&head, false);
        if !plan.shown.is_empty() {
            let held: Vec<Arc<CanvasFrame>> = plan.shown.iter().map(|s| s.canvas.clone()).collect();
            let canvases: Vec<*mut c_void> = held.iter().filter_map(|f| f.canvas.as_ref()).map(|c| c.as_raw()).collect();
            let half = (desc.Width / 2) as i32;
            let _internal = cvr_host::probe::Internal::new();
            let to = |before, after| crate::xr_capture::transition(resource, before, after);
            if mark.state == D3D12_RESOURCE_STATE_PRESENT {
                l.ResourceBarrier(&[to(D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
            }
            let view = crate::lobby_intro::linear_view(desc.Format).0;
            let mut quads = lock(&QUADS);
            for eye in 0..2usize {
                let x = if eye == 0 { 0 } else { desc.Width as i32 - half };
                let eye = Eye {
                    pose: rebase_image_eye_pose(&located.heads[eye], &located.poses[eye], &head),
                    fov: located.fovs[eye],
                    rect: RECT { left: x, top: 0, right: x + half, bottom: desc.Height as i32 },
                };
                draw(quads.get_or_insert_with(SpaceQuads::default), device, l, buffer, view, &eye, &plan);
            }
            drop(quads);
            if mark.state == D3D12_RESOURCE_STATE_PRESENT {
                l.ResourceBarrier(&[to(D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT)]);
            }
            cvr_gpu::command_resources::keep(l, &canvases);
            *lock(&HELD) = (tick_ms(), held);
        }
        DRAWN[mark.index].store(HANDLED | if plan.main { MAIN_SHOWN } else { 0 }, Relaxed);
        note_site(1);
    }
}

// ---- the eyes' images

const SUBMIT_RING: usize = cvr_gpu::SUBMIT_RING;
static XR_QUADS: Mutex<Option<SpaceQuads>> = Mutex::new(None);
/// What a submit allocator's list reads: the canvases' frames (a held one is not refilled: the capture has three a
/// channel) and their textures.
struct XrHeld {
    frames: Vec<Arc<CanvasFrame>>,
    textures: Vec<ID3D12Resource>,
    /// The submit fence value its list is done at.
    value: u64,
}
static XR_HELD: Mutex<[XrHeld; SUBMIT_RING]> =
    Mutex::new([const { XrHeld { frames: Vec::new(), textures: Vec::new(), value: 0 } }; SUBMIT_RING]);
/// A submit allocator taken for a cycle's list: the GPU is done with what its last one read, and with what every list
/// the submit fence's `completed` value has passed read (the capture's slots come free without waiting a whole ring).
pub fn xr_cycle(index: u32, completed: u64) {
    let mut held = lock(&XR_HELD);
    for (i, h) in held.iter_mut().enumerate() {
        if i == index as usize % SUBMIT_RING || (h.value != 0 && h.value <= completed) {
            h.frames.clear();
            h.textures.clear();
            h.value = 0;
        }
    }
}

/// The HUD of one cycle's images: the panels against the head located for the display, the views the pictures are
/// submitted with.
pub struct XrPlan {
    plan: Plan,
    device: *mut c_void,
    format: i32,
    pub poses: [xr::Posef; 2],
    pub fovs: [xr::Fovf; 2],
    size: [(i32, i32); 2],
}
impl XrPlan {
    /// `finished`: the copies run on another queue than the game's. `index` the submit allocator, `value` the submit
    /// fence value its list is done at.
    pub fn new(head: &xr::Posef, finished: bool, device: *mut c_void, format: i32, size: [(i32, i32); 2], index: u32, value: u64) -> XrPlan {
        let plan = plan(head, finished);
        {
            let mut held = lock(&XR_HELD);
            // On the game's queue the cycles before are queued already, ahead of any refill: only a reader on another
            // queue keeps its frames until the GPU is done with them.
            if !finished {
                for h in held.iter_mut() {
                    h.frames.clear();
                }
            }
            let h = &mut held[index as usize % SUBMIT_RING];
            h.frames = plan.shown.iter().map(|s| s.canvas.clone()).collect();
            h.textures = plan.shown.iter().filter_map(|s| s.canvas.canvas.clone()).collect();
            h.value = value;
        }
        {
            // the engine's lists do not draw now: the last one is long queued
            let mut held = lock(&HELD);
            if tick_ms().wrapping_sub(held.0) > 300 {
                held.1.clear();
            }
        }
        note_site(2);
        let none = xr::Posef { orientation: xr::Quaternionf { x: 0.0, y: 0.0, z: 0.0, w: 1.0 }, position: xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 } };
        let fov = xr::Fovf { angle_left: 0.0, angle_right: 0.0, angle_up: 0.0, angle_down: 0.0 };
        XrPlan { plan, device, format, poses: [none; 2], fovs: [fov; 2], size }
    }
    pub fn main_shown(&self) -> bool {
        self.plan.main
    }
    /// The panels drawn into the eye's image (in RENDER_TARGET).
    ///
    /// # Safety
    /// The cycle's live recording list and image.
    pub unsafe fn record(&self, list: *mut c_void, target: *mut c_void, eye: u32) {
        let e = eye as usize & 1;
        // SAFETY: the caller's list and the game's device.
        let (Some(list), Some(device)) =
            (unsafe { ID3D12GraphicsCommandList::from_raw_borrowed(&list) }, unsafe { ID3D12Device::from_raw_borrowed(&self.device) })
        else {
            return;
        };
        let (width, height) = self.size[e];
        let eye = Eye { pose: self.poses[e], fov: self.fovs[e], rect: RECT { left: 0, top: 0, right: width, bottom: height } };
        let mut quads = lock(&XR_QUADS);
        draw(quads.get_or_insert_with(SpaceQuads::default), device, list, target, DXGI_FORMAT(self.format).0, &eye, &self.plan);
    }
}

/// The manager's shutdown (its GPU work drained): the channels let go, nothing drawn until the next Present locates.
pub fn shutdown() {
    *lock(&LOCATED) = None;
    for channel in 0..place::CHANNELS as u32 {
        hud_panel::cvr_hud_panel_drop_consumer(channel);
    }
    lock(&HELD).1.clear();
    for index in 0..SUBMIT_RING as u32 {
        xr_cycle(index, u64::MAX);
    }
    *lock(&XR_QUADS) = None;
    CyberpunkVR_VehicleMinimapProjected.store(0, Relaxed);
}
