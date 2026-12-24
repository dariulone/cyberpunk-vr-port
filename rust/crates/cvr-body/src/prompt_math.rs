//! The game's interaction prompt at the thing it belongs to (cvr-ffi mechanics/prompts.rs, xr_prompts_at_objects): the
//! arithmetic of where the prompt hangs, when it goes back to the interaction panel and where it goes back to, kept
//! here so it is tested with a plain `cargo test`. The numbers were tuned in the headset with a redscript mod that did
//! the same:
//!
//! - WHOSE PROMPT: an object with an interaction layer on for the player, on a layer that can show a prompt (not one of
//!   [`NO_PROMPT_LAYERS`], the "within 35 m" and hint layers of the game's .interaction files), whose display name is
//!   the prompt's title; several: the one nearest the middle of the view ([`off_middle`]).
//! - A PERSON: beside the head ([`beside_point`], to its right as you see it, so the face stays clear); the head out of
//!   the view: the chest, else the hips ([`body_point`]). Pinned at that spot of its own (pinned at the head and drawn
//!   beside it, it lay out on a card facing the eye at the head, and shrank with the distance between them), and the
//!   same size to the eye wherever the spot is in the view ([`steady_size`]). The spot out of view: the panel.
//! - A VEHICLE: the game's own UI spot for the seat (or trunk, hood) whose layer offers the prompt, a door's lowered
//!   [`DOOR_SPOT_DROP_M`] to its window; a bike: its one spot above it ([`vehicle_point`]).
//! - ANYTHING ELSE: above its interaction spot by [`above_spot`] (below it for an arcade machine); no spot:
//!   [`NO_SLOT_LIFT_M`] above its origin ([`object_point`]).
//! - THE EDGE RULE (all but people): in view or up to [`EDGE_KEEP`] out the prompt stays at its object, drawn at most
//!   [`EDGE_INSET`] from the view's middle; further out it goes back to the panel.
//! - NO FLICKER ([`Switch`]): a prompt in the world stays there while its object is placeable; once given back to the
//!   panel, it returns to the world only after its object has been placeable for [`RETURN_HOLD_S`] without a break.
//! - BACK HOME ([`return_place`]): before the sibling that was right after it, else after the one right before it, else
//!   at its old place -- so it lands in the right order whatever else has been taken out of the same parent meanwhile.

/// The prompt's size against the panel's drawing of it (the hub draws on a larger canvas than ours).
pub const SCALE: f32 = 0.45;
/// An object without an interaction spot (or a vehicle without its UI spots): this far above its origin (m).
pub const NO_SLOT_LIFT_M: f32 = 1.0;
/// Above the spot of a device that is not a door (m): a radio's or a computer's own markings sat right under it.
pub const ABOVE_DEVICE_M: f32 = 0.35;
/// Above the spot of anything else: doors, loot, bodies (m).
pub const ABOVE_OTHER_M: f32 = 0.15;
/// Below the spot of an arcade machine (m): the spot is at its screen, about 1.3 m up; its controls are near 1 m.
pub const ARCADE_BELOW_M: f32 = 0.30;
/// A car's door spot is 0.5 m out and 1 m up from its seat; this much lower is about the door's window (m).
pub const DOOR_SPOT_DROP_M: f32 = 0.6;
/// A person without a head slot: their head this far above their feet (m).
pub const HEAD_FALLBACK_M: f32 = 1.65;
/// The chest and the hips, as shares of the way from the feet to the head.
pub const CHEST_PART: f32 = 0.6;
pub const HIPS_PART: f32 = 0.3;
/// A body point is "in view" for the choice of head, chest or hips within this much of the view's half-size.
pub const CENTRAL: f32 = 1.0;
/// A screen point within this much of the view's half-size keeps the prompt at its object.
pub const EDGE_KEEP: f32 = 1.5;
/// The prompt is drawn at most this far from the view's middle (a screen point's -1..1).
pub const EDGE_INSET: f32 = 0.8;
/// A person's prompt starts this far to the right of their head, sideways to the line of sight (m)...
pub const BESIDE_GAP_M: f32 = 0.25;
/// ...and at most this share of their distance (about 17 degrees): someone close has it close to their head too.
pub const BESIDE_MAX_SLOPE: f32 = 0.3;
/// A person's prompt away from the view's middle is drawn at most this much bigger to keep its size ([`steady_size`]).
pub const STEADY_SIZE_MAX: f32 = 2.0;
/// The longest a new prompt is kept see-through while its owner is not found yet (s).
pub const VEIL_MAX_S: f64 = 0.25;
/// Given back to the panel, a prompt returns to its object only after the object has been placeable this long (s).
pub const RETURN_HOLD_S: f64 = 0.15;

