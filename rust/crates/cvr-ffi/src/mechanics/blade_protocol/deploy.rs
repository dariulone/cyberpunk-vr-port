//! Blade Protocol VR 1-to-1 Mantis Blades Deploy/Retract & Dynamic Articulation driver
//! (`init.lua:7944-8068, 8529-8688` + `blade_input.lua`).
//!
//! Drives `cvr_rig::vrik::mantis_playback::commit_pose` using Cyberpunk 2077's real
//! `melee_equip` / `melee_unequip` bone tracks and `BladeSpring` articulation in `cvr-rig`,
//! progressive draw cues (`w_cyb_mantis_mechanical` -> `whoosh_synth` -> `scrape_medium` + `whoosh_fast`),
//! extension-lock clicks, stowed closed-arm sleeves, auto-unequip via `mantis_playback::both_closed`,
//! and left-ear Kiroshi scanner (spatially disambiguated from `vr_healing.rs`).

use super::{
    dot3, len3, play_haptic, play_sound, sub3, v3_add, v3_mul, Config, HandWorldSnapshot,
};
use crate::mechanics::lobby_rtti::{self as rt, A};
use crate::mechanics::menu_rt as r;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const OPEN_SECONDS: f32 = 0.28;
const CLOSE_SECONDS: f32 = 0.32;
const TRIGGER_PRESS_THRESH: f32 = 0.55;
const TRIGGER_RELEASE_THRESH: f32 = 0.35;
/// Maximum time after squeezing trigger during which a wrist flick is accepted as a Mantis deploy/fold gesture.
/// Prevents long trigger presses (holding ADS/zoom/UI/resting finger) from spontaneously deploying Mantis Blades.
const MAX_STROKE_HOLD_SECS: f32 = 0.85;
const REARM_WAIT_SECS: f32 = 0.28;
const CLOSED_UNEQUIP_SECS: f32 = 0.12;
const CLOSED_TIMEOUT_SECS: f32 = 0.85;
const REQUEST_TIMEOUT_SECS: f32 = 1.20;
const STRONG_SUPPRESS_WINDOW: f64 = 0.35;
const MOTION_CLICK_COOLDOWN: f32 = 1.10;
/// Exact `init.lua:8614-8641` left-ear Kiroshi scanner geometry & hysteresis (yields 0.30 s to VR port gesture).
const SCANNER_EAR_RADIUS: f32 = 0.18;
const SCANNER_GRIP_ON: f32 = 0.62;
const SCANNER_GRIP_OFF: f32 = 0.42;
const SCANNER_YIELD_WAIT: f32 = 0.30;

/// Exact `init.lua:37-58`: Mantis blade-edge meshes, open mechanism shells, thermal lights, and deployed skin layers hidden while stowed.
const EDGE_MESHES_LEFT: [u64; 3] = [5_485_625_504_502_337_650, 6_561_498_289_995_154_912, 12_670_533_389_191_713_348];
const EDGE_MESHES_RIGHT: [u64; 3] = [13_873_959_305_800_823_305, 12_742_805_585_538_019_767, 6_428_493_069_994_195_059];
const MECHANISM_MESHES_LEFT: [u64; 2] = [1_493_641_883_745_618_612, 12_549_198_157_465_642_982];
const MECHANISM_MESHES_RIGHT: [u64; 2] = [17_172_489_714_109_460_529, 15_397_803_133_116_183_675];
/// Vanilla holstered Mantis forearm meshes (`a0_003_{ma,wa}__mantisblade_holstered_{left,right}.mesh`) used to sample V's real skin `meshAppearance` & `chunkMask`.
const STOWED_MESHES_LEFT: [u64; 2] = [6_425_049_843_978_974_652, 6_221_173_500_735_319_214];
const STOWED_MESHES_RIGHT: [u64; 2] = [15_245_066_974_529_976_177, 12_719_771_951_750_588_747];
const THERMAL_IDLE_FX: &str = "base\\fx\\weapons\\cyberware\\mantisblades\\idle\\w_mantisblades_idle_thermal.effect";
const HOLSTER_HANDOFF_SECS: f64 = 1.0;
const DEPLOYED_SKIN_LEFT: [u64; 5] = [
    3_423_433_941_723_271_661,
    17_846_711_017_785_137_905,
    1_748_399_154_797_644_391,
    9_226_941_075_780_524_139,
    356_199_892_077_708_724,
];
const DEPLOYED_SKIN_RIGHT: [u64; 5] = [
    6_837_157_005_374_640_834,
    2_204_778_456_280_483_454,
    5_931_927_856_048_630_436,
    17_687_735_962_381_215_728,
    11_971_601_624_094_272_895,
];

/// The chunks of the holstered arm meshes that belong to that arm.
const STOWED_CHUNKS: [u64; 2] = [15, 7];

/// Appearance and chunks of the closed arm shown while its blade is in: the player's own when they were seen.
fn sleeve_look(seen: [Option<(u64, u64)>; 2], side: usize) -> (u64, u64) {
    seen[side].unwrap_or((seen[1 - side].map_or(CName::hashed("default").0, |(look, _)| look), STOWED_CHUNKS[side]))
}

fn set_chunks(component: &Handle, mask: u64) {
    if let Some(f) = rt::field(component, "chunkMask") {
        // SAFETY: the engine's own u64 field of a live component.
        unsafe { *(f.ptr as *mut u64) = mask };
    }
    let _ = crate::engine_objects::component_refresh_appearance(component);
}

/// When to look for the parts of a stowed arm: the game attaches them late, and turns them on again with the other blade.
#[derive(Default)]
struct PartsWatch {
    stowed: Option<[bool; 2]>,
    burst: f64,
    next: f64,
}

impl PartsWatch {
    fn due(&mut self, stowed: [bool; 2], now: f64) -> bool {
        if self.stowed != Some(stowed) {
            (self.stowed, self.burst, self.next) = (Some(stowed), now + 0.25, now);
        }
        if stowed == [false; 2] || now >= self.burst && now < self.next {
            return false;
        }
        self.next = now + 0.10;
        true
    }
}

/// Exact Blade Protocol progressive draw cues (`init.lua:8800-8804`).
const DRAW_SOUND_CUES: [&[&str]; 3] = [
    &["w_cyb_mantis_mechanical"],
    &["w_cyb_mantis_whoosh_synth"],
    &["w_cyb_mantis_scrape_medium", "w_cyb_mantis_whoosh_fast"],
];

/// Exact Blade Protocol fold cues (`init.lua:8805-8807`).
const FOLD_SOUNDS: [&str; 3] = [
    "w_cyb_mantis_unequip",
    "w_cyb_mantis_whoosh_synth",
    "w_cyb_mantis_ring",
];

/// Published lock-free per-hand deployment fraction (0.0 = stowed, 1.0 = fully open) for `weapon_combat.rs`.
static DEPLOY_FRAC: [AtomicU32; 2] = [AtomicU32::new(0x3f80_0000), AtomicU32::new(0x3f80_0000)];
/// True while a hand is within the deploy/retract flick window (suppresses `strong` swing flag).
static SUPPRESS_STRONG: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

#[inline]
pub fn published_deploy(side: usize) -> f32 {
    if side < 2 {
        f32::from_bits(DEPLOY_FRAC[side].load(Ordering::Acquire))
    } else {
        1.0
    }
}

#[inline]
pub fn suppress_strong(side: usize) -> bool {
    side < 2 && SUPPRESS_STRONG[side].load(Ordering::Acquire)
}

#[inline]
fn rig_now_ms() -> u64 {
    // SAFETY: monotonic millisecond clock in cvr-rig.
    unsafe { cvr_rig::vrik::gestures::now_ms() }
}

/// Exact `blade_input.lua` omnidirectional wrist-flick integrator.
/// Integrates vector displacement rather than scalar speed so oscillating wrist tremor cancels out.
#[derive(Clone, Copy, Default, Debug)]
pub struct FlickDetector {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub count: u32,
    pub peak: f32,
    pub travel: f32,
    pub pause: f32,
}

