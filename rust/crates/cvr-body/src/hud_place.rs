//! WHERE THE HUD'S PANELS STAND: each channel's panel in the tracking space for one frame -- in its free-look cone,
//! turned with the body, or locked to the head; at the channel's distance (an interaction prompt at its object's
//! depth), kept in front of the world and out of the way of a hand, of its field of view's size. A frame's panels are
//! placed against the head that frame was drawn for; cvr-render's hud_frame draws them into the engine's frame through
//! each eye of it.
use crate::cmath::{clamp, cos, sin, tan};
use crate::hud::{cvr_hud_head_yaw, DisplayClock, Follow};
use crate::xr::{rotate_vector, Quat, Vec3};

/// cvr::hud::Channel.
pub const MAIN: u32 = 0;
pub const INTERACTION: u32 = 1;
pub const BASILISK: u32 = 2;
pub const SURVEILLANCE: u32 = 3;
pub const HIT_MARKER: u32 = 4;
/// The vehicle's minimap: in the HUD at its tile's place, or projected over a car's hood or a bike's bars.
pub const VEHICLE_MINIMAP: u32 = 5;
pub const CHANNELS: usize = 6;
const RAD: f32 = 0.01745329252;

/// include/Runtimes/HudClearance.hpp.
pub mod clearance {
    pub const MARGIN: f32 = 0.15;
    pub const MIN_DISTANCE: f32 = 0.35;
    pub const FREE: f32 = 99.0;
    pub const HAND_RADIUS: f32 = 0.08;
    pub const HAND_OUT_SCALE: f32 = 2.0;
    /// In front of the nearest surface, never nearer than the reading minimum nor farther than configured.
    pub fn limit(configured: f32, published: f32) -> f32 {
        if published <= 0.0 {
            return configured;
        }
        let mut l = published - MARGIN;
        if l > configured {
            l = configured;
        }
        if l < MIN_DISTANCE {
            l = MIN_DISTANCE;
        }
        l
    }
    /// The front of a tracked hand inside the panel's field of view (head-local), or FREE.
    pub fn hand_front(x: f32, y: f32, z: f32, tan_h: f32, tan_v: f32) -> f32 {
        let depth = -z;
        if depth <= HAND_RADIUS {
            return FREE;
        }
        let (ax, ay) = (if x < 0.0 { -x } else { x }, if y < 0.0 { -y } else { y });
        if ax - HAND_RADIUS > tan_h * depth || ay - HAND_RADIUS > tan_v * depth {
            return FREE;
        }
        depth - HAND_RADIUS
    }
    /// The out-of-view scale while a hand is in front: quickly out, slowly back.
    pub fn out_step(current: f32, hand_in: bool, dt: f32, out_scale: f32) -> f32 {
        let target = if hand_in { out_scale } else { 1.0 };
        let mut k = (if hand_in { 12.0 } else { 4.0 }) * dt;
        if k > 1.0 {
            k = 1.0;
        }
        if k < 0.0 {
            k = 0.0;
        }
        current + (target - current) * k
    }
    /// The distance towards its limit: a big step in snaps, small ones in are quick, out is slow.
    pub fn step(current: f32, target: f32, dt: f32) -> f32 {
        if current <= 0.0 {
            return target;
        }
        if target < current * 0.6 {
            return target;
        }
        let mut k = (if target < current { 25.0 } else { 2.5 }) * dt;
        if k > 1.0 {
            k = 1.0;
        }
        if k < 0.0 {
            k = 0.0;
        }
        current + (target - current) * k
    }
    /// src/Natives/HudClearance.cpp GrowFactor: a panel brought nearer grows back part of what it lost.
    pub fn grow_factor(configured: f32, distance: f32, grow: f32) -> f32 {
        if !(grow > 0.0) || !(distance > 0.0) || !(configured > distance) {
            return 1.0;
        }
        let g = if grow > 1.0 { 1.0 } else { grow };
        crate::cmath::pow(configured / distance, g)
    }
}
/// include/Runtimes/InteractionDepth.hpp StepDistance: the prompt glides to its object's depth; a new target far from
/// the current one snaps.
pub fn step_distance(current: f32, target: f32, dt: f32) -> f32 {
    if current <= 0.0 || target <= 0.0 {
        return target;
    }
    let ratio = if target > current { target / current } else { current / target };
    if ratio > 1.5 {
        return target;
    }
    let mut k = dt * 10.0;
    if k > 1.0 {
        k = 1.0;
    }
    if k < 0.0 {
        k = 0.0;
    }
    current + (target - current) * k
}

