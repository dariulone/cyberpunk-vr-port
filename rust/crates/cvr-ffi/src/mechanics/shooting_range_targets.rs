//! Interactive Booth Target Console + 4 Working Target Modes & Minigames for the H10 Shooting Range:
//! 1. **VR Bullseye Precision** (`PaperTarget` + `PaperTargetDisplay` + `PaperTargetRadiusHit`):
//!    - Motorized downrange concentric bullseye target (`5m / 8m / 12m / 16m / 20m / 25m`), live bullet holes
//!      mirrored on both the physical downrange board AND the booth monitor, mean-point-of-impact crosshair
//!      & dispersion ring, `XX/100pts`, `X.Xmm deviation`, `Group: X.Xmm`, tactile `↑` / `↻` / `↓` buttons.
//! 2. **VR Reactive Pop-Up & No-Shoot Steel Drill** (`ConfigurableRespawningBullseye` + `PopTarget`):
//!    - 30-second timed speed drill with native `mq011_target.ent` pop-up targets, split times, and no-shoot penalties.
//! 3. **CP2077 Shoot to Thrill Moving Targets** (`mq011_target.ent`):
//!    - 60-second Wilson's 2nd Amendment multi-lane moving target shootout (headshot bonus + streak multiplier).
//! 4. **CP2077 AR Holographic Gallery** (`sq029_ar_target_01.ent` + `sq029_ar_target_boss.ent`):
//!    - River's VR/AR shooting gallery brought into H10 with holographic AR goons & multi-HP boss waves!

use super::belt::V3;
use super::lobby_ink::{self as ink, C3};
use super::lobby_rtti::{self as rt, A};
use super::lobby_spawn::{self as sp, Surface};
use super::menu_locale as loc;
use super::shooting_range::{ShotRay, BOOTHS, RANGE_FWD, RANGE_RIGHT, RANGE_UP};
use cvr_host::log;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;

const UI_ENT: &str = "vrport\\ui\\vr_menu.ent";
const UI_COMP: &str = "vrp_menu_ui";
const TAG_CONSOLE: &str = "VRRangeConsole";
const TAG_TARGET_UI: &str = "VRRangeBullseye";
const TAG_TARGET_ENT: &str = "VRRangeTargetEnt";

const MQ011_TARGET_ENT: &str = "base\\quest\\minor_quests\\mq011\\entities\\mq011_target.ent";
const SQ029_GOON_ENT: &str = "base\\quest\\side_quests\\sq029\\entities\\sq029_ar_target_01.ent";
const SQ029_BOSS_ENT: &str = "base\\quest\\side_quests\\sq029\\entities\\sq029_ar_target_boss.ent";

const CW: f64 = 3200.0;
const CH: f64 = 1600.0;
// Booth console physical size (m) — crisp VR readability while sitting cleanly inside the booth without wall clipping.
const CONSOLE_W: f64 = 0.86;
const CONSOLE_H: f64 = 0.44;
const CONSOLE_MAX_RAY: f64 = 1.55;
const HIDE_DEPTH: f64 = 40.0;
const WARM_TICKS: u8 = 4;
const HAPTIC_CLICK: i32 = 20;
const HAPTIC_HOVER: i32 = 21;
// Downrange bullseye board physical size (m): 2:1 canvas (`3200x1600`, `0.4375 mm/px`) with outer ring
// drawn at `680 px` -> exact physical outer radius `680 * (0.70 / 1600) = 0.2975 m` so scoring matches visuals 1:1.
const BOARD_W: f64 = 1.40;
const BOARD_H: f64 = 0.70;
const BULLSEYE_RADIUS_M: f64 = 680.0 * (BOARD_H / CH);

const DISTANCES: [f64; 6] = [5.0, 8.0, 12.0, 16.0, 20.0, 25.0];
const RAIL_SPEED: f64 = 4.5;

const BG_DARK: C3 = [0.04, 0.05, 0.08];
const BG_CARD: C3 = [0.09, 0.13, 0.19];
const BG_CARD_HOV: C3 = [0.16, 0.28, 0.38];
const BG_ACTIVE: C3 = [0.10, 0.36, 0.28];
const BTN_BLUE: C3 = [0.10, 0.34, 0.74];
const BTN_ORANGE: C3 = [0.68, 0.34, 0.08];
const ACCENT_CYAN: C3 = [0.22, 0.88, 0.96];
const ACCENT_GOLD: C3 = [0.98, 0.78, 0.22];
const ACCENT_RED: C3 = [0.94, 0.22, 0.22];
const ACCENT_GREEN: C3 = [0.25, 0.92, 0.56];
const WHITE: C3 = [0.96, 0.97, 0.98];
const BLACK: C3 = [0.04, 0.04, 0.05];
const TEXT_DIM: C3 = [0.62, 0.72, 0.82];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TargetMode {
    Bullseye,
    SteelDrill,
    MovingContest,
    ArGallery,
}

#[derive(Clone, Copy)]
struct BullseyeHit {
    /// Normalized offsets in `[-1.0, 1.0]` relative to `BULLSEYE_RADIUS_M` (+x right, +y down on screen).
    nx: f64,
    ny: f64,
    pts: i32,
}

struct LiveTarget {
    id: Option<u64>,
    pos: V3,
    base_x: f64,
    dist: f64,
    vel_x: f64,
    span_x: f64,
    up: bool,
    respawn_at: f64,
    no_shoot: bool,
    is_boss: bool,
    hp: i32,
    max_hp: i32,
    half_w: f64,
    half_h: f64,
    up_since: f64,
    anim_ready: bool,
}

#[derive(Clone)]
struct ConsoleBtn {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    bg: Handle,
    base_col: C3,
    act: ConsoleAct,
}

#[derive(Clone, Copy)]
enum ConsoleAct {
    DistUp,
    DistDown,
    Reset,
    Mode(TargetMode),
    StartDrill,
}

pub(super) struct RangeTargets {
    booth: usize,
    console: Surface,
    console_stage: u8,
    console_warm: u8,
    console_ready: bool,
    board: Surface,
    board_stage: u8,
    board_warm: u8,
    board_ready: bool,
    board_shown: bool,
    cursor: [sp::MenuCursor; 2],
    btns: Vec<ConsoleBtn>,
    hover_idx: [Option<usize>; 2],
    trig_prev: [bool; 2],
    poke_prev: [bool; 2],
    wants_trig: bool,

    mode: TargetMode,
    dist_idx: usize,
    cur_dist: f64,
    hits: Vec<BullseyeHit>,
    score: i32,
    best_score: [i32; 4],
    streak: i32,
    total_hits: i32,
    total_shots: i32,
    penalties: i32,
    last_split_ms: f64,
    last_hit_t: f64,
    drill_active: bool,
    drill_end_t: f64,
    wave: i32,
    last_hud_sec: i32,
    rng: u64,
    targets: Vec<LiveTarget>,
    console_dirty: bool,
    board_dirty: bool,
    board_root_ptr: usize,
    board_plotted: usize,
    last_console_redraw: f64,
    booth_warn: bool,
}

impl Default for RangeTargets {
    fn default() -> Self {
        Self {
            booth: 0,
            console: Surface::default(),
            console_stage: 0,
            console_warm: 0,
            console_ready: false,
            board: Surface::default(),
            board_stage: 0,
            board_warm: 0,
            board_ready: false,
            board_shown: false,
            cursor: Default::default(),
            btns: Vec::new(),
            hover_idx: [None; 2],
            trig_prev: [false; 2],
            poke_prev: [false; 2],
            wants_trig: false,
            mode: TargetMode::Bullseye,
            dist_idx: 0, // 5m default just like VR screenshot!
            cur_dist: DISTANCES[0],
            hits: Vec::new(),
            score: 0,
            best_score: [0; 4],
            streak: 0,
            total_hits: 0,
            total_shots: 0,
            penalties: 0,
            last_split_ms: 0.0,
            last_hit_t: 0.0,
            drill_active: false,
            drill_end_t: 0.0,
            wave: 1,
            last_hud_sec: -1,
            rng: 0x2077_CAFE_1337,
            targets: Vec::new(),
            console_dirty: true,
            board_dirty: true,
            board_root_ptr: 0,
            board_plotted: 0,
            last_console_redraw: -1.0,
            booth_warn: false,
        }
    }
}