impl FlickDetector {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Returns `true` when an intentional omnidirectional wrist flick completes.
    /// Exact formula from Blade Protocol `blade_input.lua`:
    /// `scale = 1 + (50 - clamp(sens, 0, 100)) * 0.009`
    /// triggers when `count >= 2 && peak >= 0.48 * scale && travel >= 0.105 * scale`.
    pub fn advance(&mut self, vel: [f32; 3], dt: f32, sensitivity: i32) -> bool {
        let speed = len3(vel);
        if !speed.is_finite() || speed > 12.0 || speed < 0.20 || dt <= 0.0 || dt > 0.10 {
            self.pause += dt.max(0.0);
            if !speed.is_finite() || speed > 12.0 || self.pause >= 0.16 || dt > 0.10 {
                self.x = 0.0;
                self.y = 0.0;
                self.z = 0.0;
                self.count = 0;
                self.peak = 0.0;
                self.travel = 0.0;
            }
            return false;
        }
        self.pause = 0.0;
        self.x += vel[0] * dt;
        self.y += vel[1] * dt;
        self.z += vel[2] * dt;
        self.count += 1;
        self.travel = len3([self.x, self.y, self.z]);
        if speed > self.peak {
            self.peak = speed;
        }
        let sens = (sensitivity.clamp(0, 100)) as f32;
        let scale = 1.0 + (50.0 - sens) * 0.009;
        self.count >= 2 && self.peak >= 0.48 * scale && self.travel >= 0.105 * scale
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingAction {
    Deploy,
    Retract,
}

#[derive(Clone, Copy, Debug)]
struct PendingReq {
    action: PendingAction,
    side: usize,
    paired: bool,
    remaining: f32,
}

/// Context passed into `DeployState::tick` describing active combat/traversal locks per hand.
#[derive(Clone, Copy, Default)]
pub struct DeployContext {
    pub unarmed: bool,
    pub mantis_equipped: bool,
    pub weapon_is_thermal: bool,
    pub fists_selected: bool,
    pub carried_hybrid_side: Option<usize>,
    pub climbing_sides: [bool; 2],
    pub mounting: bool,
    pub was_gripping: [bool; 2],
    pub parrying: [bool; 2],
    pub touching_world: [bool; 2],
    pub impaling: [bool; 2],
    pub dive_active: bool,
    pub leap_owns_trigger: [bool; 2],
    pub leap_owns_grip: [bool; 2],
    pub airborne: bool,
    pub dodge_active: bool,
    pub scanner_open: bool,
    pub hand_busy: [bool; 2],
    pub holster_recent: bool,
    pub weapons_forbidden: bool,
}

#[derive(Default)]
struct HandDeploy {
    open: bool,
    progress: f32,
    published_progress: f32,
    retract_clip: bool,
    draw_cue: Option<usize>,
    fold_sound_played: bool,
    flick: FlickDetector,
    stroke_active: bool,
    stroke_retract: bool,
    stroke_elapsed: f32,
    trig_down: bool,
    trig_blocked: bool,
    rearm_wait: f32,
    suppress_strong_until: f64,
    prev_track_pos: Option<[f32; 3]>,
}

#[derive(Default)]
pub struct DeployState {
    hands: [HandDeploy; 2],
    controlled: bool,
    was_mantis_equipped: bool,
    has_mantis_installed: bool,
    last_implant_check: f64,
    pending: Option<PendingReq>,
    paired_action: Option<bool>,
    closed_secs: f32,
    motion_cooldown: f32,
    cached_player_eid: u64,
    stowed_sleeves: [WeakHandle; 2],
    stowed_look: [Option<(u64, u64)>; 2],
    hidden_edge_parts: [Vec<WeakHandle>; 2],
    hidden_skin_parts: [Vec<(WeakHandle, u64)>; 2],
    parts_watch: PartsWatch,
    last_stowed_look_scan: f64,
    holster_handoff_until: f64,
    thermal_fx: [Option<Handle>; 2],
    thermal_stop_at: f64,
    thermal_suppressed: bool,
    sleeves_probed: bool,
    sleeves_visible: [Option<bool>; 2],
    scanner_held: bool,
    scanner_wait: Option<(f32, i32)>,
    pub toggle_count: u32,
}

impl DeployState {
    /// Called on menu/map/overlay/pause/vehicle/cutscene suspend so returning to gameplay never computes a fake
    /// velocity spike from pre-menu hand positions and requires releasing any held trigger before a gesture arms.
    pub fn suspend_input(&mut self) {
        self.paired_action = None;
        for h in &mut self.hands {
            h.prev_track_pos = None;
            h.stroke_active = false;
            h.stroke_elapsed = 0.0;
            h.rearm_wait = 0.0;
            h.trig_down = true;
            h.trig_blocked = true;
            h.flick.reset();
        }
    }

    pub fn reset(&mut self) {
        self.show_parts(0);
        self.show_parts(1);
        for fx in &mut self.thermal_fx {
            if let Some(h) = fx.take() {
                if !h.is_null() {
                    rt::call(&h, "Kill", &[]);
                }
            }
        }
        self.hands = [HandDeploy::default(), HandDeploy::default()];
        self.controlled = false;
        self.was_mantis_equipped = false;
        self.has_mantis_installed = false;
        self.last_implant_check = -10.0;
        self.pending = None;
        self.paired_action = None;
        self.closed_secs = 0.0;
        self.motion_cooldown = 0.0;
        self.cached_player_eid = 0;
        self.stowed_sleeves = [WeakHandle::null(), WeakHandle::null()];
        self.stowed_look = [None, None];
        self.hidden_edge_parts = [Vec::new(), Vec::new()];
        self.hidden_skin_parts = [Vec::new(), Vec::new()];
        self.parts_watch = PartsWatch::default();
        self.last_stowed_look_scan = -10.0;
        self.holster_handoff_until = 0.0;
        self.thermal_stop_at = -10.0;
        self.thermal_suppressed = false;
        self.sleeves_probed = false;
        self.sleeves_visible = [None, None];
        self.scanner_held = false;
        self.scanner_wait = None;
        for s in 0..2 {
            DEPLOY_FRAC[s].store(1.0f32.to_bits(), Ordering::Release);
            SUPPRESS_STRONG[s].store(false, Ordering::Release);
        }
        cvr_rig::vrik::mantis_playback::reset_all();
    }

    pub fn was_mantis_equipped(&self) -> bool {
        self.was_mantis_equipped
    }

    pub fn has_mantis_installed(&self) -> bool {
        self.has_mantis_installed
    }

    pub fn progress(&self, side: usize) -> f32 {
        self.hands[side].progress
    }

    pub fn goal_open(&self, side: usize) -> bool {
        side < 2 && self.hands[side].open
    }

    pub fn is_open(&self, side: usize) -> bool {
        side < 2 && self.hands[side].open && self.hands[side].progress >= 0.80
    }

    /// Exact `init.lua:1554`: climb/combat-ready deployed check (`goal == 1 && progress >= 0.97`).
    pub fn is_climb_ready(&self, side: usize) -> bool {
        side < 2 && self.hands[side].open && self.hands[side].progress >= 0.97
    }

    /// Exact `init.lua:7981-7989`: claim animation control at open (`true`) or closed (`false`).
    fn claim_animation(&mut self, active: bool) {
        self.controlled = true;
        let val = if active { 1.0 } else { 0.0 };
        for h in &mut self.hands {
            h.open = active;
            h.progress = val;
            h.published_progress = val;
            h.retract_clip = false;
            h.draw_cue = None;
            h.fold_sound_played = false;
            h.flick.reset();
            h.stroke_active = false;
        }
    }

    /// Release animation control back to stock full-open pose (`commit_pose(-1, -1)`).
    fn release_animation(&mut self) {
        self.controlled = false;
        self.closed_secs = 0.0;
        self.paired_action = None;
        for s in 0..2 {
            self.hands[s].open = false;
            self.hands[s].progress = 0.0;
            self.hands[s].published_progress = 0.0;
            self.hands[s].retract_clip = false;
            self.hands[s].draw_cue = None;
            self.hands[s].fold_sound_played = false;
            self.hands[s].flick.reset();
            self.hands[s].stroke_active = false;
            DEPLOY_FRAC[s].store(1.0f32.to_bits(), Ordering::Release);
            SUPPRESS_STRONG[s].store(false, Ordering::Release);
        }
        let now_ms = rig_now_ms();
        cvr_rig::vrik::mantis_playback::commit_pose(-1.0, false, -1.0, false, 0.0, 0.0, 0, 0, [false; 2], now_ms);
    }

    /// Exact `init.lua:7991-7998`: latch `retract_clip` on endpoints and arm progressive `draw_cue`.
    fn set_goal(&mut self, side: usize, open: bool, now: f64) {
        let h = &mut self.hands[side];
        if h.progress == 0.0 || h.progress == 1.0 {
            h.retract_clip = !open;
        }
        if !open {
            h.draw_cue = None;
        } else if !h.open && h.progress == 0.0 {
            h.draw_cue = Some(1);
        }
        let changed = h.open != open;
        h.open = open;
        h.suppress_strong_until = now + STRONG_SUPPRESS_WINDOW;
        if changed {
            self.toggle_count += 1;
        }
    }

    /// Force-set a hand's open/closed target (used by `bp deploy`/`bp retract` dev_cmd).
    pub fn set_target(&mut self, player: &Handle, side: usize, open: bool, instant: bool, now: f64) {
        if side >= 2 {
            return;
        }
        if !self.controlled {
            self.claim_animation(self.was_mantis_equipped);
        }
        let prev_open = self.hands[side].open;
        self.set_goal(side, open, now);
        if instant {
            let val = if open { 1.0 } else { 0.0 };
            self.hands[side].progress = val;
            self.hands[side].published_progress = val;
            self.hands[side].draw_cue = None;
            if prev_open != open {
                if open {
                    for cue in DRAW_SOUND_CUES {
                        for s in cue {
                            play_sound(player, s);
                        }
                    }
                    play_haptic(if side == 0 { 1 } else { 2 }, 0.72, 42.0);
                } else {
                    for s in FOLD_SOUNDS {
                        play_sound(player, s);
                    }
                    play_haptic(if side == 0 { 1 } else { 2 }, 0.45, 28.0);
                }
            }
        }
        self.hands[side].flick.reset();
        self.hands[side].stroke_active = false;
        let now_ms = rig_now_ms();
        cvr_rig::vrik::mantis_playback::commit_pose(
            self.hands[0].progress,
            self.hands[0].retract_clip,
            self.hands[1].progress,
            self.hands[1].retract_clip,
            0.0,
            0.0,
            0,
            0,
            [false; 2],
            now_ms,
        );
        DEPLOY_FRAC[side].store(self.hands[side].progress.to_bits(), Ordering::Release);
    }

    /// Cached check (every 2 s) for whether the player currently has `Cyb_MantisBlades` installed in `ArmsCW`.
    fn probe_mantis_installed(&mut self, player: &Handle, now: f64) {
        if now - self.last_implant_check < 2.0 && self.last_implant_check > 0.0 {
            return;
        }
        self.last_implant_check = now;
        self.has_mantis_installed = false;
        if player.is_null() {
            return;
        }
        let eq = rt::static_call("EquipmentSystem", "GetData", &[A::H(player)])
            .map(|o| crate::mechanics::lobby_rtti::Val::of(&o).handle())
            .unwrap_or_else(Handle::null);
        if eq.is_null() {
            return;
        }
        let area = r::ev("gamedataEquipmentArea", "ArmsCW");
        let id = rt::call_typed(&eq, "GetActiveItem", &["gamedataEquipmentArea"], &[A::N(area)])
            .map(|o| r::Id16::of(&crate::mechanics::lobby_rtti::Val::of(&o)))
            .unwrap_or_default();
        if !rt::static_call("ItemID", "IsValid", &[id.a()])
            .is_some_and(|o| crate::mechanics::lobby_rtti::Val::of(&o).bool())
        {
            return;
        }
        let mantis_ty = r::ev("gamedataItemType", "Cyb_MantisBlades");
        self.has_mantis_installed = rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(mantis_ty)])
            .is_some_and(|o| crate::mechanics::lobby_rtti::Val::of(&o).bool());
    }