/// The player's settings of the panels (vrport.ini's xr_hud_*, xr_interaction_*, xr_loot_follow_deg).
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub follow_mode: i32,
    pub stereo_depth: bool,
    pub follow_deg: f32,
    pub interaction_follow_deg: f32,
    pub loot_follow_deg: f32,
    pub interaction_distance: f32,
    pub interaction_fov: f32,
    pub fov: f32,
    pub distance: f32,
    pub interaction_anchor: bool,
    pub clearance: bool,
    pub clearance_grow: f32,
    pub clearance_hands: bool,
    pub clearance_hands_scale: f32,
}
/// What one frame's panels are placed against.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    /// The head this frame was drawn for, in the tracking space.
    pub orientation: Quat,
    pub position: Vec3,
    /// The tracking space's serial (a recentre starts the follow afresh), the frame's time (ns), the body's heading.
    pub origin: u64,
    pub time_ns: i64,
    pub body_yaw: f32,
    /// The gaze centre's vertical tangent (the scanner's panel stands on the gaze line).
    pub gaze_y: f32,
    /// The interaction prompt's object depth (m; 0 none) and the nearest surface ahead (m; 0 none).
    pub interaction_depth: f32,
    pub clearance: f32,
    /// The tracked hands, head-local.
    pub hands: [Option<[f32; 3]>; 2],
}
/// The channel's canvas: its size, and whether the interaction window shows loot (its own cone).
#[derive(Clone, Copy, Debug)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub loot_visible: bool,
}
/// A panel in the tracking space: its centre's pose (facing along +Z), its size (m); `infinity` sees it in the same
/// direction from each eye (the eye's translation cancelled).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panel {
    pub orientation: Quat,
    pub position: Vec3,
    pub width: f32,
    pub height: f32,
    pub infinity: bool,
}
impl Panel {
    /// The panel as the eye at `eye` sees it, drawn for a head at `head` (positions in the tracking space).
    pub fn for_eye(&self, eye: Vec3, head: Vec3) -> Panel {
        if !self.infinity {
            return *self;
        }
        let p = self.position;
        Panel { position: Vec3 { x: p.x + eye.x - head.x, y: p.y + eye.y - head.y, z: p.z + eye.z - head.z }, ..*self }
    }
    /// A numeric guard: finite, a unit orientation, a size.
    pub fn drawable(&self) -> bool {
        let (p, q) = (self.position, self.orientation);
        let n = q.x as f64 * q.x as f64 + q.y as f64 * q.y as f64 + q.z as f64 * q.z as f64 + q.w as f64 * q.w as f64;
        (p.x + p.y + p.z).is_finite() && n >= 0.99 * 0.99 && n <= 1.01 * 1.01 && self.width.is_finite() && self.height.is_finite()
            && self.width > 0.0 && self.height > 0.0
    }
    /// The part `rect` (x, y, width, height of the panel's canvas, 0 .. 1 from its top left) of this panel.
    pub fn part(&self, rect: [f32; 4]) -> Panel {
        let offset = rotate_vector(self.orientation, Vec3 {
            x: (rect[0] + rect[2] * 0.5 - 0.5) * self.width,
            y: (0.5 - rect[1] - rect[3] * 0.5) * self.height,
            z: 0.0,
        });
        let p = self.position;
        Panel {
            position: Vec3 { x: p.x + offset.x, y: p.y + offset.y, z: p.z + offset.z },
            width: rect[2] * self.width,
            height: rect[3] * self.height,
            ..*self
        }
    }
}
/// The projected vehicle map: the map at its placement's size, the quest text under it -- the image grows downward and
/// the map stays where it was. `split` the map's share of the canvas height; `world_scale` the anchor's, so the map
/// keeps its size against the vehicle as its placement does.
pub fn projected_map(orientation: Quat, position: Vec3, bike: bool, split: f32, world_scale: f32) -> Panel {
    let place = crate::vehicle_minimap::minimap_placement_for(bike);
    let ws = if world_scale.is_finite() && world_scale > 0.0 { world_scale } else { 1.0 };
    let split = if split > 0.05 && split <= 1.0 { split } else { 1.0 };
    let map_height = place.height / ws;
    let height = map_height / split;
    let down = rotate_vector(orientation, Vec3 { x: 0.0, y: -(height - map_height) * 0.5, z: 0.0 });
    Panel {
        orientation,
        position: Vec3 { x: position.x + down.x, y: position.y + down.y, z: position.z + down.z },
        width: place.width / ws,
        height,
        infinity: false,
    }
}