fn next_rand(rng: &mut u64) -> f64 {
    *rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    ((*rng >> 33) as f64) / (u32::MAX as f64)
}

fn play_sound_at_player(name: &str) {
    let pl = super::belt::player();
    if pl.is_null() {
        return;
    }
    super::reload_core::play_snd(&pl, Some(name));
}

fn play_target_anim(id: Option<u64>, anim: &str) {
    let ent = sp::find_entity(id);
    if ent.is_null() {
        return;
    }
    let ev = ink::new("gameTransformAnimationPlayEvent");
    if !ev.is_null() {
        if let Some(f) = rt::field(&ev, "animationName") {
            // SAFETY: CName field.
            unsafe { *(f.ptr as *mut u64) = CName::hashed(anim).0 };
        }
        super::menu_rt::hset(&ev, "timeScale", 1.5);
        super::menu_rt::hset(&ev, "looping", 0.0);
        super::menu_rt::hset(&ev, "timesPlayed", 1.0);
        rt::call(&ent, "QueueEvent", &[A::H(&ev)]);
    }
}

impl RangeTargets {
    pub(super) fn wants_trigger(&self) -> bool {
        self.wants_trig
    }
    pub(super) fn mode_name(&self) -> &'static str {
        match self.mode {
            TargetMode::Bullseye => "bullseye",
            TargetMode::SteelDrill => "steel",
            TargetMode::MovingContest => "moving",
            TargetMode::ArGallery => "ar",
        }
    }
    pub(super) fn score(&self) -> i32 {
        self.score
    }
    pub(super) fn hit_count(&self) -> usize {
        if self.mode == TargetMode::Bullseye {
            self.hits.len()
        } else {
            self.total_hits as usize
        }
    }
    pub(super) fn current_distance(&self) -> f64 {
        self.cur_dist
    }

    pub(super) fn set_booth(&mut self, booth: usize) {
        if self.booth != booth {
            self.booth = booth.min(BOOTHS.len() - 1);
            self.console_dirty = true;
            if self.console_ready {
                let (c, r, u) = self.console_pose();
                sp::set_world(&self.console.entity, c, sp::quad_pose(r, u));
            }
            if self.board_ready && self.board_shown {
                let (c, r, u) = self.board_pose();
                sp::set_world(&self.board.entity, c, sp::quad_pose(r, u));
            }
        }
    }

    pub(super) fn despawn_all(&mut self) {
        self.despawn_targets();
        sp::delete(self.console.id.take());
        sp::delete(self.board.id.take());
        self.console = Surface::default();
        self.board = Surface::default();
        self.console_stage = 0;
        self.console_warm = 0;
        self.console_ready = false;
        self.board_stage = 0;
        self.board_warm = 0;
        self.board_ready = false;
        self.board_shown = false;
        self.btns.clear();
        self.cursor = Default::default();
        self.console_dirty = true;
        self.board_dirty = true;
        self.wants_trig = false;
    }

    fn despawn_targets(&mut self) {
        for t in self.targets.drain(..) {
            sp::delete(t.id);
        }
        sp::clear(TAG_TARGET_ENT);
    }

    /// Enlarged booth console mounted cleanly above the right booth ledge & AMMO box on the partition wall,
    /// angled ~44 deg inward toward the shooter (zero clipping, zero forearm overlap, easy to read & touch!).
    fn console_pose(&self) -> (V3, V3, V3) {
        let b = BOOTHS[self.booth];
        // Tucked cleanly inside the booth right-front corner so neither edge clips the divider wall or firing window!
        let center = sp::add(
            sp::add(sp::add(b, sp::mul(RANGE_FWD, 0.42)), sp::mul(RANGE_RIGHT, 0.78)),
            [0.0, 0.0, 1.48],
        );
        // Normal angled smoothly toward the shooter from the right wall (-FWD 0.50, -RIGHT 0.87)
        let n = sp::norm(sp::add(sp::mul(RANGE_FWD, -0.50), sp::mul(RANGE_RIGHT, -0.87)));
        let up = RANGE_UP;
        let right = sp::norm(sp::cross(up, n));
        (center, right, up)
    }

    /// Physical downrange VR bullseye target hanging along the active booth's rail at `self.cur_dist`.
    fn board_pose(&self) -> (V3, V3, V3) {
        let b = BOOTHS[self.booth];
        let center = sp::add(sp::add(b, sp::mul(RANGE_FWD, self.cur_dist)), [0.0, 0.0, 1.56]);
        let n = sp::mul(RANGE_FWD, -1.0);
        let up = RANGE_UP;
        let right = sp::norm(sp::cross(up, n));
        (center, right, up)
    }

    /// Exact `menu_wheel.rs` 3-stage zero-black-flash reveal:
    /// 0: prewarm `display_on()` underground at `opacity(0.0)`
    /// 1: wait 4 ticks underground so `menu_surface::rebind` binds the transparent texture
    /// 2: move to visible `center` STILL at `opacity(0.0)` so `ink` paints inside frustum -> on `painted()` flip `opacity(1.0)`!
    fn ensure_console(&mut self) -> bool {
        let (center, right, up) = self.console_pose();
        let hidden = [center[0], center[1], center[2] - HIDE_DEPTH];
        if self.console.id.is_none() {
            self.console.id = sp::spawn_tagged(UI_ENT, "", hidden, sp::quad_pose(right, up), &[TAG_CONSOLE]);
            self.console_stage = 0;
            self.console_warm = 0;
            self.console_ready = false;
            return false;
        }
        if !self.console.resolve(UI_COMP) {
            return false;
        }
        if let Some(p) = unsafe { crate::script_call::property(self.console.comp.instance, "glitchValue") } {
            unsafe { *(p as *mut f32) = 0.0 };
        }
        match self.console_stage {
            0 => {
                let disp = sp::find_comp(&self.console.entity, "display");
                if !disp.is_null() {
                    if let Some(p) = unsafe { crate::script_call::property(disp.instance, "visualScale") } {
                        unsafe { *(p as *mut [f32; 3]) = [CONSOLE_W as f32, CONSOLE_H as f32, 1.0] };
                    }
                }
                ink::opacity(&self.console.root, 0.0);
                if self.console.display_on() {
                    self.console_stage = 1;
                    self.console_warm = 0;
                }
                false
            }
            1 => {
                self.console_warm = self.console_warm.saturating_add(1);
                if self.console_warm >= WARM_TICKS {
                    if self.console_dirty {
                        self.redraw_console(0.0);
                    }
                    ink::opacity(&self.console.root, 0.0);
                    sp::set_world(&self.console.entity, center, sp::quad_pose(right, up));
                    self.console_stage = 2;
                    self.console_warm = 0;
                }
                false
            }
            2 => {
                self.console_warm = self.console_warm.saturating_add(1);
                if (self.console_warm >= 5 && self.console.painted()) || self.console_warm >= 25 {
                    ink::opacity(&self.console.root, 1.0);
                    self.console_stage = 3;
                    self.console_ready = true;
                }
                self.console_ready
            }
            _ => true,
        }
    }

    /// 3-stage underground prewarm + persistent display-ON hiding when switching out of Bullseye (zero black flash!).
    fn ensure_board(&mut self) -> bool {
        let (center, right, up) = self.board_pose();
        let hidden = [center[0], center[1], center[2] - HIDE_DEPTH];
        let want_show = self.mode == TargetMode::Bullseye;
        if self.board.id.is_none() {
            if !want_show {
                return false;
            }
            self.board.id = sp::spawn_tagged(UI_ENT, "", hidden, sp::quad_pose(right, up), &[TAG_TARGET_UI]);
            self.board_stage = 0;
            self.board_warm = 0;
            self.board_ready = false;
            self.board_shown = false;
            self.board_dirty = true;
            return false;
        }
        if !self.board.resolve(UI_COMP) {
            return false;
        }
        if let Some(p) = unsafe { crate::script_call::property(self.board.comp.instance, "glitchValue") } {
            unsafe { *(p as *mut f32) = 0.0 };
        }
        match self.board_stage {
            0 => {
                let disp = sp::find_comp(&self.board.entity, "display");
                if !disp.is_null() {
                    if let Some(p) = unsafe { crate::script_call::property(disp.instance, "visualScale") } {
                        unsafe { *(p as *mut [f32; 3]) = [BOARD_W as f32, BOARD_H as f32, 1.0] };
                    }
                }
                ink::opacity(&self.board.root, 0.0);
                if self.board.display_on() {
                    self.board_stage = 1;
                    self.board_warm = 0;
                }
                false
            }
            1 => {
                self.board_warm = self.board_warm.saturating_add(1);
                if self.board_warm >= WARM_TICKS {
                    if self.board_dirty {
                        self.redraw_board();
                    }
                    ink::opacity(&self.board.root, 0.0);
                    sp::set_world(&self.board.entity, if want_show { center } else { hidden }, sp::quad_pose(right, up));
                    self.board_stage = 2;
                    self.board_warm = 0;
                }
                false
            }
            2 => {
                self.board_warm = self.board_warm.saturating_add(1);
                if (self.board_warm >= 5 && self.board.painted()) || self.board_warm >= 25 {
                    self.board_stage = 3;
                    self.board_ready = true;
                    self.board_shown = want_show;
                    sp::set_world(&self.board.entity, if want_show { center } else { hidden }, sp::quad_pose(right, up));
                    ink::opacity(&self.board.root, if want_show { 1.0 } else { 0.0 });
                }
                self.board_ready && self.board_shown
            }
            _ => {
                if want_show != self.board_shown {
                    self.board_shown = want_show;
                    sp::set_world(&self.board.entity, if want_show { center } else { hidden }, sp::quad_pose(right, up));
                    ink::opacity(&self.board.root, if want_show { 1.0 } else { 0.0 });
                }
                self.board_shown
            }
        }
    }

    /// Draw the crisp VR concentric black/white/red bullseye + crosshair + live bullet holes + MPI circle!
    fn draw_bullseye_graphic(&self, root: &Handle, cx: f64, cy: f64, radius: f64, show_mpi: bool) {
        // Dark paper card backing
        ink::rect(root, cx - radius * 1.12, cy - radius * 1.12, radius * 2.24, radius * 2.24, [0.05, 0.05, 0.06], 0.98);
        ink::outline(root, cx - radius * 1.12, cy - radius * 1.12, radius * 2.24, radius * 2.24, [0.35, 0.38, 0.42], 0.9, 6.0);
        // Alternating white & black concentric bands (10 rings, faithful to https://imgur.com/a/qmdULF0!)
        let bands = 10usize;
        let band_w = radius / bands as f64;
        for i in (1..=bands).rev() {
            let r_mid = (i as f64 - 0.5) * band_w;
            let col = if i == 1 {
                ACCENT_RED
            } else if i % 2 == 0 {
                WHITE
            } else {
                BLACK
            };
            ink::ring(root, cx, cy, r_mid, band_w + 2.0, col, 1.0, 24, None);
        }
        // Solid bright red bullseye center disc
        ink::rect(root, cx - band_w * 0.72, cy - band_w * 0.72, band_w * 1.44, band_w * 1.44, ACCENT_RED, 1.0);
        // Crisp black crosshair axes across target rings
        ink::line(root, [cx - radius, cy], [cx + radius, cy], BLACK, 0.85, 5.0);
        ink::line(root, [cx, cy - radius], [cx, cy + radius], BLACK, 0.85, 5.0);

        // Plot bullet hits (older = dark dot with white halo, newest = bright glowing orange/cyan!)
        let n = self.hits.len();
        for (i, h) in self.hits.iter().enumerate() {
            let hx = cx + h.nx * radius;
            let hy = cy + h.ny * radius;
            let recent = i + 1 == n;
            let sz = if recent { radius * 0.065 } else { radius * 0.048 };
            let rim = if recent { ACCENT_GOLD } else { WHITE };
            let core = if recent { [1.0, 0.36, 0.08] } else { [0.10, 0.12, 0.16] };
            ink::rect(root, hx - sz * 0.65, hy - sz * 0.65, sz * 1.3, sz * 1.3, rim, 0.98);
            ink::rect(root, hx - sz * 0.42, hy - sz * 0.42, sz * 0.84, sz * 0.84, core, 1.0);
        }

        // VR PaperTargetRadiusHit: mean-point-of-impact crosshair + dispersion radius ring!
        if show_mpi && n >= 2 {
            let mx = self.hits.iter().map(|h| h.nx).sum::<f64>() / n as f64;
            let my = self.hits.iter().map(|h| h.ny).sum::<f64>() / n as f64;
            let mean_r = self.hits.iter().map(|h| ((h.nx - mx).powi(2) + (h.ny - my).powi(2)).sqrt()).sum::<f64>() / n as f64;
            let (mcx, mcy) = (cx + mx * radius, cy + my * radius);
            if mean_r * radius > 8.0 {
                ink::ring(root, mcx, mcy, mean_r * radius, 4.0, ACCENT_CYAN, 0.85, 36, None);
            }
            ink::line(root, [mcx - 22.0, mcy], [mcx + 22.0, mcy], ACCENT_CYAN, 0.95, 4.0);
            ink::line(root, [mcx, mcy - 22.0], [mcx, mcy + 22.0], ACCENT_CYAN, 0.95, 4.0);
        }
    }

    fn redraw_board(&mut self) {
        let root = self.board.root.clone();
        if root.is_null() {
            return;
        }
        let ptr = root.instance as usize;
        // Hitch audit #2: keep the 10 static bullseye rings intact on the downrange board and ONLY append new
        // bullet holes (2 tiny widgets/shot instead of tearing down & rebuilding 500+ inkWidgets on every bullet!).
        let need_full = ptr != self.board_root_ptr || self.hits.len() < self.board_plotted || self.hits.is_empty();
        if need_full {
            ink::remove_all(&root);
            // Centered square target on 3200 x 1600 canvas (transparent outside [900..2300]) so rings are 100% round!
            self.draw_bullseye_graphic(&root, CW * 0.5, CH * 0.5, 680.0, false);
            self.board_root_ptr = ptr;
            self.board_plotted = self.hits.len();
        } else if self.board_plotted < self.hits.len() {
            let (cx, cy, radius) = (CW * 0.5, CH * 0.5, 680.0);
            let n = self.hits.len();
            for i in self.board_plotted..n {
                let h = self.hits[i];
                let hx = cx + h.nx * radius;
                let hy = cy + h.ny * radius;
                let recent = i + 1 == n;
                let sz = if recent { radius * 0.065 } else { radius * 0.048 };
                let rim = if recent { ACCENT_GOLD } else { WHITE };
                let core = if recent { [1.0, 0.36, 0.08] } else { [0.10, 0.12, 0.16] };
                ink::rect(&root, hx - sz * 0.65, hy - sz * 0.65, sz * 1.3, sz * 1.3, rim, 0.98);
                ink::rect(&root, hx - sz * 0.42, hy - sz * 0.42, sz * 0.84, sz * 0.84, core, 1.0);
            }
            self.board_plotted = n;
        }
        self.board_dirty = false;
    }

    fn compute_bullseye_stats(&self) -> (f64, f64) {
        if self.hits.is_empty() {
            return (0.0, 0.0);
        }
        let n = self.hits.len() as f64;
        // Mean radial deviation from center (mm)
        let dev_mm = self
            .hits
            .iter()
            .map(|h| (h.nx * h.nx + h.ny * h.ny).sqrt() * BULLSEYE_RADIUS_M * 1000.0)
            .sum::<f64>()
            / n;
        // Extreme spread group size (mm)
        let mut group_mm = 0.0f64;
        for i in 0..self.hits.len() {
            for j in (i + 1)..self.hits.len() {
                let d = ((self.hits[i].nx - self.hits[j].nx).powi(2) + (self.hits[i].ny - self.hits[j].ny).powi(2)).sqrt()
                    * BULLSEYE_RADIUS_M
                    * 1000.0;
                if d > group_mm {
                    group_mm = d;
                }
            }
        }
        (dev_mm, group_mm)
    }

    fn add_btn(&mut self, root: &Handle, x: f64, y: f64, w: f64, h: f64, col: C3, border: C3, label: &str, sub: Option<&str>, act: ConsoleAct) {
        let bg = ink::rect(root, x, y, w, h, col, 0.94);
        ink::outline(root, x, y, w, h, border, 0.9, 4.0);
        if let Some(s) = sub {
            let sz = ink::fit(label, w - 32.0, 38.0, 22.0);
            ink::text(root, x + 18.0, y + 14.0, w - 36.0, h * 0.48, label, sz, WHITE, "left", false, Some("Bold"));
            let ssz = ink::fit(s, w - 32.0, 24.0, 16.0);
            ink::text(root, x + 18.0, y + h * 0.54, w - 36.0, h * 0.38, s, ssz, TEXT_DIM, "left", true, None);
        } else {
            let sz = ink::fit(label, w - 24.0, 52.0, 24.0);
            ink::text(root, x + 12.0, y, w - 24.0, h, label, sz, WHITE, "centre", false, Some("Bold"));
        }
        self.btns.push(ConsoleBtn { x, y, w, h, bg, base_col: col, act });
    }

    fn redraw_console(&mut self, now: f64) {
        let root = self.console.root.clone();
        if root.is_null() {
            return;
        }
        loc::set(&ink::language());
        ink::remove_all(&root);
        self.btns.clear();
        self.hover_idx = [None; 2];

        ink::rect(&root, 0.0, 0.0, CW, CH, BG_DARK, 0.96);
        ink::cut_frame(&root, 14.0, 14.0, CW - 28.0, CH - 28.0, 28.0, ACCENT_CYAN, 0.9, 5.0);

        // ---- LEFT HALF: VR Target Monitor / Live Game Telemetry (0..1580)
        ink::rect(&root, 32.0, 32.0, 1540.0, CH - 64.0, [0.05, 0.07, 0.10], 0.96);
        ink::outline(&root, 32.0, 32.0, 1540.0, CH - 64.0, ACCENT_CYAN, 0.5, 3.0);

        if self.mode == TargetMode::Bullseye {
            self.draw_bullseye_graphic(&root, 802.0, 510.0, 405.0, true);
            // VR 3 tactile buttons right under the target (Blue ↑, Orange ↻, Blue ↓)!
            let lbl_far = loc::tr("^ ДАЛЬШЕ", "^ FURTHER");
            let lbl_rst = loc::tr("СБРОС", "RESET");
            let lbl_near = loc::tr("v БЛИЖЕ", "v CLOSER");
            self.add_btn(&root, 110.0, 1005.0, 420.0, 136.0, BTN_BLUE, ACCENT_CYAN, &lbl_far, None, ConsoleAct::DistUp);
            self.add_btn(&root, 580.0, 1005.0, 444.0, 136.0, BTN_ORANGE, ACCENT_GOLD, &lbl_rst, None, ConsoleAct::Reset);
            self.add_btn(&root, 1074.0, 1005.0, 420.0, 136.0, BTN_BLUE, ACCENT_CYAN, &lbl_near, None, ConsoleAct::DistDown);

            let (dev_mm, group_mm) = self.compute_bullseye_stats();
            let max_pts = (self.hits.len().max(10) * 10) as i32;
            let last_str = self
                .hits
                .last()
                .map_or_else(String::new, |h| format!("  {} +{}", loc::tr("посл.", "last"), h.pts));
            let unit_m = loc::tr("м", "m");
            let unit_mm = loc::tr("мм", "mm");
            ink::text(&root, 80.0, 1170.0, 1440.0, 100.0, &format!("{:.0}{unit_m}", DISTANCES[self.dist_idx]), 86.0, WHITE, "centre", true, Some("Bold"));
            ink::text(
                &root,
                80.0,
                1285.0,
                1440.0,
                96.0,
                &format!(
                    "{}/{}{}  ({} {}{last_str})",
                    self.score,
                    max_pts,
                    loc::tr(" очк.", "pts"),
                    self.hits.len(),
                    loc::tr("попад.", "hits")
                ),
                64.0,
                ACCENT_GREEN,
                "centre",
                true,
                Some("Bold"),
            );
            ink::text(
                &root,
                80.0,
                1405.0,
                1440.0,
                72.0,
                &format!(
                    "{dev_mm:.1}{unit_mm} {}   |   {} {group_mm:.1}{unit_mm}",
                    loc::tr("отклонение", "deviation"),
                    loc::tr("кучность", "group")
                ),
                44.0,
                ACCENT_CYAN,
                "centre",
                true,
                None,
            );
        } else {
            let (title, accent) = match self.mode {
                TargetMode::SteelDrill => (loc::tr("СКОРОСТНАЯ СТРЕЛЬБА ПО МИШЕНЯМ", "REACTIVE POP-UP DRILL"), ACCENT_GOLD),
                TargetMode::MovingContest => (loc::tr("CP2077: ОРУЖИЕ К БОЮ (MQ011)", "CP2077 SHOOT TO THRILL (MQ011)"), ACCENT_CYAN),
                TargetMode::ArGallery => (loc::tr("CP2077: AR-ТИР (SQ029)", "CP2077 AR HOLO GALLERY (SQ029)"), ACCENT_GREEN),
                TargetMode::Bullseye => (String::new(), ACCENT_CYAN),
            };
            ink::text(&root, 64.0, 72.0, 1470.0, 80.0, &title, 48.0, accent, "centre", false, Some("Bold"));
            let rem = if self.drill_active { (self.drill_end_t - now).max(0.0) } else { 0.0 };
            let timer_str = if self.mode == TargetMode::ArGallery {
                format!("{} {}", loc::tr("ВОЛНА", "WAVE"), self.wave)
            } else if self.drill_active {
                format!("{rem:.1} {}", loc::tr("с", "s"))
            } else {
                loc::tr("ГОТОВО", "READY")
            };
            ink::text(&root, 64.0, 210.0, 1470.0, 160.0, &timer_str, 130.0, WHITE, "centre", false, Some("Bold"));
            ink::text(
                &root,
                64.0,
                420.0,
                1470.0,
                110.0,
                &format!("{}: {}", loc::tr("СЧЁТ", "SCORE"), self.score),
                92.0,
                ACCENT_GREEN,
                "centre",
                false,
                Some("Bold"),
            );

            let acc = if self.total_shots > 0 {
                100.0 * self.total_hits as f64 / self.total_shots as f64
            } else {
                0.0
            };
            ink::text(
                &root,
                80.0,
                570.0,
                1440.0,
                70.0,
                &format!(
                    "{}: {}   |   {}: x{}   |   {}: {:.0}%",
                    loc::tr("ПОПАДАНИЯ", "HITS"),
                    self.total_hits,
                    loc::tr("СЕРИЯ", "STREAK"),
                    self.streak.max(1),
                    loc::tr("ТОЧН.", "ACC"),
                    acc
                ),
                42.0,
                TEXT_DIM,
                "centre",
                false,
                None,
            );
            let extra = if self.mode == TargetMode::SteelDrill {
                format!(
                    "{}: {:.0} {}   |   {}: {}",
                    loc::tr("ПОСЛ. СПЛИТ", "LAST SPLIT"),
                    self.last_split_ms,
                    loc::tr("мс", "ms"),
                    loc::tr("ШТРАФЫ", "NO-SHOOT PENALTIES"),
                    self.penalties
                )
            } else if self.mode == TargetMode::ArGallery {
                if let Some(boss) = self.targets.iter().find(|t| t.is_boss && t.up) {
                    format!("{}: {} / {}", loc::tr("ЩИТ AR-БОССА", "AR BOSS SHIELD HP"), boss.hp, boss.max_hp)
                } else {
                    format!("{}: {}", loc::tr("АКТИВНЫХ МИШЕНЕЙ", "TARGETS ACTIVE"), self.targets.iter().filter(|t| t.up).count())
                }
            } else {
                format!("{}: {}", loc::tr("ЛУЧШИЙ РЕКОРД", "BEST HIGH SCORE"), self.best_score[self.mode as usize])
            };
            ink::text(&root, 80.0, 670.0, 1440.0, 70.0, &extra, 38.0, ACCENT_GOLD, "centre", false, None);

            // Live mini lane radar showing active targets & no-shoots!
            ink::rect(&root, 120.0, 780.0, 1360.0, 340.0, [0.03, 0.05, 0.08], 0.95);
            ink::outline(&root, 120.0, 780.0, 1360.0, 340.0, ACCENT_CYAN, 0.6, 3.0);
            for t in &self.targets {
                if !t.up {
                    continue;
                }
                let rx = 800.0 + (t.base_x / 5.5) * 600.0;
                let ry = 1090.0 - ((t.dist - 4.0) / 22.0).clamp(0.0, 1.0) * 280.0;
                let col = if t.no_shoot {
                    ACCENT_RED
                } else if t.is_boss {
                    ACCENT_GOLD
                } else {
                    ACCENT_GREEN
                };
                let sz = if t.is_boss { 46.0 } else { 30.0 };
                ink::rect(&root, rx - sz * 0.5, ry - sz * 0.5, sz, sz, col, 0.98);
            }

            // Start / Restart drill button
            let lbl_start = if self.drill_active {
                loc::tr("ПЕРЕЗАПУСТИТЬ", "RESTART DRILL")
            } else {
                loc::tr("НАЧАТЬ МИНИ-ИГРУ", "START MINIGAME")
            };
            self.add_btn(
                &root,
                220.0,
                1190.0,
                1160.0,
                156.0,
                if self.drill_active { BTN_ORANGE } else { BG_ACTIVE },
                ACCENT_GREEN,
                &lbl_start,
                None,
                ConsoleAct::StartDrill,
            );
            ink::text(
                &root,
                80.0,
                1390.0,
                1440.0,
                64.0,
                &format!("{}: {} {}", loc::tr("РЕКОРД", "BEST RECORD"), self.best_score[self.mode as usize], loc::tr("ОЧК.", "PTS")),
                38.0,
                ACCENT_CYAN,
                "centre",
                false,
                Some("Bold"),
            );
        }

        // ---- RIGHT HALF: Booth Header & Interactive Target Mode Selector (1610..3168)
        ink::text(
            &root,
            1640.0,
            46.0,
            1500.0,
            72.0,
            &format!("{} #{}  //  {}", loc::tr("КАБИНКА", "BOOTH"), self.booth + 1, loc::tr("УПРАВЛЕНИЕ МИШЕНЯМИ", "TARGET CONTROL")),
            48.0,
            ACCENT_CYAN,
            "left",
            false,
            Some("Bold"),
        );
        if self.booth_warn {
            ink::rect(&root, 1640.0, 128.0, 1490.0, 62.0, [0.42, 0.10, 0.10], 0.95);
            ink::text(
                &root,
                1660.0,
                128.0,
                1450.0,
                62.0,
                &loc::tr("СОСЕДНЯЯ КАБИНКА ЗАНЯТА NPC — НАЗНАЧЕНА СВОБОДНАЯ ДОРОЖКА", "ADJACENT BOOTH OCCUPIED BY NPC - AUTO-ASSIGNED FREE LANE"),
                28.0,
                ACCENT_GOLD,
                "centre",
                false,
                Some("Bold"),
            );
        } else {
            ink::text(
                &root,
                1640.0,
                128.0,
                1490.0,
                52.0,
                &loc::tr("ВЫБЕРИТЕ СИСТЕМУ МИШЕНЕЙ ИЛИ МИНИ-ИГРУ (ТРЕКИНГ ПУЛЬ В РЕАЛЬНОМ ВРЕМЕНИ)", "SELECT TARGET SYSTEM OR MINIGAME (LIVE BULLET TRACKING)"),
                26.0,
                TEXT_DIM,
                "left",
                false,
                None,
            );
        }

        let modes = [
            (
                TargetMode::Bullseye,
                loc::tr("1. ТОЧНАЯ СТРЕЛЬБА ПО МИШЕНИ", "1. BULLSEYE PRECISION"),
                loc::tr("Рельс 5–25 м, реальные пробоины, очки и отклонение в мм", "Motorized rail 5-25m, live bullet holes, pts & mm deviation"),
                ACCENT_CYAN,
            ),
            (
                TargetMode::SteelDrill,
                loc::tr("2. СКОРОСТНАЯ СТРЕЛЬБА ПО МИШЕНЯМ", "2. REACTIVE POP-UP DRILL"),
                loc::tr("30 с тренировка: выскакивающие мишени, сплиты и штрафы за гражданских", "30s speed drill: pop-up targets, split times & NO-SHOOT penalties"),
                ACCENT_GOLD,
            ),
            (
                TargetMode::MovingContest,
                loc::tr("3. CP2077: ОРУЖИЕ К БОЮ (MQ011)", "3. CP2077 SHOOT TO THRILL (MQ011)"),
                loc::tr("60 с движущиеся мишени Уилсона + бонус за серию хэдшотов", "60s Wilson's moving targets across lanes + headshot streak bonus"),
                ACCENT_CYAN,
            ),
            (
                TargetMode::ArGallery,
                loc::tr("4. CP2077: AR-ТИР (SQ029)", "4. CP2077 AR VR GALLERY (SQ029)"),
                loc::tr("Голографические AR-враги Ривера и волны с бронированным AR-боссом", "River's holographic AR goons & armored AR boss wave defense"),
                ACCENT_GREEN,
            ),
        ];
        for (i, (m, title, desc, accent)) in modes.iter().enumerate() {
            let y = 216.0 + i as f64 * 308.0;
            let active = self.mode == *m;
            self.add_btn(
                &root,
                1640.0,
                y,
                1496.0,
                274.0,
                if active { BG_ACTIVE } else { BG_CARD },
                if active { ACCENT_GREEN } else { *accent },
                title,
                Some(desc),
                ConsoleAct::Mode(*m),
            );
        }

        ink::text(
            &root,
            1640.0,
            1470.0,
            1496.0,
            70.0,
            &loc::tr("ОБЕРНИТЕСЬ К СТЕНДУ ОРУЖИЯ И МОДУЛЕЙ", "TURN AROUND FOR WEAPON & ATTACHMENT SPAWNER WALL"),
            30.0,
            ACCENT_GOLD,
            "centre",
            false,
            Some("Bold"),
        );

        for h in 0..2 {
            self.cursor[h] = sp::MenuCursor::new(&root);
        }
        self.console_dirty = false;
    }

    fn switch_mode(&mut self, mode: TargetMode, now: f64) {
        self.mode = mode;
        self.despawn_targets();
        self.hits.clear();
        self.score = 0;
        self.streak = 0;
        self.total_hits = 0;
        self.total_shots = 0;
        self.penalties = 0;
        self.last_split_ms = 0.0;
        self.wave = 1;
        self.drill_active = false;
        self.console_dirty = true;
        self.board_dirty = true;
        if mode != TargetMode::Bullseye {
            self.start_drill(now);
        }
        log!("[Range] switched booth #{} target mode -> {:?}\n", self.booth, mode);
    }

    fn start_drill(&mut self, now: f64) {
        self.despawn_targets();
        self.score = 0;
        self.streak = 0;
        self.total_hits = 0;
        self.total_shots = 0;
        self.penalties = 0;
        self.last_split_ms = 0.0;
        self.last_hit_t = now;
        self.wave = 1;
        self.drill_active = true;
        self.console_dirty = true;
        play_sound_at_player("ui_hacking_access_granted");
        match self.mode {
            TargetMode::Bullseye => {
                self.hits.clear();
                self.board_dirty = true;
            }
            TargetMode::SteelDrill => {
                self.drill_end_t = now + 30.0;
                self.spawn_steel_set(now);
            }
            TargetMode::MovingContest => {
                self.drill_end_t = now + 60.0;
                self.spawn_moving_set(now);
            }
            TargetMode::ArGallery => {
                self.drill_end_t = now + 180.0;
                self.spawn_ar_wave(now);
            }
        }
    }

    fn target_world_pos(&self, lat_x: f64, dist: f64, z_off: f64) -> V3 {
        let b = BOOTHS[self.booth];
        sp::add(sp::add(sp::add(b, sp::mul(RANGE_FWD, dist)), sp::mul(RANGE_RIGHT, lat_x)), [0.0, 0.0, z_off])
    }

    fn target_facing_q(&self) -> [f64; 4] {
        // Face shooter along -RANGE_FWD (matching mq011_target.ent orientation: q=(0, 0, 0.04, -1.00))
        [0.0, 0.0, 0.0401, -0.9992]
    }

    fn spawn_steel_set(&mut self, now: f64) {
        let lanes = [(-1.8, 6.8, false), (0.0, 9.5, false), (1.8, 8.2, true)];
        let q = self.target_facing_q();
        for &(lx, dist, no_shoot) in &lanes {
            let p = self.target_world_pos(lx, dist, 2.62);
            let id = sp::spawn_tagged(MQ011_TARGET_ENT, "", p, q, &[TAG_TARGET_ENT]);
            self.targets.push(LiveTarget {
                id,
                pos: p,
                base_x: lx,
                dist,
                vel_x: 0.0,
                span_x: 0.0,
                up: true,
                respawn_at: 0.0,
                no_shoot,
                is_boss: false,
                hp: 1,
                max_hp: 1,
                half_w: 0.48,
                half_h: 0.78,
                up_since: now,
                anim_ready: false,
            });
        }
    }

    fn spawn_moving_set(&mut self, now: f64) {
        let specs = [
            (-1.6, 7.5, 1.35, 2.4),
            (0.9, 10.5, -1.65, 2.8),
            (-0.6, 13.5, 1.90, 3.0),
            (1.3, 16.5, -2.05, 3.2),
        ];
        let q = self.target_facing_q();
        for &(lx, dist, vx, span) in &specs {
            let p = self.target_world_pos(lx, dist, 2.62);
            let id = sp::spawn_tagged(MQ011_TARGET_ENT, "", p, q, &[TAG_TARGET_ENT]);
            self.targets.push(LiveTarget {
                id,
                pos: p,
                base_x: lx,
                dist,
                vel_x: vx,
                span_x: span,
                up: true,
                respawn_at: 0.0,
                no_shoot: false,
                is_boss: false,
                hp: 1,
                max_hp: 1,
                half_w: 0.48,
                half_h: 0.78,
                up_since: now,
                anim_ready: false,
            });
        }
    }

    fn spawn_ar_wave(&mut self, now: f64) {
        self.despawn_targets();
        let q = self.target_facing_q();
        let goon_count = (2 + self.wave).min(5);
        for i in 0..goon_count {
            let lx = -2.2 + 4.4 * (i as f64 / (goon_count - 1).max(1) as f64);
            let dist = 7.5 + 2.5 * (i as f64) + next_rand(&mut self.rng) * 1.5;
            let p = self.target_world_pos(lx, dist, 0.0);
            let id = sp::spawn_tagged(SQ029_GOON_ENT, "", p, q, &[TAG_TARGET_ENT]);
            self.targets.push(LiveTarget {
                id,
                pos: p,
                base_x: lx,
                dist,
                vel_x: if self.wave >= 2 { if i % 2 == 0 { 1.1 } else { -1.1 } } else { 0.0 },
                span_x: 1.8,
                up: true,
                respawn_at: 0.0,
                no_shoot: false,
                is_boss: false,
                hp: 1,
                max_hp: 1,
                half_w: 0.52,
                half_h: 0.98,
                up_since: now,
                anim_ready: true,
            });
        }
        // Spawn the sq029 AR Boss on every wave (HP scales with wave)!
        let boss_hp = 3 + self.wave * 2;
        let bp = self.target_world_pos(0.0, 13.5, 0.0);
        let bid = sp::spawn_tagged(SQ029_BOSS_ENT, "", bp, q, &[TAG_TARGET_ENT]);
        self.targets.push(LiveTarget {
            id: bid,
            pos: bp,
            base_x: 0.0,
            dist: 13.5,
            vel_x: 0.9,
            span_x: 2.4,
            up: true,
            respawn_at: 0.0,
            no_shoot: false,
            is_boss: true,
            hp: boss_hp,
            max_hp: boss_hp,
            half_w: 0.68,
            half_h: 1.18,
            up_since: now,
            anim_ready: true,
        });
    }

    fn process_shot(&mut self, shot: ShotRay, now: f64) {
        self.total_shots += 1;
        // Expand shotgun pellets around bore ray deterministically.
        for pi in 0..shot.pellets.max(1) {
            let dir = if pi == 0 || shot.spread_deg <= 0.01 {
                shot.dir
            } else {
                let ang = std::f64::consts::TAU * (pi as f64 / shot.pellets as f64);
                let rad = (shot.spread_deg * (0.4 + 0.6 * next_rand(&mut self.rng))).to_radians();
                let side = sp::norm(sp::cross(shot.dir, RANGE_UP));
                let up = sp::norm(sp::cross(side, shot.dir));
                sp::norm(sp::add(shot.dir, sp::add(sp::mul(side, rad * ang.cos()), sp::mul(up, rad * ang.sin()))))
            };
            match self.mode {
                TargetMode::Bullseye => self.hit_bullseye(shot.origin, dir),
                TargetMode::SteelDrill | TargetMode::MovingContest | TargetMode::ArGallery => self.hit_live_targets(shot.origin, dir, now),
            }
        }
    }

    fn hit_bullseye(&mut self, origin: V3, dir: V3) {
        let (center, right, up) = self.board_pose();
        let n = sp::mul(RANGE_FWD, -1.0);
        let denom = sp::dot(dir, n);
        if denom.abs() < 1e-4 {
            return;
        }
        let t = sp::dot(sp::sub(center, origin), n) / denom;
        if t <= 0.2 || t > 40.0 {
            return;
        }
        let hit_p = sp::add(origin, sp::mul(dir, t));
        let rel = sp::sub(hit_p, center);
        let rx = sp::dot(rel, right);
        let ry = -sp::dot(rel, up); // screen +Y is down
        let nx = rx / BULLSEYE_RADIUS_M;
        let ny = ry / BULLSEYE_RADIUS_M;
        if nx.abs() > 1.12 || ny.abs() > 1.12 {
            return;
        }
        let r = (nx * nx + ny * ny).sqrt();
        let pts = if r <= 1.0 { ((10.0 * (1.0 - r)).floor() as i32 + 1).clamp(1, 10) } else { 0 };
        if self.hits.len() >= 60 {
            self.hits.remove(0);
        }
        self.hits.push(BullseyeHit { nx, ny, pts });
        self.score += pts;
        self.total_hits += 1;
        self.console_dirty = true;
        self.board_dirty = true;
        play_sound_at_player(if pts >= 9 { "ui_hacking_access_granted" } else { "ui_menu_hover" });
        cvr_host::vlog!(
            "[Range] BULLSEYE HIT #{}: +{pts}pts (total={} r={:.1}mm at {:.0}m)\n",
            self.hits.len(),
            self.score,
            r * BULLSEYE_RADIUS_M * 1000.0,
            self.cur_dist
        );
    }

    fn hit_live_targets(&mut self, origin: V3, dir: V3, now: f64) {
        if !self.drill_active {
            return;
        }
        let n = sp::mul(RANGE_FWD, -1.0);
        let denom = sp::dot(dir, n);
        if denom.abs() < 1e-4 {
            return;
        }
        let mut best: Option<(usize, f64, f64)> = None;
        for (i, tgt) in self.targets.iter().enumerate() {
            if !tgt.up {
                continue;
            }
            // Center of target body (mq011 targets hang down from Z=2.62 rail -> Collider0215 at local Z=-1.11; sq029 stands from Z=0 -> center Z+1.05)
            let center = if self.mode == TargetMode::ArGallery {
                [tgt.pos[0], tgt.pos[1], tgt.pos[2] + 1.05]
            } else {
                [tgt.pos[0], tgt.pos[1], tgt.pos[2] - 1.10]
            };
            let t = sp::dot(sp::sub(center, origin), n) / denom;
            if t <= 0.5 || t > 40.0 {
                continue;
            }
            let hp = sp::add(origin, sp::mul(dir, t));
            let rel = sp::sub(hp, center);
            let dx = sp::dot(rel, RANGE_RIGHT).abs();
            let dz = rel[2];
            if dx <= tgt.half_w && dz.abs() <= tgt.half_h && best.is_none_or(|(_, bt, _)| t < bt) {
                best = Some((i, t, dz));
            }
        }
        let Some((idx, _, dz)) = best else {
            self.streak = 0;
            return;
        };
        let mut wave_cleared = false;
        {
            let tgt = &mut self.targets[idx];
            if tgt.no_shoot {
                self.penalties += 1;
                self.score = (self.score - 150).max(0);
                self.streak = 0;
                play_sound_at_player("ui_hacking_access_denied");
                tgt.up = false;
                tgt.respawn_at = now + 0.9;
                play_target_anim(tgt.id, "up");
                log!("[Range] NO-SHOOT PENALTY! score={}\n", self.score);
            } else {
                tgt.hp -= 1;
                self.total_hits += 1;
                self.streak += 1;
                self.last_split_ms = ((now - self.last_hit_t) * 1000.0).clamp(0.0, 9999.0);
                self.last_hit_t = now;
                let headshot = dz > tgt.half_h * 0.45;
                let base_pts = if tgt.is_boss { 150 } else if headshot { 200 } else { 100 };
                self.score += base_pts * self.streak.min(4);
                let mi = self.mode as usize;
                if self.score > self.best_score[mi] {
                    self.best_score[mi] = self.score;
                }
                play_sound_at_player(if headshot || tgt.hp <= 0 { "ui_hacking_access_granted" } else { "ui_menu_hover" });
                if tgt.hp <= 0 {
                    tgt.up = false;
                    tgt.respawn_at = now + if self.mode == TargetMode::SteelDrill { 0.65 } else { 1.4 };
                    if self.mode == TargetMode::ArGallery {
                        sp::delete(tgt.id.take());
                        wave_cleared = self.targets.iter().all(|x| !x.up);
                    } else {
                        play_target_anim(tgt.id, "up");
                    }
                }
                log!("[Range] TARGET HIT mode={:?} headshot={headshot} score={} streak={}\n", self.mode, self.score, self.streak);
            }
        }
        if wave_cleared {
            self.wave += 1;
            self.spawn_ar_wave(now);
            log!("[Range] AR Gallery wave cleared -> starting wave {}\n", self.wave);
        }
        self.console_dirty = true;
    }

    fn tick_live_targets(&mut self, now: f64, dt: f64) {
        if self.mode == TargetMode::Bullseye {
            let want = DISTANCES[self.dist_idx];
            if (self.cur_dist - want).abs() > 0.005 {
                let step = RAIL_SPEED * dt;
                if (want - self.cur_dist).abs() <= step {
                    self.cur_dist = want;
                } else {
                    self.cur_dist += (want - self.cur_dist).signum() * step;
                }
                if self.board_ready {
                    let (c, r, u) = self.board_pose();
                    sp::set_world(&self.board.entity, c, sp::quad_pose(r, u));
                }
            }
            return;
        }
        if !self.drill_active {
            return;
        }
        if now >= self.drill_end_t {
            self.drill_active = false;
            self.console_dirty = true;
            play_sound_at_player("ui_hacking_access_granted");
            log!("[Range] drill finished: mode={:?} final score={}\n", self.mode, self.score);
            return;
        }
        let sec = (self.drill_end_t - now).ceil() as i32;
        if sec != self.last_hud_sec {
            self.last_hud_sec = sec;
            self.console_dirty = true;
        }
        let q = self.target_facing_q();
        let booth = self.booth;
        let mode = self.mode;
        for tgt in &mut self.targets {
            // mq011_target.ent spawns folded at -90 deg against ceiling: once entity streams in, play "down" to swing it vertical!
            if !tgt.anim_ready && mode != TargetMode::ArGallery {
                let e = sp::find_entity(tgt.id);
                if !e.is_null() {
                    tgt.anim_ready = true;
                    if tgt.up {
                        play_target_anim(tgt.id, "down");
                    }
                }
            }
            if !tgt.up && mode != TargetMode::ArGallery && now >= tgt.respawn_at {
                tgt.up = true;
                tgt.hp = tgt.max_hp;
                tgt.up_since = now;
                if mode == TargetMode::SteelDrill {
                    tgt.base_x = -2.2 + next_rand(&mut self.rng) * 4.4;
                    tgt.dist = 6.5 + next_rand(&mut self.rng) * 8.0;
                    tgt.no_shoot = next_rand(&mut self.rng) < 0.28;
                    let b = BOOTHS[booth];
                    tgt.pos = sp::add(sp::add(sp::add(b, sp::mul(RANGE_FWD, tgt.dist)), sp::mul(RANGE_RIGHT, tgt.base_x)), [0.0, 0.0, 2.62]);
                    let e = sp::find_entity(tgt.id);
                    sp::set_world(&e, tgt.pos, q);
                }
                play_target_anim(tgt.id, "down");
                self.console_dirty = true;
            }
            if tgt.up && tgt.vel_x.abs() > 0.01 {
                tgt.base_x += tgt.vel_x * dt;
                if tgt.base_x > tgt.span_x {
                    tgt.base_x = tgt.span_x;
                    tgt.vel_x = -tgt.vel_x.abs();
                } else if tgt.base_x < -tgt.span_x {
                    tgt.base_x = -tgt.span_x;
                    tgt.vel_x = tgt.vel_x.abs();
                }
                let b = BOOTHS[booth];
                let z_off = if mode == TargetMode::ArGallery { 0.0 } else { 2.55 };
                tgt.pos = sp::add(sp::add(sp::add(b, sp::mul(RANGE_FWD, tgt.dist)), sp::mul(RANGE_RIGHT, tgt.base_x)), [0.0, 0.0, z_off]);
                let e = sp::find_entity(tgt.id);
                sp::set_world(&e, tgt.pos, q);
            }
        }
    }

    fn apply_console_act(&mut self, act: ConsoleAct, now: f64) {
        match act {
            ConsoleAct::DistUp => {
                if self.dist_idx + 1 < DISTANCES.len() {
                    self.dist_idx += 1;
                    self.console_dirty = true;
                    play_sound_at_player("ui_menu_onpress");
                }
            }
            ConsoleAct::DistDown => {
                if self.dist_idx > 0 {
                    self.dist_idx -= 1;
                    self.console_dirty = true;
                    play_sound_at_player("ui_menu_onpress");
                }
            }
            ConsoleAct::Reset => {
                self.hits.clear();
                self.score = 0;
                self.console_dirty = true;
                self.board_dirty = true;
                play_sound_at_player("ui_menu_onpress");
            }
            ConsoleAct::Mode(m) => {
                self.switch_mode(m, now);
                play_sound_at_player("ui_menu_onpress");
            }
            ConsoleAct::StartDrill => {
                self.start_drill(now);
            }
        }
    }

    pub(super) fn tick(&mut self, now: f64, dt: f64, booth: usize, booth_warn: bool, shots: &[ShotRay]) -> [Option<(V3, V3)>; 2] {
        if booth != self.booth {
            self.set_booth(booth);
        }
        if booth_warn != self.booth_warn {
            self.booth_warn = booth_warn;
            self.console_dirty = true;
        }
        let console_ok = self.ensure_console();
        let board_ok = self.ensure_board();

        for &shot in shots {
            self.process_shot(shot, now);
        }
        self.tick_live_targets(now, dt);

        if board_ok && self.board_dirty {
            self.redraw_board();
        }
        // Hitch audit #2: coalesce rapid multi-pellet shotgun / full-auto console rebuilds to <= 10 Hz (button clicks
        // reset `last_console_redraw = -1.0` so UI interaction remains 100% instant).
        if console_ok && self.console_dirty && (self.last_console_redraw < 0.0 || now - self.last_console_redraw >= 0.10) {
            self.last_console_redraw = now;
            self.redraw_console(now);
        }
        if !console_ok {
            self.wants_trig = false;
            return [None, None];
        }

        // VR pointer interaction on Booth Console (fingertip touch + short-range laser ray!)
        let (center, right, up) = self.console_pose();
        let v4 = |v: V3, w: f32| [v[0] as f32, v[1] as f32, v[2] as f32, w];
        // SAFETY: VRMenuPointer reads live tracked hands on main thread.
        let pts = unsafe { cvr_rig::vrik::vr_menu::menu_pointer(v4(center, 1.0), v4(right, 0.0), v4(up, 0.0), [CONSOLE_W as f32, CONSOLE_H as f32, 0.0, 0.0]) };
        if pts.len() < 8 {
            self.wants_trig = false;
            return [None, None];
        }
        let mut any_ray = false;
        let mut beam_ends: [Option<(V3, V3)>; 2] = [None, None];
        let mut clicked: Option<ConsoleAct> = None;
        for h in 0..2usize {
            self.cursor[h].tick_fx(now);
            let fp = pts[4 * h];
            let ry = pts[4 * h + 1];
            let org = pts[4 * h + 2];
            let hit = pts[4 * h + 3];
            let trig = org[3] > 0.65;
            let trig_edge = trig && !self.trig_prev[h];
            self.trig_prev[h] = trig;

            let poke_in = fp[3] > 0.5 && fp[0] >= 0.0 && fp[0] <= 1.0 && fp[1] >= 0.0 && fp[1] <= 1.0 && fp[2] >= -0.04 && fp[2] <= 0.08;
            let poke_press = poke_in && fp[2] <= 0.014;
            let poke_edge = poke_press && !self.poke_prev[h];
            self.poke_prev[h] = poke_press;

            let ray_in = ry[3] > 0.5 && ry[0] >= 0.0 && ry[0] <= 1.0 && ry[1] >= 0.0 && ry[1] <= 1.0 && f64::from(ry[2]) <= CONSOLE_MAX_RAY;
            let uv = if poke_in {
                Some((f64::from(fp[0]), f64::from(fp[1])))
            } else if ray_in {
                any_ray = true;
                beam_ends[h] = Some(([f64::from(org[0]), f64::from(org[1]), f64::from(org[2])], [f64::from(hit[0]), f64::from(hit[1]), f64::from(hit[2])]));
                Some((f64::from(ry[0]), f64::from(ry[1])))
            } else {
                None
            };
            let new_hov = if let Some((u, v)) = uv {
                let (px, py) = (u * CW, v * CH);
                let hov = self.btns.iter().position(|b| px >= b.x && px <= b.x + b.w && py >= b.y && py <= b.y + b.h);
                let col = if hov.is_some() { super::menu_ink::YELLOW } else { super::menu_ink::CYAN };
                let size = if poke_in { 34.0 + 18.0 * (1.0 - (f64::from(fp[2]) / 0.08).clamp(0.0, 1.0)) } else if trig { 34.0 } else { 46.0 };
                self.cursor[h].set(px, py, size, col, 1.0);
                hov
            } else {
                self.cursor[h].hide();
                None
            };
            if new_hov != self.hover_idx[h] {
                if let Some(old) = self.hover_idx[h] {
                    if let Some(b) = self.btns.get(old) {
                        ink::tint(&b.bg, b.base_col);
                    }
                }
                if let Some(nh) = new_hov {
                    if let Some(b) = self.btns.get(nh) {
                        ink::tint(&b.bg, BG_CARD_HOV);
                        sp::haptic(h + 1, HAPTIC_HOVER);
                    }
                }
                self.hover_idx[h] = new_hov;
            }
            if (poke_edge || (ray_in && trig_edge)) && clicked.is_none() {
                if let Some(idx) = new_hov {
                    sp::haptic(h + 1, HAPTIC_CLICK);
                    if let Some((u, v)) = uv {
                        self.cursor[h].pulse(u * CW, v * CH, now);
                    }
                    clicked = self.btns.get(idx).map(|b| b.act);
                }
            }
        }
        if let Some(act) = clicked {
            self.last_console_redraw = -1.0;
            self.apply_console_act(act, now);
        }
        self.wants_trig = any_ray;
        beam_ends
    }

    // ---- Dev helpers
    pub(super) fn dev_set_mode(&mut self, name: &str) -> String {
        let m = match name.to_lowercase().as_str() {
            "bullseye" | "precision" => TargetMode::Bullseye,
            "steel" | "popup" => TargetMode::SteelDrill,
            "moving" | "mq011" => TargetMode::MovingContest,
            "ar" | "sq029" => TargetMode::ArGallery,
            _ => return format!("unknown mode {name}"),
        };
        self.switch_mode(m, super::belt::now());
        format!("mode={name}")
    }

    pub(super) fn dev_distance(&mut self, dir: &str) -> String {
        match dir {
            "up" | "+" => self.apply_console_act(ConsoleAct::DistUp, super::belt::now()),
            "down" | "-" => self.apply_console_act(ConsoleAct::DistDown, super::belt::now()),
            _ => {}
        }
        format!("target_dist={:.0}m", DISTANCES[self.dist_idx])
    }

    pub(super) fn dev_reset(&mut self) {
        self.apply_console_act(ConsoleAct::Reset, super::belt::now());
    }
}