    /// Probe `pco_mantis_stowed_{left,right}` + vanilla edge/mechanism meshes, thermal lights, and deployed skin layers (`init.lua:37-123`).
    fn ensure_sleeves(&mut self, player: &Handle, player_eid: u64) {
        if self.cached_player_eid != player_eid {
            self.cached_player_eid = player_eid;
            self.stowed_sleeves = [WeakHandle::null(), WeakHandle::null()];
            self.stowed_look = [None, None];
            self.hidden_edge_parts = [Vec::new(), Vec::new()];
            self.hidden_skin_parts = [Vec::new(), Vec::new()];
            self.parts_watch = PartsWatch::default();
            self.last_stowed_look_scan = -10.0;
            self.sleeves_probed = false;
            self.sleeves_visible = [None, None];
            self.last_implant_check = -10.0;
            self.pending = None;
            self.closed_secs = 0.0;
        }
        if self.sleeves_probed || player.is_null() {
            return;
        }
        self.sleeves_probed = true;
        const NAMES: [&str; 2] = ["pco_mantis_stowed_left", "pco_mantis_stowed_right"];
        for side in 0..2 {
            let comp = rt::obj(player, "FindComponentByName", &[A::Name(CName::hashed(NAMES[side]).0)]);
            if !comp.is_null() {
                self.stowed_sleeves[side] = WeakHandle::from_handle(&comp);
            }
        }
    }

    /// Sample V's real skin `meshAppearance` + non-zero `chunkMask` from the holstered Mantis arm mesh (`init.lua:151-178`).
    fn sample_stowed_skin_look(&mut self, player: &Handle) {
        if player.is_null() {
            return;
        }
        let mut owners: Vec<Handle> = vec![player.clone()];
        for slot in ["AttachmentSlots.LeftArm", "AttachmentSlots.RightArm"] {
            let it = crate::mechanics::belt::in_slot(player, slot);
            if !it.is_null() {
                owners.push(it);
            }
        }
        for owner in &owners {
            for &[inst, _] in unsafe { crate::anim_lookup::components(owner.instance as usize) } {
                if inst == 0 {
                    continue;
                }
                let h = unsafe { Handle::from_instance(inst as *mut _) };
                if h.is_null() || (!r::is_a(&h, "entMeshComponent") && !r::is_a(&h, "entSkinnedMeshComponent")) {
                    continue;
                }
                let cname = rt::field(&h, "name")
                    .map(|f| unsafe { *(f.ptr as *const u64) })
                    .unwrap_or(0);
                if cname == CName::hashed("pco_mantis_stowed_left").0 || cname == CName::hashed("pco_mantis_stowed_right").0 {
                    continue;
                }
                let mh = rt::field(&h, "mesh")
                    .map(|f| unsafe { *(f.ptr as *const u64) })
                    .unwrap_or(0);
                let side = if STOWED_MESHES_LEFT.contains(&mh) {
                    0usize
                } else if STOWED_MESHES_RIGHT.contains(&mh) {
                    1usize
                } else {
                    continue;
                };
                let mask = rt::field(&h, "chunkMask")
                    .map(|f| unsafe { *(f.ptr as *const u64) })
                    .unwrap_or(0);
                let app = rt::field(&h, "meshAppearance")
                    .map(|f| unsafe { *(f.ptr as *const u64) })
                    .unwrap_or(0);
                if mask != 0 && app != 0 {
                    self.stowed_look[side] = Some((app, mask));
                }
            }
        }
    }