/// The interaction layers that never show a prompt (the game's .interaction files: "no input" and hint layers; LogicArea
/// only says "within 35 m"). An object with only these on cannot own a prompt.
pub const NO_PROMPT_LAYERS: [&str; 20] = [
    "LogicArea",
    "ForceReveal",
    "ForceShowIcon",
    "QualityRange_Short",
    "QualityRange_Medium",
    "QualityRange_Max",
    "AerialTakedown",
    "LootGenerator",
    "AreaHint",
    "PuppetClose",
    "PuppetFar",
    "puppet_approach",
    "LadderEntrance",
    "Main",
    "availability_layer",
    "hint_layer",
    "indication_layer",
    "basic_lookat_layer",
    "adaptive_lookat_layer",
    "screenspace_lookat_layer",
];

/// A layer that can't show a prompt.
pub fn no_prompt(tag: &str) -> bool {
    NO_PROMPT_LAYERS.contains(&tag)
}

// ---------------------------------------------------------------- objects
/// What the prompt's owner is, for the height above its spot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An arcade (or pachinko) machine.
    Arcade,
    /// A device that is not a door.
    Device,
    /// Anything else: a door, loot, a body.
    Other,
}

/// How far above the interaction spot the prompt's bottom sits (m; below it when negative).
pub fn above_spot(kind: Kind) -> f32 {
    match kind {
        Kind::Arcade => -ARCADE_BELOW_M,
        Kind::Device => ABOVE_DEVICE_M,
        Kind::Other => ABOVE_OTHER_M,
    }
}

/// Which rule gave an object's point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectRule {
    /// Above (or below) the object's interaction spot.
    Spot,
    /// Above the object's origin (no spot).
    Origin,
}

/// Where a device's, door's or other object's prompt has its bottom centre (Z up): the object's origin, its interaction
/// spot if it has one, what it is.
pub fn object_point(origin: [f32; 3], spot: Option<[f32; 3]>, kind: Kind) -> ([f32; 3], ObjectRule) {
    match spot {
        Some(s) => ([s[0], s[1], s[2] + above_spot(kind)], ObjectRule::Spot),
        None => ([origin[0], origin[1], origin[2] + NO_SLOT_LIFT_M], ObjectRule::Origin),
    }
}

// ---------------------------------------------------------------- vehicles
/// A vehicle's spot for the whole vehicle (a car's roof front edge; a bike's only one, above it).
pub const VEHICLE_SPOT: &str = "vehMappin";
/// The seat (or trunk, hood) layers and the UI spot each one's prompt hangs at.
pub const SEAT_SPOTS: [(&str, &str); 6] = [
    ("seat_front_left", "frontLeftMappin"),
    ("seat_front_right", "frontRightMappin"),
    ("seat_back_left", "backLeftMappin"),
    ("seat_back_right", "backRightMappin"),
    ("trunk", "trunkMappin"),
    ("hood", "hoodMappin"),
];

/// The UI spot for the layer that offers the prompt; the whole vehicle's for any other layer.
pub fn seat_spot(tag: &str) -> &'static str {
    SEAT_SPOTS.iter().find(|(t, _)| *t == tag).map_or(VEHICLE_SPOT, |(_, s)| s)
}

/// A door's spot (lowered to the window).
pub fn is_door_spot(spot: &str) -> bool {
    SEAT_SPOTS[..4].iter().any(|(_, s)| *s == spot)
}