#[derive(Clone, Copy, Debug)]
struct Channel {
    follow: Follow,
    clock: DisplayClock,
    mode: i32,
    origin: u64,
}
const CHANNEL: Channel = Channel {
    follow: Follow { yaw: 0.0, valid: false, following: false, delay_pending: false, still_yaw: 0.0, still_seconds: 0.0 },
    clock: DisplayClock { last: 0, elapsed: 0.0 },
    mode: -1,
    origin: 0,
};
/// The panels' follow state between frames.
#[derive(Clone, Copy, Debug)]
pub struct Placer {
    channels: [Channel; CHANNELS],
    anchor_distance: f32,
    clearance_distance: [f32; 2],
    hand_out_scale: [f32; 2],
}
impl Default for Placer {
    fn default() -> Self {
        Self::new()
    }
}
impl Placer {
    pub const fn new() -> Placer {
        Placer { channels: [CHANNEL; CHANNELS], anchor_distance: 0.0, clearance_distance: [0.0; 2], hand_out_scale: [1.0, 1.0] }
    }
    /// The channel is not shown (switched off, a menu): its follow starts afresh next time.
    pub fn rest(&mut self, channel: u32) {
        if let Some(c) = self.channels.get_mut(channel as usize) {
            c.follow.valid = false;
            c.follow.following = false;
            c.follow.reset_delay();
            c.clock = DisplayClock::default();
        }
    }
    /// The heading a channel's panel holds (MAIN's, for the diagnostics).
    pub fn yaw(&self, channel: u32) -> f32 {
        self.channels.get(channel as usize).map_or(0.0, |c| c.follow.yaw)
    }
    pub fn mode(&self, channel: u32) -> i32 {
        self.channels.get(channel as usize).map_or(-1, |c| c.mode)
    }
    /// The channel's panel for this frame. Not the vehicle map's: it hangs on the main panel (Panel::part) or on the
    /// vehicle (projected_map).
    pub fn place(&mut self, channel: u32, s: &Settings, f: &Frame, canvas: &Canvas) -> Option<Panel> {
        if channel as usize >= CHANNELS || channel == VEHICLE_MINIMAP || canvas.width == 0 || canvas.height == 0 {
            return None;
        }
        // Loot and its tooltip share the interaction texture: their cone travels with the captured frame.
        let degrees = if channel == INTERACTION {
            if canvas.loot_visible {
                s.loot_follow_deg
            } else {
                s.interaction_follow_deg
            }
        } else {
            s.follow_deg
        };
        // A zero interaction or loot cone is the head-locked panel, like the hit marker's.
        let head_locked = channel == BASILISK || channel == SURVEILLANCE || channel == HIT_MARKER || (channel == INTERACTION && degrees <= 0.0);
        let wanted_mode = if head_locked {
            2
        } else if channel == MAIN {
            s.follow_mode
        } else {
            0
        };
        let c = &mut self.channels[channel as usize];
        if c.origin != f.origin || c.mode != wanted_mode {
            c.follow.valid = false;
            c.follow.following = false;
            c.follow.reset_delay();
            c.clock = DisplayClock::default();
            c.origin = f.origin;
            c.mode = wanted_mode;
        }
        let dt = c.clock.step(f.time_ns);
        let q = f.orientation;
        let head_yaw = cvr_hud_head_yaw(q.x, q.y, q.z, q.w, if c.follow.valid { c.follow.yaw } else { f.body_yaw });
        let cone = clamp(degrees, 5.0, 90.0) * RAD;
        let yaw = if head_locked {
            head_yaw
        } else if c.mode == 1 && f.body_yaw.is_finite() {
            f.body_yaw
        } else {
            c.follow.update(head_yaw, cone, c.clock.elapsed, channel == MAIN)
        };
        if head_locked || c.mode == 1 {
            c.follow.yaw = yaw;
            c.follow.valid = true;
            c.follow.following = false;
            c.follow.reset_delay();
        }
        let mut distance = clamp(if channel == INTERACTION { s.interaction_distance } else { s.distance }, 0.5, 5.0);
        // The prompt at its object's depth, 10 cm in front of it.
        if channel == INTERACTION && s.interaction_anchor {
            if f.interaction_depth > 0.0 {
                self.anchor_distance = step_distance(self.anchor_distance, clamp(f.interaction_depth - 0.10, 0.35, 6.0), dt);
                distance = self.anchor_distance;
            } else {
                self.anchor_distance = 0.0;
            }
        }
        let main_or_prompt = channel == MAIN || channel == INTERACTION;
        let slot = if channel == MAIN { 0 } else { 1 };
        let panel_fov = clamp(if channel == INTERACTION { s.interaction_fov } else { s.fov }, 30.0, 120.0) * RAD;
        let aspect = canvas.width as f32 / canvas.height as f32;
        // The nearest tracked hand inside this panel's field of view.
        let mut hand_front = clearance::FREE;
        if s.clearance && s.clearance_hands && main_or_prompt {
            let tan_v = tan(panel_fov * 0.5);
            let tan_h = tan_v * aspect;
            for hand in f.hands.iter().flatten() {
                let front = clearance::hand_front(hand[0], hand[1], hand[2], tan_h, tan_v);
                if front < hand_front {
                    hand_front = front;
                }
            }
        }
        let mut configured = 0.0f32;
        if channel == INTERACTION && self.anchor_distance > 0.0 && s.clearance {
            distance = clearance::limit(distance, f.clearance);
            self.clearance_distance[1] = distance;
        } else if main_or_prompt && s.clearance {
            configured = distance;
            self.clearance_distance[slot] = clearance::step(self.clearance_distance[slot], clearance::limit(distance, f.clearance), dt);
            distance = self.clearance_distance[slot];
        }
        let h = f.position;
        let (orientation, position) = if head_locked {
            // A zero cone follows the complete head immediately. Unify both SURVEILLANCE (scanner) and
            // INTERACTION (looting / world prompts) on the angular-midpoint vertical gaze centre.
            let gaze_y = if channel == SURVEILLANCE || channel == INTERACTION { f.gaze_y } else { 0.0 };
            let o = rotate_vector(f.orientation, Vec3 { x: 0.0, y: distance * gaze_y, z: -distance });
            (f.orientation, Vec3 { x: h.x + o.x, y: h.y + o.y, z: h.z + o.z })
        } else {
            let gaze_y = if channel == INTERACTION { f.gaze_y } else { 0.0 };
            (
                Quat { x: 0.0, y: sin(yaw * 0.5), z: 0.0, w: cos(yaw * 0.5) },
                Vec3 { x: h.x - sin(yaw) * distance, y: h.y + distance * gaze_y, z: h.z - cos(yaw) * distance },
            )
        };
        let mut hand_out = 1.0f32;
        if main_or_prompt {
            self.hand_out_scale[slot] =
                clearance::out_step(self.hand_out_scale[slot], hand_front < distance, dt, clamp(s.clearance_hands_scale, 1.0, 3.0));
            hand_out = self.hand_out_scale[slot];
        }
        let grow = if configured > 0.0 { clearance::grow_factor(configured, distance, s.clearance_grow) } else { 1.0 };
        let height = 2.0 * distance * tan(panel_fov * 0.5) * grow * hand_out;
        Some(Panel {
            orientation,
            position,
            width: height * aspect,
            height,
            // The scanner stays at its depth with stereo depth off: its reticle and details are drawn for both eyes.
            infinity: !(s.stereo_depth && channel != SURVEILLANCE),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }
    fn settings() -> Settings {
        Settings {
            follow_mode: 0,
            stereo_depth: true,
            follow_deg: 60.0,
            interaction_follow_deg: 0.0,
            loot_follow_deg: 20.0,
            interaction_distance: 2.0,
            interaction_fov: 75.0,
            fov: 65.4,
            distance: 1.5,
            interaction_anchor: false,
            clearance: false,
            clearance_grow: 0.5,
            clearance_hands: false,
            clearance_hands_scale: 2.0,
        }
    }
    fn frame(yaw: f32, time_ns: i64) -> Frame {
        Frame {
            orientation: Quat { x: 0.0, y: sin(yaw * 0.5), z: 0.0, w: cos(yaw * 0.5) },
            position: Vec3 { x: 0.0, y: 1.7, z: 0.0 },
            origin: 1,
            time_ns,
            body_yaw: 0.0,
            gaze_y: 0.0,
            interaction_depth: 0.0,
            clearance: 0.0,
            hands: [None; 2],
        }
    }
    const CANVAS: Canvas = Canvas { width: 1864, height: 2016, loot_visible: false };
    #[test]
    fn the_clearance_asserts_of_the_header() {
        use clearance::*;
        assert!(near(limit(1.5, FREE), 1.5), "open space: as configured");
        let f = hand_front(0.0, 0.0, -0.40, 0.6, 0.6);
        assert!(f < 0.33 && f > 0.31, "a hand 40 cm ahead: its front at 32 cm");
        assert!(hand_front(0.0, -0.60, -0.40, 0.6, 0.6) >= FREE);
        assert!(hand_front(0.0, 0.0, 0.10, 0.6, 0.6) >= FREE);
        assert!(out_step(1.0, true, 1.0, HAND_OUT_SCALE) == HAND_OUT_SCALE && out_step(HAND_OUT_SCALE, false, 1.0, HAND_OUT_SCALE) == 1.0);
        assert!(near(limit(1.5, 0.0), 1.5));
        assert!(near(limit(1.5, 1.0), 0.85));
        assert!(near(limit(1.5, 0.3), MIN_DISTANCE));
        assert!(near(limit(2.02, 5.0), 2.02));
        assert!(near(step(1.5, 0.5, 0.011), 0.5));
        assert!(step(1.5, 1.2, 0.011) < 1.5 && step(1.5, 1.2, 0.011) > 1.2);
        assert!(step(1.0, 1.5, 0.011) - 1.0 < 0.05);
        assert!(near(grow_factor(2.0, 1.0, 0.5), 2f32.sqrt()));
        assert_eq!(grow_factor(1.0, 2.0, 0.5), 1.0, "never shrinks");
    }
    #[test]
    fn the_prompt_glides_to_its_object() {
        assert!(near(step_distance(0.0, 1.2, 0.011), 1.2));
        assert!(near(step_distance(2.0, 0.8, 0.011), 0.8));
        assert!(near(step_distance(0.8, 3.0, 0.011), 3.0));
        let g = step_distance(1.0, 1.2, 0.011);
        assert!(g > 1.0 && g < 1.2);
        assert!(near(step_distance(1.0, 1.2, 1.0), 1.2));
    }
    #[test]
    fn the_main_panel_stands_ahead_and_holds_its_cone() {
        let (mut p, s) = (Placer::new(), settings());
        let a = p.place(MAIN, &s, &frame(0.0, 1_000_000_000), &CANVAS).unwrap();
        assert!(near(a.position.z, -1.5) && near(a.position.y, 1.7) && !a.infinity);
        assert!(near(a.height, 3.0 * tan(0.5 * 65.4 * RAD)) && near(a.width / a.height, 1864.0 / 2016.0));
        // 30 degrees inside the 60 degree cone: the panel stays where it was
        let b = p.place(MAIN, &s, &frame(0.5236, 1_011_000_000), &CANVAS).unwrap();
        assert_eq!(a, b);
        // past it: 3 rad/s after the head, the menu's word for word
        let c = p.place(MAIN, &s, &frame(1.2, 1_031_000_000), &CANVAS).unwrap();
        assert!(near(p.yaw(MAIN), 0.06) && c.position.x < 0.0, "{}", p.yaw(MAIN));
        // turned with the body
        let body = Settings { follow_mode: 1, ..s };
        let d = p.place(MAIN, &body, &Frame { body_yaw: 0.4, ..frame(1.2, 1_041_000_000) }, &CANVAS).unwrap();
        assert!(near(p.yaw(MAIN), 0.4) && near(d.position.x, -1.5 * sin(0.4)));
        // a recentre starts afresh at the head's heading
        let e = p.place(MAIN, &s, &Frame { origin: 2, ..frame(1.2, 1_051_000_000) }, &CANVAS).unwrap();
        assert!(near(p.yaw(MAIN), 1.2) && near(e.position.x, -1.5 * sin(1.2)));
    }
    #[test]
    fn the_head_locked_panels_follow_the_whole_head() {
        let (mut p, s) = (Placer::new(), settings());
        // a zero interaction cone
        let f = frame(0.7, 1_000_000_000);
        let a = p.place(INTERACTION, &s, &f, &CANVAS).unwrap();
        assert_eq!(a.orientation, f.orientation);
        assert!(near(a.position.x, -2.0 * sin(0.7)) && near(a.position.z, -2.0 * cos(0.7)));
        // loot has its own cone
        let b = p.place(INTERACTION, &s, &f, &Canvas { loot_visible: true, ..CANVAS }).unwrap();
        assert!(b.orientation.x == 0.0 && p.mode(INTERACTION) == 0);
        // the scanner on the gaze line, at its depth's infinity whatever the stereo depth
        let g = Frame { gaze_y: -0.1, ..frame(0.0, 1_000_000_000) };
        let c = p.place(SURVEILLANCE, &s, &g, &CANVAS).unwrap();
        assert!(near(c.position.y, 1.7 - 0.15) && c.infinity);
        assert!(!p.place(HIT_MARKER, &s, &g, &CANVAS).unwrap().infinity);
    }
    #[test]
    fn an_infinity_panel_cancels_the_eye() {
        let (mut p, s) = (Placer::new(), Settings { stereo_depth: false, ..settings() });
        let f = frame(0.0, 1_000_000_000);
        let a = p.place(MAIN, &s, &f, &CANVAS).unwrap();
        assert!(a.infinity);
        let eye = Vec3 { x: 0.032, y: 1.7, z: 0.0 };
        let seen = a.for_eye(eye, f.position);
        assert!(near(seen.position.x - eye.x, a.position.x - f.position.x) && near(seen.position.z, a.position.z));
        assert_eq!(Panel { infinity: false, ..a }.for_eye(eye, f.position).position, a.position);
    }
    #[test]
    fn the_maps_tile_and_its_projection() {
        let main = Panel { orientation: Quat::IDENTITY, position: Vec3 { x: 0.0, y: 1.7, z: -1.5 }, width: 2.0, height: 1.0, infinity: true };
        let tile = main.part([0.75, 0.0, 0.25, 0.5]);
        assert!(near(tile.position.x, 0.75) && near(tile.position.y, 1.95) && near(tile.width, 0.5) && near(tile.height, 0.5) && tile.infinity);
        // the projected map keeps its place, the quest text's band grows under it
        let whole = projected_map(Quat::IDENTITY, Vec3::default(), false, 1.0, 1.0);
        let split = projected_map(Quat::IDENTITY, Vec3::default(), false, 0.65, 1.0);
        assert!(near(whole.height, 0.12) && near(split.height * 0.65, 0.12));
        assert!(near(split.position.y + split.height * 0.5, whole.height * 0.5), "the top edge stays");
        // a doubled world scale shows the vehicle at half size, and the map with it
        let half = projected_map(Quat::IDENTITY, Vec3::default(), false, 0.65, 2.0);
        assert!(near(half.width, 0.10) && near(half.height, split.height * 0.5));
        assert!(near(half.position.y + half.height * 0.5, 0.03), "the top edge stays at the scaled map's");
        assert_eq!(projected_map(Quat::IDENTITY, Vec3::default(), false, 1.0, 0.0), whole);
        assert!(whole.drawable() && !Panel { width: f32::NAN, ..whole }.drawable());
    }
    #[test]
    fn a_hand_before_the_panel_moves_it_out() {
        let (mut p, s) = (Placer::new(), Settings { clearance: true, clearance_hands: true, ..settings() });
        let a = p.place(MAIN, &s, &frame(0.0, 1_000_000_000), &CANVAS).unwrap();
        let mut f = frame(0.0, 1_050_000_000);
        f.hands[1] = Some([0.1, -0.1, -0.5]);
        let b = p.place(MAIN, &s, &f, &CANVAS).unwrap();
        assert!(b.height > a.height);
        // a wall 1 m ahead brings it nearer (and grows it back by half of what it lost)
        let mut w = frame(0.0, 2_000_000_000);
        w.clearance = 0.9;
        let mut q = Placer::new();
        let c = q.place(MAIN, &Settings { clearance_hands: false, ..s }, &w, &CANVAS).unwrap();
        assert!(near(c.position.z, -0.75) && near(c.height, 2.0 * 0.75 * tan(0.5 * 65.4 * RAD) * 2f32.sqrt()));
    }
}