    /// Turn off what a stowed arm must not show. Only what is on now: that is what `show_parts` gives back.
    fn hide_stowed_parts(&mut self, player: &Handle, stowed: [bool; 2]) {
        let mut owners: Vec<Handle> = vec![player.clone()];
        for slot in [
            "AttachmentSlots.WeaponRight",
            "AttachmentSlots.WeaponLeft",
            "AttachmentSlots.LeftArm",
            "AttachmentSlots.RightArm",
        ] {
            let it = crate::mechanics::belt::in_slot(player, slot);
            if !it.is_null() {
                owners.push(it);
            }
        }
        let lights = [CName::hashed("Light1L_Heat_Blade").0, CName::hashed("Light1R_Heat_Blade").0];
        let same = |w: &WeakHandle, h: &Handle| w.lock().instance == h.instance;
        for owner in &owners {
            for &[inst, _] in unsafe { crate::anim_lookup::components(owner.instance as usize) } {
                if inst == 0 {
                    continue;
                }
                let h = unsafe { Handle::from_instance(inst as *mut _) };
                if h.is_null() {
                    continue;
                }
                let read = |name: &str| rt::field(&h, name).map(|f| unsafe { *(f.ptr as *const u64) });
                let name = read("name").unwrap_or(0);
                let mut edge = lights.iter().position(|&l| l == name);
                let mut skin = None;
                if edge.is_none() {
                    if !r::is_a(&h, "entMeshComponent") && !r::is_a(&h, "entSkinnedMeshComponent") {
                        continue;
                    }
                    let mesh = read("mesh").unwrap_or(0);
                    if EDGE_MESHES_LEFT.contains(&mesh) || MECHANISM_MESHES_LEFT.contains(&mesh) {
                        edge = Some(0);
                    } else if EDGE_MESHES_RIGHT.contains(&mesh) || MECHANISM_MESHES_RIGHT.contains(&mesh) {
                        edge = Some(1);
                    } else if DEPLOYED_SKIN_LEFT.contains(&mesh) {
                        skin = Some(0);
                    } else if DEPLOYED_SKIN_RIGHT.contains(&mesh) {
                        skin = Some(1);
                    }
                }
                if let Some(side) = edge.filter(|&s| stowed[s]) {
                    if r::b(&h, "IsEnabled", &[]) {
                        rt::call(&h, "Toggle", &[A::B(false)]);
                        if !self.hidden_edge_parts[side].iter().any(|w| same(w, &h)) {
                            self.hidden_edge_parts[side].push(WeakHandle::from_handle(&h));
                        }
                    }
                } else if let Some(side) = skin.filter(|&s| stowed[s]) {
                    let mask = read("chunkMask").unwrap_or(0);
                    if mask != 0 {
                        set_chunks(&h, 0);
                        self.hidden_skin_parts[side].retain(|(w, _)| !same(w, &h));
                        self.hidden_skin_parts[side].push((WeakHandle::from_handle(&h), mask));
                    }
                }
            }
        }
    }

    fn show_parts(&mut self, side: usize) {
        for w in std::mem::take(&mut self.hidden_edge_parts[side]) {
            let c = w.lock();
            if !c.is_null() {
                rt::call(&c, "Toggle", &[A::B(true)]);
            }
        }
        for (w, mask) in std::mem::take(&mut self.hidden_skin_parts[side]) {
            let c = w.lock();
            if !c.is_null() {
                set_chunks(&c, mask);
            }
        }
    }

    fn sync_sleeves(&mut self, player: &Handle, mantis_equipped: bool, now: f64) {
        if !mantis_equipped {
            self.parts_watch = PartsWatch::default();
            if self.has_mantis_installed
                && (self.stowed_look[0].is_none() || self.stowed_look[1].is_none())
                && (self.last_stowed_look_scan <= 0.0 || (now - self.last_stowed_look_scan) >= 2.0)
            {
                self.last_stowed_look_scan = now;
                self.sample_stowed_skin_look(player);
            }
        }
        let stowed = [0, 1].map(|s| mantis_equipped && self.hands[s].progress <= 0.14);
        for side in 0..2 {
            if self.sleeves_visible[side] == Some(stowed[side]) {
                continue;
            }
            // Exact `init.lua:241-280`: `pco_mantis_stowed_{left,right}` is authored with `isEnabled=1, chunkMask=0`;
            // drive it via `chunkMask` + V's sampled skin `meshAppearance` + `component_change_appearance`/`refresh_appearance`!
            let comp = self.stowed_sleeves[side].lock();
            if !comp.is_null() {
                if stowed[side] {
                    let (look, mask) = sleeve_look(self.stowed_look, side);
                    if let Some(f) = rt::field(&comp, "chunkMask") {
                        unsafe { *(f.ptr as *mut u64) = mask };
                    }
                    rt::call(&comp, "Toggle", &[A::B(true)]);
                    if !crate::engine_objects::component_change_appearance(&comp, look, false) {
                        let _ = crate::engine_objects::component_refresh_appearance(&comp);
                    }
                } else {
                    set_chunks(&comp, 0);
                }
            }
            if !stowed[side] {
                self.show_parts(side);
            }
            self.sleeves_visible[side] = Some(stowed[side]);
        }
        if self.parts_watch.due(stowed, now) {
            self.hide_stowed_parts(player, stowed);
        }
    }