/// Which rule gave a vehicle's point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VehicleRule {
    /// At that UI spot.
    Spot(&'static str),
    /// A door's spot, lowered to its window.
    Window(&'static str),
    /// No UI spot: above the origin.
    Origin,
}

/// Where a vehicle's prompt has its bottom centre: a bike's at its one spot, a car's at the spot of the layer that
/// offers it (the whole car's when that one is missing), a door's lowered to its window; no spots: above the origin.
/// `slot` reads a spot of the vehicle's UI slots by name.
pub fn vehicle_point(bike: bool, tag: &str, origin: [f32; 3], slot: impl Fn(&str) -> Option<[f32; 3]>) -> ([f32; 3], VehicleRule) {
    let mut spot = if bike { VEHICLE_SPOT } else { seat_spot(tag) };
    let mut at = slot(spot);
    if at.is_none() && spot != VEHICLE_SPOT {
        spot = VEHICLE_SPOT;
        at = slot(spot);
    }
    match at {
        Some(p) if is_door_spot(spot) => ([p[0], p[1], p[2] - DOOR_SPOT_DROP_M], VehicleRule::Window(spot)),
        Some(p) => (p, VehicleRule::Spot(spot)),
        None => ([origin[0], origin[1], origin[2] + NO_SLOT_LIFT_M], VehicleRule::Origin),
    }
}

// ---------------------------------------------------------------- people
/// A person's head without a head slot: [`HEAD_FALLBACK_M`] above the feet.
pub fn head_fallback(feet: [f32; 3]) -> [f32; 3] {
    [feet[0], feet[1], feet[2] + HEAD_FALLBACK_M]
}

/// The point `part` of the way from the feet (0) to the head (1).
pub fn up_body(feet: [f32; 3], head: [f32; 3], part: f32) -> [f32; 3] {
    [0, 1, 2].map(|i| feet[i] + (head[i] - feet[i]) * part)
}

/// Which part of a person the prompt is beside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyPart {
    Head,
    /// The head out of the view.
    Chest,
    /// The head and the chest out of the view.
    Hips,
}

/// Where a person's prompt goes: beside the head when it is in view, else the chest, else the hips; none of them in
/// view, the head. `project` gives a world point's screen point.
pub fn body_point(feet: [f32; 3], head: [f32; 3], project: impl Fn([f32; 3]) -> [f32; 4]) -> ([f32; 3], BodyPart) {
    if central(project(head)) {
        return (head, BodyPart::Head);
    }
    let chest = up_body(feet, head, CHEST_PART);
    if central(project(chest)) {
        return (chest, BodyPart::Chest);
    }
    let hips = up_body(feet, head, HIPS_PART);
    if central(project(hips)) {
        return (hips, BodyPart::Hips);
    }
    (head, BodyPart::Head)
}

/// The point [`BESIDE_GAP_M`] (at most [`BESIDE_MAX_SLOPE`] of the distance) to the right of `head` as seen from `eye`,
/// level and sideways to the line of sight; None when the eye is (nearly) straight above or below it.
pub fn beside_point(head: [f32; 3], eye: [f32; 3]) -> Option<[f32; 3]> {
    let (dx, dy) = (head[0] - eye[0], head[1] - eye[1]);
    let flat = (dx * dx + dy * dy).sqrt();
    if flat < 0.05 {
        return None;
    }
    let gap = BESIDE_GAP_M.min(BESIDE_MAX_SLOPE * flat);
    Some([head[0] + dy / flat * gap, head[1] - dx / flat * gap, head[2]])
}