    /// Exact `init.lua:717-864`: when Thermal Mantis Blades are equipped and only 1 arm is deployed, suppress
    /// vanilla's shared `idle_thermal` weapon effect and spawn per-arm `w_mantisblades_idle_thermal.effect` on `fx_slots`.
    fn sync_thermal(&mut self, player: &Handle, weapon_is_thermal: bool, mantis_equipped: bool, now: f64) {
        let open_l = mantis_equipped && self.hands[0].progress > 0.14;
        let open_r = mantis_equipped && self.hands[1].progress > 0.14;
        let need_per_arm = mantis_equipped && weapon_is_thermal && (open_l != open_r);
        let weapon = if mantis_equipped && weapon_is_thermal {
            crate::mechanics::frame_active_weapon(player).unwrap_or_else(|_| Handle::null())
        } else {
            Handle::null()
        };
        if !need_per_arm {
            for side in 0..2 {
                if let Some(fx) = self.thermal_fx[side].take() {
                    if !fx.is_null() {
                        rt::call(&fx, "Kill", &[]);
                    }
                }
            }
            if self.thermal_suppressed {
                self.thermal_suppressed = false;
                if open_l && open_r && !weapon.is_null() {
                    rt::static_call(
                        "GameObjectEffectHelper",
                        "StartEffectEvent",
                        &[A::H(&weapon), A::Name(CName::hashed("idle_thermal").0)],
                    );
                }
            }
            return;
        }
        if !weapon.is_null() && (!self.thermal_suppressed || (now - self.thermal_stop_at) >= 0.30) {
            self.thermal_stop_at = now;
            self.thermal_suppressed = true;
            rt::static_call(
                "GameObjectEffectHelper",
                "StopEffectEvent",
                &[A::H(&weapon), A::Name(CName::hashed("idle_thermal").0)],
            );
            rt::static_call(
                "GameObjectEffectHelper",
                "BreakEffectLoopEvent",
                &[A::H(&weapon), A::Name(CName::hashed("idle_thermal").0)],
            );
        }
        let fx_slots = if !weapon.is_null() {
            rt::obj(&weapon, "FindComponentByName", &[A::Name(CName::hashed("fx_slots").0)])
        } else {
            Handle::null()
        };
        const SLOTS: [&str; 2] = ["mantis_main_L", "mantis_main_R"];
        for side in 0..2 {
            let want = if side == 0 { open_l } else { open_r };
            if !want {
                if let Some(fx) = self.thermal_fx[side].take() {
                    if !fx.is_null() {
                        rt::call(&fx, "Kill", &[]);
                    }
                }
                continue;
            }
            if fx_slots.is_null() {
                continue;
            }
            let Some(xf) = crate::blade_natives::slot_frame(fx_slots.instance, CName::hashed(SLOTS[side]).0) else {
                continue;
            };
            let mut pos = xf.position();
            let q = xf.orientation();
            if side == 1 {
                let off = super::qrot(q, [0.025, 0.0, 0.0]);
                pos = v3_add(pos, off);
            }
            if let Some(ref fx) = self.thermal_fx[side] {
                if !fx.is_null() {
                    let wt = crate::mechanics::reload_core::world_bytes(
                        [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])],
                        [f64::from(q[0]), f64::from(q[1]), f64::from(q[2]), f64::from(q[3])],
                    );
                    rt::call(fx, "UpdateTransform", &[A::P(wt.as_ptr().cast())]);
                    continue;
                }
            }
            self.thermal_fx[side] = super::spawn_fx_quat(THERMAL_IDLE_FX, pos, q);
        }
    }

    /// Per-hand Trigger + omnidirectional wrist flick gesture recognizer.
    /// Hardened against spontaneous activations (Issue #617):
    /// - One trigger squeeze may fire at most once (no auto-rearm while trigger stays held).
    /// - Long trigger holds expire after `MAX_STROKE_HOLD_SECS` until released.
    fn poll_gesture(
        h: &mut HandDeploy,
        trigger: f32,
        vel: [f32; 3],
        valid: bool,
        retract: bool,
        open_sens: i32,
        close_sens: i32,
        dt: f32,
    ) -> Option<bool> {
        if !valid {
            h.trig_down = true;
            h.trig_blocked = true;
            h.stroke_active = false;
            h.stroke_elapsed = 0.0;
            h.rearm_wait = 0.0;
            h.flick.reset();
            return None;
        }
        if trigger < TRIGGER_RELEASE_THRESH {
            h.trig_down = false;
            h.trig_blocked = false;
            h.stroke_active = false;
            h.stroke_elapsed = 0.0;
            h.rearm_wait = 0.0;
            h.flick.reset();
            return None;
        }
        if trigger >= TRIGGER_PRESS_THRESH && !h.trig_blocked && !h.stroke_active && !h.trig_down {
            h.trig_down = true;
            h.stroke_active = true;
            h.stroke_retract = retract;
            h.stroke_elapsed = 0.0;
            h.flick.reset();
        }
        if !h.stroke_active {
            return None;
        }
        h.stroke_elapsed += dt.max(0.0);
        if h.stroke_elapsed > MAX_STROKE_HOLD_SECS {
            h.stroke_active = false;
            h.trig_blocked = true;
            h.flick.reset();
            return None;
        }
        if h.stroke_retract != retract {
            h.stroke_active = false;
            h.trig_blocked = true;
            h.flick.reset();
            return None;
        }
        let sens = if retract { close_sens } else { open_sens };
        if h.flick.advance(vel, dt, sens) {
            let detected_open = !h.stroke_retract;
            h.stroke_active = false;
            h.trig_blocked = true;
            h.flick.reset();
            return Some(detected_open);
        }
        None
    }

    /// Exact `init.lua:4991-5000`: MotionMode code shared with `articulation.hpp`.
    fn motion_mode(
        &self,
        side: usize,
        ctx: &DeployContext,
        snap: &HandWorldSnapshot,
        dyn_on: bool,
        amp: f32,
    ) -> i32 {
        if !dyn_on || amp <= 0.0 || self.hands[side].progress != 1.0 || !snap.valid || !snap.hand_valid[side] {
            return 0; // Off
        }
        if ctx.climbing_sides[0]
            || ctx.climbing_sides[1]
            || ctx.mounting
            || ctx.parrying[side]
            || ctx.dive_active
            || ctx.impaling[side]
        {
            return 2; // Hold
        }
        if ctx.touching_world[side] {
            return 3; // Contact
        }
        1 // Free
    }

    /// Exact `init.lua:8006-8068`: advance `progress`, commit real CDPR pose & `BladeSpring`, play cues.
    fn drive_animation(
        &mut self,
        cfg: &Config,
        ctx: &DeployContext,
        snap: &HandWorldSnapshot,
        player: Option<&Handle>,
        dt: f32,
        now_ms: u64,
    ) {
        let mut cues = [false; 3];
        for side in 0..2 {
            let h = &mut self.hands[side];
            let seconds = if h.retract_clip { CLOSE_SECONDS } else { OPEN_SECONDS };
            let goal: f32 = if h.open { 1.0 } else { 0.0 };
            let prior = h.progress;
            let step = if dt > 0.0 { dt / seconds } else { 0.0 };
            h.progress = goal.clamp(prior - step, prior + step);
            while let Some(cue) = h.draw_cue {
                if player.is_none() || h.progress <= prior || h.progress < (cue as f32 - 1.0) / 23.0 {
                    break;
                }
                if cue >= 1 && cue <= DRAW_SOUND_CUES.len() {
                    cues[cue - 1] = true;
                }
                h.draw_cue = if cue < DRAW_SOUND_CUES.len() { Some(cue + 1) } else { None };
            }
            if prior != goal && h.progress == goal {
                play_haptic(if side == 0 { 1 } else { 2 }, 0.40, 22.0);
            }
            DEPLOY_FRAC[side].store(h.progress.to_bits(), Ordering::Release);
        }

        // Exact `init.lua:8006-8030` dynamic articulation + `commit_pose`
        self.motion_cooldown = (self.motion_cooldown - dt).max(0.0);
        let dyn_on = cfg.dynamic_blades.load(Ordering::Relaxed);
        let amp = (cfg.blade_amplitude.load(Ordering::Relaxed).clamp(0, 100) as f32) * 0.01;
        let resp = (cfg.blade_response.load(Ordering::Relaxed).clamp(0, 100) as f32) * 0.01;
        let use_dynamic = player.is_some()
            && dt > 0.0
            && dt <= 0.12
            && dyn_on
            && amp > 0.0
            && (self.hands[0].progress == 1.0
                || self.hands[1].progress == 1.0
                || (self.hands[0].retract_clip && self.hands[0].progress > 0.72)
                || (self.hands[1].retract_clip && self.hands[1].progress > 0.72));

        let (mode_l, mode_r, call_amp, call_resp) = if use_dynamic {
            (
                self.motion_mode(0, ctx, snap, dyn_on, amp),
                self.motion_mode(1, ctx, snap, dyn_on, amp),
                amp,
                resp,
            )
        } else {
            (0, 0, 0.0, 0.0)
        };

        let flags = cvr_rig::vrik::mantis_playback::commit_pose(
            self.hands[0].progress,
            self.hands[0].retract_clip,
            self.hands[1].progress,
            self.hands[1].retract_clip,
            call_amp,
            call_resp,
            mode_l,
            mode_r,
            ctx.impaling,
            now_ms,
        );

        if flags >= 0 {
            if let Some(pl) = player {
                if use_dynamic
                    && (flags & 3) != 0
                    && self.motion_cooldown <= 0.0
                    && self.hands[0].progress == (if self.hands[0].open { 1.0 } else { 0.0 })
                    && self.hands[1].progress == (if self.hands[1].open { 1.0 } else { 0.0 })
                {
                    self.motion_cooldown = MOTION_CLICK_COOLDOWN;
                    play_sound(pl, DRAW_SOUND_CUES[0][0]);
                }

                let mut folding = false;
                for h in &mut self.hands {
                    if h.progress == 1.0 {
                        h.fold_sound_played = false;
                    } else if h.progress < h.published_progress && !h.fold_sound_played {
                        h.fold_sound_played = true;
                        folding = true;
                    }
                    h.published_progress = h.progress;
                }
                for (i, triggered) in cues.iter().enumerate() {
                    if *triggered {
                        for snd in DRAW_SOUND_CUES[i] {
                            play_sound(pl, snd);
                        }
                    }
                }
                if folding {
                    for snd in FOLD_SOUNDS {
                        play_sound(pl, snd);
                    }
                }
            }
        }
    }

    /// Main per-frame update: handles unarmed Trigger+flick Mantis deploy, equipped per-hand
    /// fold/unfold with exact CDPR tracks + dynamic `BladeSpring`, auto-unequip via `both_closed`,
    /// stowed sleeves, and left-ear Kiroshi scanner.
    #[allow(clippy::too_many_arguments)]
    pub fn tick<F>(
        &mut self,
        cfg: &Config,
        player: &Handle,
        player_eid: u64,
        ctx: &DeployContext,
        snap: &HandWorldSnapshot,
        triggers: [f32; 2],
        grips: [f32; 2],
        dt: f32,
        now: f64,
        mut filter_fold: F,
    ) where
        F: FnMut(usize, bool, f32) -> bool,
    {
        self.ensure_sleeves(player, player_eid);
        if ctx.mantis_equipped {
            self.has_mantis_installed = true;
        } else {
            self.probe_mantis_installed(player, now);
        }

        // Advance pending EquipmentSystem request confirmation / timeout (`init.lua:8497-8527`).
        if let Some(mut pend) = self.pending {
            let confirmed = match pend.action {
                PendingAction::Deploy => ctx.mantis_equipped,
                PendingAction::Retract => !ctx.mantis_equipped,
            };
            pend.remaining -= dt;
            if confirmed {
                self.pending = None;
                for s in 0..2 {
                    if self.hands[s].trig_down {
                        self.hands[s].rearm_wait = self.hands[s].rearm_wait.max(REARM_WAIT_SECS);
                    }
                }
            } else if pend.remaining <= 0.0 {
                self.pending = None;
                if pend.action == PendingAction::Deploy && !ctx.mantis_equipped {
                    self.release_animation();
                }
            } else {
                self.pending = Some(pend);
            }
        }

        // Release animation control when Mantis unequipped (with 1.0 s `holsterHandoff` hold after fold-retract so unequip never pops open).
        if !ctx.mantis_equipped {
            if self.was_mantis_equipped {
                self.was_mantis_equipped = false;
                if !self.pending.is_some_and(|p| p.action == PendingAction::Deploy) {
                    if self.controlled && !self.hands[0].open && !self.hands[1].open {
                        self.holster_handoff_until = now + HOLSTER_HANDOFF_SECS;
                    } else {
                        self.holster_handoff_until = 0.0;
                        self.release_animation();
                    }
                }
                self.sync_sleeves(player, false, now);
                self.sync_thermal(player, false, false, now);
            } else {
                // Keep sampling V's skin appearance/mask from holstered arms while Mantis is unequipped (rate-limited).
                if self.has_mantis_installed
                    && (self.stowed_look[0].is_none() || self.stowed_look[1].is_none())
                    && (self.last_stowed_look_scan <= 0.0 || (now - self.last_stowed_look_scan) >= 2.0)
                {
                    self.last_stowed_look_scan = now;
                    self.sample_stowed_skin_look(player);
                }
                if self.holster_handoff_until > 0.0 && now >= self.holster_handoff_until {
                    self.holster_handoff_until = 0.0;
                    if !self.pending.is_some_and(|p| p.action == PendingAction::Deploy) {
                        self.release_animation();
                    }
                }
            }
        } else if !self.was_mantis_equipped {
            self.was_mantis_equipped = true;
            self.holster_handoff_until = 0.0;
            self.closed_secs = 0.0;
            // If native B / weapon wheel equipped Mantis without our pre-armed deploy, claim open!
            if !self.controlled {
                self.claim_animation(true);
            }
        }

        let open_sens = cfg.open_sensitivity.load(Ordering::Relaxed);
        let close_sens = cfg.close_sensitivity.load(Ordering::Relaxed);

        // Compute per-hand tracking velocities (always updated so flick never sees stale jump).
        let mut hand_vels = [[0.0f32; 3]; 2];
        for side in 0..2 {
            let h = &mut self.hands[side];
            let valid = snap.valid && snap.hand_valid[side];
            if valid && dt > 1e-4 && dt <= 0.12 {
                let cur = snap.hand_track_pos[side];
                hand_vels[side] = match h.prev_track_pos {
                    Some(prev) => v3_mul(sub3(cur, prev), 1.0 / dt),
                    None => [0.0; 3],
                };
                h.prev_track_pos = Some(cur);
            } else if !valid {
                h.prev_track_pos = None;
            }
        }

        // Paired triggers lock (`init.lua:8529-8541`).
        let paired_triggers = triggers[0] >= TRIGGER_PRESS_THRESH && triggers[1] >= TRIGGER_PRESS_THRESH;
        if self.controlled && paired_triggers && !ctx.dive_active {
            if self.pending.is_some_and(|p| p.action == PendingAction::Deploy) {
                self.paired_action = Some(true);
            } else if self.paired_action == Some(false) && !self.hands[0].open && !self.hands[1].open {
                self.paired_action = None;
            } else if self.paired_action == Some(true) && self.hands[0].open && self.hands[1].open {
                self.paired_action = None;
            }
            if self.paired_action.is_none() {
                self.paired_action = Some(!(self.hands[0].open || self.hands[1].open));
            }
        } else {
            self.paired_action = None;
        }

        let can_unarmed_deploy = !ctx.mantis_equipped && ctx.unarmed && self.has_mantis_installed;
        let can_poll = ctx.mantis_equipped || can_unarmed_deploy;

        if can_poll {
            let now_ms = rig_now_ms();
            for side in 0..2 {
                let retract = if self.controlled { self.hands[side].open } else { ctx.mantis_equipped };
                let hold = ctx.climbing_sides[side];
                let free_at_wall = !ctx.mounting && !hold && ctx.climbing_sides[1 - side];
                let was_gripping = free_at_wall && ctx.was_gripping[side];
                let grip_cut = if free_at_wall && !was_gripping { 0.62 } else { 0.42 };
                let reserving_slide = self.controlled
                    && ctx.mantis_equipped
                    && retract
                    && (hold || grips[side] >= grip_cut);
                let dash_protects_blade = ctx.dive_active
                    || ctx.leap_owns_grip[side]
                    || (retract
                        && (ctx.dodge_active
                            || ctx.leap_owns_trigger[side]
                            || (ctx.airborne && !free_at_wall)));
                let trigger_deploy_off = !cfg.trigger_deploy.load(Ordering::Relaxed);
                let heal_blocks = crate::mechanics::vr_healing::holding_hand(side);
                // When carrying an open Hybrid blade unarmed, that arm's flick belongs to Hybrid (retract), NOT native Mantis deploy!
                let hybrid_owns_arm = !ctx.mantis_equipped && ctx.carried_hybrid_side == Some(side);
                let unarmed_forbidden = !ctx.mantis_equipped && ctx.weapons_forbidden;

                let blocked = trigger_deploy_off
                    || ctx.fists_selected
                    || ctx.scanner_open
                    || ctx.hand_busy[side]
                    || ctx.holster_recent
                    || unarmed_forbidden
                    || dash_protects_blade
                    || reserving_slide
                    || heal_blocks
                    || hybrid_owns_arm;
                let action = if blocked {
                    let down = triggers[side] >= TRIGGER_RELEASE_THRESH;
                    let h = &mut self.hands[side];
                    h.trig_down = down;
                    h.trig_blocked = (blocked && !reserving_slide) && down;
                    h.stroke_active = false;
                    h.stroke_elapsed = 0.0;
                    h.flick.reset();
                    None
                } else {
                    let mut raw_act = Self::poll_gesture(
                        &mut self.hands[side],
                        triggers[side],
                        hand_vels[side],
                        snap.valid && snap.hand_valid[side],
                        retract,
                        open_sens,
                        close_sens,
                        dt,
                    );
                    if retract {
                        if raw_act == Some(false) {
                            if !filter_fold(side, true, dt) {
                                raw_act = None;
                            }
                        } else if raw_act.is_none() && filter_fold(side, false, dt) {
                            raw_act = Some(false);
                        }
                    }
                    raw_act
                };

                if let Some(want_open) = action {
                    let blocked_by_paired = want_open && self.paired_action == Some(false);
                    let pending_ok = self.pending.is_none()
                        || (self.controlled && self.pending.is_some_and(|p| p.action == PendingAction::Deploy));
                    if !blocked_by_paired && pending_ok {
                        if !self.controlled {
                            // Exact `init.lua:9116-9125`: pre-arm both closed poses (preserving any carried open Hybrid arm at 1.0!),
                            // then open ONLY the flicking arm (even when paired_triggers is true, the second arm opens on its own flick!).
                            if !crate::mechanics::arm_b::melee_arm_allowed(player) {
                                continue;
                            }
                            self.claim_animation(false);
                            if let Some(carry) = ctx.carried_hybrid_side {
                                if carry < 2 && carry != side {
                                    self.hands[carry].open = true;
                                    self.hands[carry].progress = 1.0;
                                    self.hands[carry].published_progress = 1.0;
                                }
                            }
                            if paired_triggers {
                                self.paired_action = Some(true);
                            }
                            self.set_goal(side, true, now);
                            self.drive_animation(cfg, ctx, snap, None, 0.0, now_ms);
                            self.pending = Some(PendingReq {
                                action: PendingAction::Deploy,
                                side,
                                paired: paired_triggers,
                                remaining: REQUEST_TIMEOUT_SECS,
                            });
                            crate::mechanics::holster::equip_request(player, "RequestActiveMeleeware");
                            cvr_host::log!(
                                "[blade_protocol] unarmed deploy flick side={} paired={} -> RequestActiveMeleeware\n",
                                side,
                                paired_triggers
                            );
                        } else {
                            self.set_goal(side, want_open, now);
                        }
                    }
                }
            }
        } else {
            for side in 0..2 {
                let h = &mut self.hands[side];
                h.stroke_active = false;
                h.stroke_elapsed = 0.0;
                h.flick.reset();
                if triggers[side] < TRIGGER_RELEASE_THRESH {
                    h.trig_down = false;
                    h.trig_blocked = false;
                    h.rearm_wait = 0.0;
                } else {
                    // Latch held trigger while holding another weapon so holstering mid-squeeze never arms unarmed deploy.
                    h.trig_down = true;
                    h.trig_blocked = true;
                }
            }
        }

        if !self.controlled {
            return;
        }

        let now_ms = rig_now_ms();
        let drive_dt = if ctx.mantis_equipped { dt } else { 0.0 };
        let drive_player = ctx.mantis_equipped.then_some(player);
        self.drive_animation(cfg, ctx, snap, drive_player, drive_dt, now_ms);

        for side in 0..2 {
            let sup = now < self.hands[side].suppress_strong_until || self.hands[side].progress < 0.85;
            SUPPRESS_STRONG[side].store(sup, Ordering::Release);
        }

        if !ctx.mantis_equipped {
            return;
        }

        // Exact `init.lua:8664-8687`: auto-unequip once BOTH arms have fully folded away AND VRIK confirmed closed!
        if self.pending.is_none()
            && !self.hands[0].open
            && !self.hands[1].open
            && self.hands[0].progress <= 0.001
            && self.hands[1].progress <= 0.001
        {
            self.closed_secs += dt;
            let pose_closed =
                self.closed_secs >= CLOSED_UNEQUIP_SECS && cvr_rig::vrik::mantis_playback::both_closed(now_ms);
            if pose_closed || self.closed_secs >= CLOSED_TIMEOUT_SECS {
                self.closed_secs = 0.0;
                self.pending = Some(PendingReq {
                    action: PendingAction::Retract,
                    side: 1,
                    paired: true,
                    remaining: REQUEST_TIMEOUT_SECS,
                });
                crate::mechanics::holster::holster_melee(player);
                cvr_host::log!(
                    "[blade_protocol] both Mantis arms folded (confirmed={}) -> UnequipWeapon\n",
                    pose_closed
                );
            }
        } else {
            self.closed_secs = 0.0;
        }

        self.sync_sleeves(player, true, now);
        self.sync_thermal(player, ctx.weapon_is_thermal, true, now);
    }

    pub fn is_ui_scanner_open() -> bool {
        is_ui_scanner_visible()
    }

    /// Exact `init.lua:8590-8642` + `hybrid_combat.reds:477-518`:
    /// Left grip rising edge (`0.62 / 0.42`) within `0.18 m` of `head - 0.085*right - 0.05*fwd`; waits `0.30 s`
    /// to yield priority to the VR port's native scanner gesture (checking `PlayerVisionModeController` + `UI_Scanner`).
    /// Armed whenever native OR hybrid Mantis blades are open (and while scanner is already open).
    pub fn tick_ear_scanner_public(
        &mut self,
        player: &Handle,
        snap: &HandWorldSnapshot,
        left_grip: f32,
        dt: f32,
        armed: bool,
    ) {
        let pressed = left_grip >= if self.scanner_held { SCANNER_GRIP_OFF } else { SCANNER_GRIP_ON };
        let rising = pressed && !self.scanner_held;
        self.scanner_held = pressed;
        let scanner_open = is_ui_scanner_visible();
        if (!armed && !scanner_open) || crate::mechanics::vr_healing::holding_hand(0) {
            self.scanner_wait = None;
            return;
        }
        if let Some((ref mut rem, before_sig)) = self.scanner_wait {
            *rem -= dt;
            if *rem > 0.001 {
                return;
            }
            let cur_sig = scanner_signature(player);
            self.scanner_wait = None;
            if cur_sig != before_sig {
                // The VR port's own scanner gesture already handled it.
                return;
            }
            if toggle_kiroshi_scanner(player) {
                play_haptic(1, 0.42, 24.0);
            }
            return;
        }
        if rising && snap.valid && snap.hand_valid[0] {
            let raw_l = unsafe { cvr_rig::vrik::hand_body::hand_raw_world(false) };
            let hand_pos = if raw_l[3] >= 0.5 && raw_l[0].is_finite() {
                [raw_l[0], raw_l[1], raw_l[2]]
            } else {
                snap.hand_world_pos[0]
            };
            let ear = v3_add(
                v3_add(snap.head_world, v3_mul(snap.head_right, -0.085)),
                v3_mul(snap.head_fwd, -0.05),
            );
            let off = sub3(hand_pos, ear);
            if dot3(off, off) <= SCANNER_EAR_RADIUS * SCANNER_EAR_RADIUS {
                self.scanner_wait = Some((SCANNER_YIELD_WAIT, scanner_signature(player)));
            }
        }
    }
}