/// How much bigger a prompt pinned at `point` and drawn at `depth` is made to keep one size to the eye. A pinned widget
/// is sized for its depth along the view's forward line, but off the view's middle its point is farther away than that,
/// so it shrank as the head turned away from it. At least 1, at most [`STEADY_SIZE_MAX`].
pub fn steady_size(point: [f32; 3], eye: [f32; 3], depth: f32) -> f32 {
    if depth < 0.01 {
        return 1.0;
    }
    let d = [0, 1, 2].map(|i| point[i] - eye[i]);
    ((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() / depth).clamp(1.0, STEADY_SIZE_MAX)
}

// ---------------------------------------------------------------- the view
fn within(p: [f32; 4], limit: f32) -> bool {
    p[3] >= 0.5 && p[0].abs() <= limit && p[1].abs() <= limit
}

/// A screen point (x, y in -1..1 inside the view, w 1 when it can be drawn) in the view.
pub fn central(p: [f32; 4]) -> bool {
    within(p, CENTRAL)
}

/// A screen point near enough the view to keep the prompt at its object.
pub fn near_view(p: [f32; 4]) -> bool {
    within(p, EDGE_KEEP)
}

/// How far a screen point is from the view's middle, for the choice between several owners (far when it can't be
/// drawn).
pub fn off_middle(p: [f32; 4]) -> f32 {
    if p[3] >= 0.5 {
        p[0].abs() + p[1].abs()
    } else {
        999.0
    }
}

/// The screen point the prompt is drawn at: followed up to [`EDGE_INSET`] from the middle, then held there.
pub fn at_edge(p: [f32; 4]) -> [f32; 2] {
    [p[0].clamp(-EDGE_INSET, EDGE_INSET), p[1].clamp(-EDGE_INSET, EDGE_INSET)]
}

/// The point is past the inset: the prompt is held at the edge of the view.
pub fn edged(p: [f32; 4]) -> bool {
    p[0].abs() > EDGE_INSET || p[1].abs() > EDGE_INSET
}

/// Where a screen point (-1..1) falls on a canvas of `size` pixels, from its top-left.
pub fn canvas_point(p: [f32; 2], size: [f32; 2]) -> [f32; 2] {
    [(p[0] + 1.0) * 0.5 * size[0], (p[1] + 1.0) * 0.5 * size[1]]
}

// ---------------------------------------------------------------- panel or world
/// Whether the prompt is at its object or on the panel, with the hold against flicker. A new prompt (a new hub id)
/// goes to its object as soon as it can (the same frame the game shows it); once it has been given back to the panel
/// for being out of view or its owner lost, it comes back only after [`RETURN_HOLD_S`] of being placeable without a
/// break, so a point on the keep limit can't flip it between the panel and the object every frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Switch {
    hub: Option<i32>,
    world: bool,
    /// This prompt has been given back once: the hold applies.
    left: bool,
    /// Placeable without a break since, while on the panel.
    since: Option<f64>,
}

impl Switch {
    /// This frame's answer, true for the world: `hub` is the prompt on offer, `placeable` whether its owner was found
    /// with its point within the keep limit, `now` the time (s).
    pub fn step(&mut self, hub: i32, placeable: bool, now: f64) -> bool {
        if self.hub != Some(hub) {
            *self = Switch { hub: Some(hub), ..Switch::default() };
        }
        if !placeable {
            if self.world {
                self.world = false;
                self.left = true;
            }
            self.since = None;
            return false;
        }
        if self.world {
            return true;
        }
        if !self.left {
            self.world = true;
            return true;
        }
        let since = *self.since.get_or_insert(now);
        if now - since >= RETURN_HOLD_S {
            self.world = true;
            self.since = None;
        }
        self.world
    }

    /// No prompt, or the setting off: the next prompt starts afresh.
    pub fn reset(&mut self) {
        *self = Switch::default();
    }

    /// At its object now.
    pub fn in_world(&self) -> bool {
        self.world
    }
}