fn is_ui_scanner_visible() -> bool {
    let Ok(defs) = crate::mechanics::boards::defs() else { return false };
    let Ok(def) = crate::mechanics::boards::definition(&defs, "UI_Scanner") else { return false };
    let Ok(bb) = crate::mechanics::boards::system_board(def) else { return false };
    if bb.is_null() {
        return false;
    }
    let Ok(fid) = crate::mechanics::boards::field(def, "UIVisible") else { return false };
    crate::mechanics::boards::get::<bool>(&bb, "GetBool", fid).unwrap_or(false)
}

/// Exact `hybrid_combat.reds:490-518` + `init.lua:8594-8602` combined vision controller + UI_Scanner signature.
fn scanner_signature(player: &Handle) -> i32 {
    let mut sig = -1i32;
    if let Some(ctrl) = rt::field(player, "m_visionModeController").map(|v| v.handle()).filter(|h| !h.is_null()) {
        let mut v = 0i32;
        if let Some(flags) = rt::field(&ctrl, "m_inputActiveFlags") {
            if flags.f("m_buttonToggle").is_some_and(|x| x.bool()) {
                v += 1;
            }
            if flags.f("m_buttonHold").is_some_and(|x| x.bool()) {
                v += 2;
            }
        }
        if let Some(other) = rt::field(&ctrl, "m_otherVars") {
            if other.f("m_active").is_some_and(|x| x.bool()) {
                v += 4;
            }
        }
        sig = v;
    }
    sig * 2 + i32::from(is_ui_scanner_visible())
}