// ---------------------------------------------------------------- back home
/// Where a borrowed widget goes back among its home's `children` now: before the sibling that was right after it
/// (`next_now`: where that sibling is now, if it is still there), else right after the one that was right before it
/// (`prev_now`), else at its old place, clamped to what is there.
pub fn return_place(next_now: Option<i32>, prev_now: Option<i32>, old_index: i32, children: i32) -> i32 {
    let children = children.max(0);
    if let Some(n) = next_now {
        return n.clamp(0, children);
    }
    if let Some(p) = prev_now {
        return (p + 1).clamp(0, children);
    }
    old_index.clamp(0, children)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-5)
    }

    #[test]
    fn hint_layers_never_own_a_prompt() {
        assert!(no_prompt("LogicArea"));
        assert!(no_prompt("QualityRange_Max"));
        assert!(no_prompt("screenspace_lookat_layer"));
        // the devices' one prompt layer, a person's talk layer, a seat's: they can
        assert!(!no_prompt("direct"));
        assert!(!no_prompt("GenericTalk"));
        assert!(!no_prompt("seat_front_left"));
        // names are compared exactly
        assert!(!no_prompt("logicarea"));
    }

    #[test]
    fn the_spot_lifts_by_what_the_owner_is() {
        let spot = Some([1.0, 2.0, 1.3]);
        let (p, from) = object_point([1.0, 2.0, 0.0], spot, Kind::Other);
        assert_eq!(from, ObjectRule::Spot);
        assert!(near(p, [1.0, 2.0, 1.45]));
        assert!(near(object_point([1.0, 2.0, 0.0], spot, Kind::Device).0, [1.0, 2.0, 1.65]));
        // arcade machines: below the spot, near their controls
        assert!(near(object_point([1.0, 2.0, 0.0], spot, Kind::Arcade).0, [1.0, 2.0, 1.0]));
        assert_eq!(above_spot(Kind::Arcade), -0.30);
        assert_eq!(above_spot(Kind::Device), 0.35);
        assert_eq!(above_spot(Kind::Other), 0.15);
    }

    #[test]
    fn no_spot_lifts_a_metre_above_the_origin() {
        let (p, from) = object_point([3.0, -1.0, 0.2], None, Kind::Device);
        assert_eq!(from, ObjectRule::Origin);
        assert!(near(p, [3.0, -1.0, 1.2]));
    }

    #[test]
    fn a_car_door_hangs_at_its_window() {
        let spots = |name: &str| match name {
            "frontLeftMappin" => Some([1.0, 0.5, 2.0]),
            "trunkMappin" => Some([0.0, -2.0, 1.2]),
            "vehMappin" => Some([0.0, 1.0, 1.8]),
            _ => None,
        };
        let (p, rule) = vehicle_point(false, "seat_front_left", [0.0; 3], spots);
        assert_eq!(rule, VehicleRule::Window("frontLeftMappin"));
        assert!(near(p, [1.0, 0.5, 1.4]));
        // the trunk is not a door: at its spot as it is
        let (p, rule) = vehicle_point(false, "trunk", [0.0; 3], spots);
        assert_eq!(rule, VehicleRule::Spot("trunkMappin"));
        assert!(near(p, [0.0, -2.0, 1.2]));
        // a seat without its spot: the whole car's
        let (p, rule) = vehicle_point(false, "seat_back_right", [0.0; 3], spots);
        assert_eq!(rule, VehicleRule::Spot("vehMappin"));
        assert!(near(p, [0.0, 1.0, 1.8]));
        // any other layer: the whole car's
        assert_eq!(vehicle_point(false, "direct", [0.0; 3], spots).1, VehicleRule::Spot("vehMappin"));
    }

    #[test]
    fn a_bike_hangs_above_itself_and_no_spots_lift_the_origin() {
        let spots = |name: &str| (name == "vehMappin").then_some([5.0, 5.0, 0.7]);
        let (p, rule) = vehicle_point(true, "seat_front_left", [5.0, 5.0, 0.0], spots);
        assert_eq!(rule, VehicleRule::Spot("vehMappin"));
        assert!(near(p, [5.0, 5.0, 0.7]));
        let (p, rule) = vehicle_point(false, "seat_front_left", [5.0, 5.0, 0.3], |_| None);
        assert_eq!(rule, VehicleRule::Origin);
        assert!(near(p, [5.0, 5.0, 1.3]));
        assert_eq!(seat_spot("hood"), "hoodMappin");
        assert!(is_door_spot("backRightMappin"));
        assert!(!is_door_spot("hoodMappin"));
        assert!(!is_door_spot("vehMappin"));
    }

    #[test]
    fn a_person_by_the_part_in_view() {
        let feet = [0.0, 5.0, 0.0];
        let head = [0.0, 5.0, 1.7];
        // a projection that sees only what is below `top` m
        let seen_below = |top: f32| move |p: [f32; 3]| if p[2] < top { [0.0, 0.2, 0.5, 1.0] } else { [0.0, -1.3, 0.5, 1.0] };
        let (p, part) = body_point(feet, head, seen_below(5.0));
        assert_eq!(part, BodyPart::Head);
        assert!(near(p, head));
        let (p, part) = body_point(feet, head, seen_below(1.5));
        assert_eq!(part, BodyPart::Chest);
        assert!(near(p, [0.0, 5.0, 1.02]));
        let (p, part) = body_point(feet, head, seen_below(0.8));
        assert_eq!(part, BodyPart::Hips);
        assert!(near(p, [0.0, 5.0, 0.51]));
        // nothing in view: the head
        assert_eq!(body_point(feet, head, seen_below(0.1)).1, BodyPart::Head);
        // a point that can't be drawn is never in view
        assert_eq!(body_point(feet, head, |_| [0.0, 0.0, 0.0, 0.0]).1, BodyPart::Head);
        assert!(near(head_fallback([1.0, 2.0, 3.0]), [1.0, 2.0, 4.65]));
    }

    #[test]
    fn beside_the_head_to_the_right_as_seen() {
        // looking along +Y from the origin: right is +X
        let b = beside_point([0.0, 4.0, 1.7], [0.0, 0.0, 1.7]).unwrap();
        assert!(near(b, [0.25, 4.0, 1.7]));
        // looking along +X: right is -Y
        let b = beside_point([4.0, 0.0, 1.0], [0.0, 0.0, 1.7]).unwrap();
        assert!(near(b, [4.0, -0.25, 1.0]));
        // straight above the head: no side
        assert!(beside_point([0.0, 0.0, 0.0], [0.01, 0.0, 2.0]).is_none());
        // someone 0.5 m away: 0.3 of that, not 0.25 m
        assert!(near(beside_point([0.0, 0.5, 1.7], [0.0, 0.0, 1.7]).unwrap(), [0.15, 0.5, 1.7]));
    }

    #[test]
    fn a_prompt_keeps_its_size_wherever_its_spot_is_in_the_view() {
        let eye = [0.0, 0.0, 0.0];
        // straight ahead: as it is
        assert_eq!(steady_size([0.0, 1.0, 0.0], eye, 1.0), 1.0);
        // 1 m away, turned 45 degrees off it: its depth is 0.71 m, so 1.41 times, the size it has straight ahead
        let depth = 0.5f32.sqrt();
        assert!((steady_size([0.0, 1.0, 0.0], eye, depth) * depth - 1.0).abs() < 1e-4);
        // never more than the cap, never smaller, and no depth says nothing
        assert_eq!(steady_size([0.0, 1.0, 0.0], eye, 0.1), STEADY_SIZE_MAX);
        assert_eq!(steady_size([0.0, 1.0, 0.0], eye, 1.2), 1.0);
        assert_eq!(steady_size([0.0, 1.0, 0.0], eye, 0.0), 1.0);
    }

    #[test]
    fn the_edge_rule_keeps_then_holds() {
        let at = |x: f32, y: f32| [x, y, 0.5, 1.0];
        assert!(near_view(at(0.0, 0.0)));
        assert!(near_view(at(-1.05, 0.2)));
        assert!(near_view(at(1.5, -1.5)));
        assert!(!near_view(at(1.51, 0.0)));
        assert!(!near_view([0.0, 0.0, 0.5, 0.0]));
        assert!(central(at(1.0, -1.0)));
        assert!(!central(at(1.01, 0.0)));
        assert_eq!(at_edge(at(0.3, -0.5)), [0.3, -0.5]);
        assert_eq!(at_edge(at(1.2, -1.4)), [0.8, -0.8]);
        assert!(!edged(at(0.8, -0.8)));
        assert!(edged(at(0.81, 0.0)));
        // several owners: the nearest the middle; one that can't be drawn is last
        assert!(off_middle(at(0.1, -0.1)) < off_middle(at(0.3, 0.0)));
        assert_eq!(off_middle([0.0, 0.0, 0.0, 0.0]), 999.0);
    }

    #[test]
    fn canvas_point_maps_the_view_onto_the_canvas() {
        assert_eq!(canvas_point([-1.0, -1.0], [3840.0, 2160.0]), [0.0, 0.0]);
        assert_eq!(canvas_point([0.0, 0.0], [3840.0, 2160.0]), [1920.0, 1080.0]);
        assert_eq!(canvas_point(at_edge([1.4, 0.5, 0.0, 1.0]), [3000.0, 2000.0]), [2700.0, 1500.0]);
    }

    #[test]
    fn a_new_prompt_goes_to_its_object_at_once() {
        let mut s = Switch::default();
        // not placeable yet (the owner's message not here): the panel; then at once
        assert!(!s.step(7, false, 0.0));
        assert!(s.step(7, true, 0.02));
        assert!(s.in_world());
        // stays while placeable
        assert!(s.step(7, true, 5.0));
    }

    #[test]
    fn given_back_it_returns_only_after_the_hold() {
        let mut s = Switch::default();
        assert!(s.step(7, true, 0.0));
        // out of the keep limit: the panel at once
        assert!(!s.step(7, false, 1.0));
        // back in: held on the panel for the hold
        assert!(!s.step(7, true, 1.01));
        assert!(!s.step(7, true, 1.15));
        assert!(s.step(7, true, 1.17));
        // a break in the hold starts it again
        assert!(!s.step(7, false, 2.0));
        assert!(!s.step(7, true, 2.05));
        assert!(!s.step(7, false, 2.10));
        assert!(!s.step(7, true, 2.15));
        assert!(!s.step(7, true, 2.25));
        assert!(s.step(7, true, 2.31));
    }

    #[test]
    fn a_point_on_the_limit_flips_no_faster_than_the_hold() {
        let mut s = Switch::default();
        let mut flips = 0;
        let mut last = s.step(3, true, 0.0);
        // in and out every frame (90 Hz) for a second
        for frame in 1..90 {
            let now = f64::from(frame) / 90.0;
            let w = s.step(3, frame % 2 == 0, now);
            if w != last {
                flips += 1;
            }
            last = w;
        }
        // once out, never back: no frame-by-frame flicker
        assert_eq!(flips, 1);
        assert!(!last);
    }

    #[test]
    fn a_new_hub_or_a_reset_starts_afresh() {
        let mut s = Switch::default();
        assert!(s.step(1, true, 0.0));
        assert!(!s.step(1, false, 0.1));
        // another prompt: no hold
        assert!(s.step(2, true, 0.11));
        assert!(!s.step(2, false, 0.2));
        s.reset();
        assert!(!s.in_world());
        assert!(s.step(2, true, 0.21));
    }

    #[test]
    fn back_home_beside_its_neighbour() {
        // [prompt, looting, X]: taken with "looting" after it; looting still there at 0 of [looting, X]
        assert_eq!(return_place(Some(0), None, 0, 2), 0);
        // looting out too ([X]): no next, no previous: its old place
        assert_eq!(return_place(None, None, 0, 1), 0);
        // [A, prompt, B]: B gone, A now at 0: right after A
        assert_eq!(return_place(None, Some(0), 1, 1), 1);
        // [looting, prompt, X], looting taken meanwhile: before X, now at 0
        assert_eq!(return_place(Some(0), Some(5), 1, 1), 0);
        // nothing known and a home that lost children: clamped
        assert_eq!(return_place(None, None, 7, 3), 3);
        assert_eq!(return_place(None, None, -1, 3), 0);
        assert_eq!(return_place(Some(9), None, 0, 2), 2);
    }
}