/// Exact `hybrid_combat.reds:478-510`: toggles `PlayerVisionModeController` and invokes `VerifyActivation()`
/// so game rules (scene tier, death, takedown, NoScanning, Kiroshi implant) are respected identically to `VisionToggle`.
fn toggle_kiroshi_scanner(player: &Handle) -> bool {
    let Some(ctrl) = rt::field(player, "m_visionModeController").map(|v| v.handle()).filter(|h| !h.is_null()) else {
        return false;
    };
    let active = rt::field(&ctrl, "m_otherVars")
        .and_then(|o| o.f("m_active"))
        .is_some_and(|x| x.bool());
    let opening = !active;
    if let Some(flags) = rt::field(&ctrl, "m_inputActiveFlags") {
        if let Some(bt) = flags.f("m_buttonToggle") {
            // SAFETY: boolean field inside `m_inputActiveFlags` struct on live `PlayerVisionModeController`.
            unsafe { *(bt.ptr as *mut bool) = opening };
        }
        if !opening {
            if let Some(bh) = flags.f("m_buttonHold") {
                unsafe { *(bh.ptr as *mut bool) = false };
            }
        }
    }
    rt::call(&ctrl, "VerifyActivation", &[]);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_holstered_arm_meshes_are_known_by_their_paths() {
        for (hand, known) in [("left", STOWED_MESHES_LEFT), ("right", STOWED_MESHES_RIGHT)] {
            for body in ["ma", "wa"] {
                let path = format!(
                    "base\\characters\\cyberware\\player\\a0_003__mantisblade\\entities\\meshes\\a0_003_{body}__mantisblade_holstered_{hand}.mesh"
                );
                assert!(known.contains(&CName::hashed(&path).0), "{body} {hand}");
            }
        }
    }

    #[test]
    fn a_closed_arm_shows_its_own_pieces_only() {
        let default = CName::hashed("default").0;
        assert_eq!(sleeve_look([None, None], 0), (default, 15));
        assert_eq!(sleeve_look([None, None], 1), (default, 7));
        assert_eq!(sleeve_look([Some((5, 3)), None], 0), (5, 3));
        // the skin of the other arm, never its chunks
        assert_eq!(sleeve_look([None, Some((5, 3))], 0), (5, 15));
    }

    #[test]
    fn a_stowed_blade_is_looked_for_while_the_other_one_opens() {
        let mut w = PartsWatch::default();
        assert!(w.due([true, true], 10.0));
        assert!(w.due([true, true], 10.01), "what comes a frame late is found at once");
        assert!(w.due([true, true], 10.26));
        assert!(!w.due([true, true], 10.30));
        assert!(w.due([true, true], 10.37));
        assert!(w.due([false, true], 10.38), "one blade opens");
        assert!(w.due([false, true], 10.39));
        assert!(!w.due([false, false], 10.40), "nothing left to hide");
        assert!(!w.due([false, false], 20.0));
        assert!(w.due([true, false], 20.01));
    }

    #[test]
    fn flick_detector_matches_bp_sensitivity_curve() {
        let mut f = FlickDetector::default();
        for _ in 0..10 {
            assert!(!f.advance([0.10, 0.0, 0.0], 0.016, 50));
        }
        f.reset();
        for i in 0..8 {
            let dir = if i % 2 == 0 { 1.0 } else { -1.0 };
            assert!(!f.advance([dir * 1.2, 0.0, 0.0], 0.016, 50));
        }
        f.reset();
        let mut fired = false;
        for _ in 0..6 {
            if f.advance([0.0, 1.8, 0.0], 0.016, 50) {
                fired = true;
                break;
            }
        }
        assert!(fired, "deliberate flick should trigger at sensitivity 50");
        let mut hi = FlickDetector::default();
        let mut lo = FlickDetector::default();
        let (mut hi_step, mut lo_step) = (99, 99);
        for step in 0..20 {
            if hi_step == 99 && hi.advance([0.0, 0.9, 0.0], 0.016, 100) {
                hi_step = step;
            }
            if lo_step == 99 && lo.advance([0.0, 0.9, 0.0], 0.016, 0) {
                lo_step = step;
            }
        }
        assert!(hi_step < lo_step, "higher sensitivity must fire earlier ({hi_step} < {lo_step})");
    }

    #[test]
    fn poll_gesture_rejects_long_trigger_hold_and_no_rearm_while_held() {
        let mut h = HandDeploy::default();
        // Press and hold trigger still for > MAX_STROKE_HOLD_SECS (e.g. map/zoom/resting finger).
        for _ in 0..60 {
            assert_eq!(DeployState::poll_gesture(&mut h, 0.9, [0.0; 3], true, false, 50, 50, 0.016), None);
        }
        // Moving fast after a long hold must NOT fire until trigger is released.
        for _ in 0..10 {
            assert_eq!(DeployState::poll_gesture(&mut h, 0.9, [0.0, 2.0, 0.0], true, false, 50, 50, 0.016), None);
        }
        // Release trigger -> fresh squeeze + quick flick fires once.
        assert_eq!(DeployState::poll_gesture(&mut h, 0.0, [0.0; 3], true, false, 50, 50, 0.016), None);
        let mut fired = 0;
        for _ in 0..8 {
            if DeployState::poll_gesture(&mut h, 0.9, [0.0, 2.0, 0.0], true, false, 50, 50, 0.016) == Some(true) {
                fired += 1;
            }
        }
        assert_eq!(fired, 1, "deliberate squeeze + flick should fire once");
        // Staying still with trigger STILL held must NOT auto-rearm a second toggle.
        for _ in 0..30 {
            assert_eq!(DeployState::poll_gesture(&mut h, 0.9, [0.0; 3], true, true, 50, 50, 0.016), None);
        }
        for _ in 0..8 {
            assert_eq!(DeployState::poll_gesture(&mut h, 0.9, [0.0, 2.0, 0.0], true, true, 50, 50, 0.016), None);
        }
    }

    #[test]
    fn suspend_input_clears_velocity_history_and_blocks_held_trigger_until_release() {
        let mut st = DeployState::default();
        st.hands[1].prev_track_pos = Some([0.0, 0.0, 0.0]);
        st.suspend_input();
        assert!(st.hands[1].prev_track_pos.is_none());
        assert!(st.hands[1].trig_down && st.hands[1].trig_blocked);
        // Coming out of a menu with trigger still held + fast motion must not fire.
        for _ in 0..8 {
            assert_eq!(DeployState::poll_gesture(&mut st.hands[1], 0.95, [0.0, 2.5, 0.0], true, false, 50, 50, 0.016), None);
        }
        // Only after releasing trigger can a new squeeze + flick fire.
        assert_eq!(DeployState::poll_gesture(&mut st.hands[1], 0.0, [0.0; 3], true, false, 50, 50, 0.016), None);
        let mut fired = false;
        for _ in 0..8 {
            if DeployState::poll_gesture(&mut st.hands[1], 0.95, [0.0, 2.5, 0.0], true, false, 50, 50, 0.016) == Some(true) {
                fired = true;
            }
        }
        assert!(fired);
    }
}
