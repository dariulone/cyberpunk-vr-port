//! The loot box at the loot (cvr-ffi mechanics/loot_box.rs, xr_loot_box): the arithmetic of where the game's loot box
//! hangs above the loot and when it goes back to the interaction panel, kept here so it is tested with a plain
//! `cargo test`. The numbers were tuned in the headset with a redscript mod that did the same:
//!
//! - THE POINT, where the bottom centre of the row (the list, then the item card) is pinned: an item within 0.35 m of
//!   either palm is in the hand (Reach pulled it there) and its box hangs 0.15 m above the item itself; otherwise above
//!   the object's own interaction spot (its `UI_Interaction` UI slot) by 0.15 m, 0.35 m for a device other than a door
//!   (a radio's or a computer's own markings sat right under it), and 0.30 m BELOW it for an arcade machine (its spot is
//!   at the screen, the controls are lower); an object with no such slot (a dropped item) gets 0.4 m above its origin.
//! - THE EDGE RULE: a point in view or up to 1.5 of the view's half-size out keeps the box in the world, drawn at most
//!   0.8 from the view's middle (so it stays readable at the edge, at the loot's distance, on the loot's side); further
//!   out it goes back to the panel.
//! - THE ORDER BACK HOME: the list and the card can come from one parent, so each one's place among its home's
//!   children is counted as if neither were out, and put back with the other's absence counted again.

/// An item this close to a palm (m) is in the hand.
pub const HELD_WITHIN_M: f32 = 0.35;
/// A held item's box hangs this far above the item (m).
pub const HELD_LIFT_M: f32 = 0.15;
/// An object without an interaction spot: this far above its origin (m).
pub const NO_SLOT_LIFT_M: f32 = 0.4;
/// Above the spot of a device that is not a door (m).
pub const ABOVE_DEVICE_M: f32 = 0.35;
/// Above the spot of anything else: doors, loot cases, bodies (m).
pub const ABOVE_OTHER_M: f32 = 0.15;
/// Below the spot of an arcade machine (m): the spot is at its screen, about 1.3 m up; its controls are near 1 m.
pub const ARCADE_BELOW_M: f32 = 0.30;
/// A screen point within this much of the view's half-size keeps the box in the world.
pub const EDGE_KEEP: f32 = 1.5;
/// The box is drawn at most this far from the view's middle (a screen point's -1..1).
pub const EDGE_INSET: f32 = 0.8;
/// The row's size against the panel's drawing of it (the hub draws on a larger canvas than ours).
pub const SCALE: f32 = 0.45;
/// Between the list and the card (the hub's pixels, before [`SCALE`]).
pub const GAP_PX: f32 = 40.0;
/// The longest the two widgets are kept see-through while the owner is not found yet (s).
pub const VEIL_MAX_S: f64 = 0.25;

/// What the loot's owner is, for the height above its spot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An arcade (or pachinko) machine.
    Arcade,
    /// A device that is not a door.
    Device,
    /// Anything else: a door, a loot case, a body, an item.
    Other,
}

/// How far above the interaction spot the row's bottom sits (m; below it when negative).
pub fn above_spot(kind: Kind) -> f32 {
    match kind {
        Kind::Arcade => -ARCADE_BELOW_M,
        Kind::Device => ABOVE_DEVICE_M,
        Kind::Other => ABOVE_OTHER_M,
    }
}

/// Which rule gave the point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// Above the item in a hand.
    Held,
    /// Above (or below) the object's interaction spot.
    Spot,
    /// Above the object's origin (no spot).
    Origin,
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// `at` is within [`HELD_WITHIN_M`] of a known palm.
pub fn near_palm(at: [f32; 3], palms: &[Option<[f32; 3]>; 2]) -> bool {
    palms.iter().flatten().any(|&p| distance(at, p) <= HELD_WITHIN_M)
}

/// Where the row's bottom centre is pinned (Z up, as the game's world), and which rule gave it: the owner's origin,
/// its interaction spot if it has one, what it is, and the palms.
pub fn point(origin: [f32; 3], spot: Option<[f32; 3]>, kind: Kind, palms: &[Option<[f32; 3]>; 2]) -> ([f32; 3], Rule) {
    if near_palm(origin, palms) {
        return ([origin[0], origin[1], origin[2] + HELD_LIFT_M], Rule::Held);
    }
    if let Some(s) = spot {
        return ([s[0], s[1], s[2] + above_spot(kind)], Rule::Spot);
    }
    ([origin[0], origin[1], origin[2] + NO_SLOT_LIFT_M], Rule::Origin)
}

/// A screen point (x, y in -1..1 inside the view, w 1 when it can be drawn) near enough the view to keep the box.
pub fn near_view(p: [f32; 4]) -> bool {
    p[3] >= 0.5 && p[0].abs() <= EDGE_KEEP && p[1].abs() <= EDGE_KEEP
}

/// The screen point the box is drawn at: followed up to [`EDGE_INSET`] from the middle, then held there.
pub fn at_edge(p: [f32; 4]) -> [f32; 2] {
    [p[0].clamp(-EDGE_INSET, EDGE_INSET), p[1].clamp(-EDGE_INSET, EDGE_INSET)]
}

/// The point is past the inset: the box is held at the edge of the view.
pub fn edged(p: [f32; 4]) -> bool {
    p[0].abs() > EDGE_INSET || p[1].abs() > EDGE_INSET
}

/// Where a screen point (-1..1) falls on a canvas of `size` pixels, from its top-left.
pub fn canvas_point(p: [f32; 2], size: [f32; 2]) -> [f32; 2] {
    [(p[0] + 1.0) * 0.5 * size[0], (p[1] + 1.0) * 0.5 * size[1]]
}

/// A widget's place among all its home's children, as if none of ours were out: `now` is its place among what is
/// there, `others_out` the full places of our other widgets out of the same home.
pub fn place_among_all(now: i32, others_out: &[i32]) -> i32 {
    let mut out = others_out.to_vec();
    out.sort_unstable();
    let mut place = now;
    for o in out {
        if o <= place {
            place += 1;
        }
    }
    place
}

/// Where a widget with the full place `index` goes back among the `children` its home has now, with our other widgets
/// still out of it at `others_out`.
pub fn place_on_return(index: i32, others_out: &[i32], children: i32) -> i32 {
    let before = others_out.iter().filter(|&&o| o < index).count() as i32;
    (index - before).clamp(0, children.max(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-5)
    }

    #[test]
    fn held_items_hang_above_themselves() {
        let palms = [Some([0.2, 0.4, 1.0]), None];
        let (p, from) = point([0.25, 0.45, 1.05], Some([9.0, 9.0, 9.0]), Kind::Device, &palms);
        assert_eq!(from, Rule::Held);
        assert!(near(p, [0.25, 0.45, 1.2]));
        // either palm counts, up to the limit
        assert!(near_palm([0.0, 0.0, 1.34], &[None, Some([0.0, 0.0, 1.0])]));
        assert!(!near_palm([0.0, 0.0, 1.36], &[None, Some([0.0, 0.0, 1.0])]));
        // no palm known: never held
        assert!(!near_palm([0.0, 0.0, 0.0], &[None, None]));
    }

    #[test]
    fn the_spot_lifts_by_what_the_owner_is() {
        let none = [None, None];
        let spot = Some([1.0, 2.0, 1.3]);
        let (p, from) = point([1.0, 2.0, 0.0], spot, Kind::Other, &none);
        assert_eq!(from, Rule::Spot);
        assert!(near(p, [1.0, 2.0, 1.45]));
        assert!(near(point([1.0, 2.0, 0.0], spot, Kind::Device, &none).0, [1.0, 2.0, 1.65]));
        // arcade machines: below the spot, near their controls
        assert!(near(point([1.0, 2.0, 0.0], spot, Kind::Arcade, &none).0, [1.0, 2.0, 1.0]));
        assert_eq!(above_spot(Kind::Arcade), -0.30);
        assert_eq!(above_spot(Kind::Device), 0.35);
        assert_eq!(above_spot(Kind::Other), 0.15);
    }

    #[test]
    fn no_spot_lifts_above_the_origin() {
        let (p, from) = point([3.0, -1.0, 0.2], None, Kind::Other, &[Some([10.0, 10.0, 1.0]), None]);
        assert_eq!(from, Rule::Origin);
        assert!(near(p, [3.0, -1.0, 0.6]));
    }

    #[test]
    fn near_view_keeps_just_past_the_edge() {
        let at = |x: f32, y: f32| [x, y, 0.5, 1.0];
        assert!(near_view(at(0.0, 0.0)));
        assert!(near_view(at(-1.05, 0.2)));
        assert!(near_view(at(1.5, -1.5)));
        assert!(!near_view(at(1.51, 0.0)));
        assert!(!near_view(at(0.0, -1.6)));
        // a point that can't be drawn (behind the eye) is never near
        assert!(!near_view([0.0, 0.0, 0.5, 0.0]));
    }

    #[test]
    fn at_edge_follows_then_holds() {
        assert_eq!(at_edge([0.3, -0.5, 0.0, 1.0]), [0.3, -0.5]);
        assert_eq!(at_edge([1.2, -1.4, 0.0, 1.0]), [0.8, -0.8]);
        assert_eq!(at_edge([-0.8, 0.8, 0.0, 1.0]), [-0.8, 0.8]);
        assert!(!edged([0.8, -0.8, 0.0, 1.0]));
        assert!(edged([0.81, 0.0, 0.0, 1.0]));
        assert!(edged([0.0, -1.2, 0.0, 1.0]));
    }

    #[test]
    fn canvas_point_maps_the_view_onto_the_canvas() {
        assert_eq!(canvas_point([-1.0, -1.0], [3840.0, 2160.0]), [0.0, 0.0]);
        assert_eq!(canvas_point([0.0, 0.0], [3840.0, 2160.0]), [1920.0, 1080.0]);
        assert_eq!(canvas_point(at_edge([1.4, 0.5, 0.0, 1.0]), [3000.0, 2000.0]), [2700.0, 1500.0]);
    }

    #[test]
    fn two_widgets_from_one_home_go_back_in_order() {
        // home: [a, LIST, b, CARD, c] -- the list at 1, the card at 3
        // the list taken first: it is at 1 now, nothing of ours out
        let list = place_among_all(1, &[]);
        assert_eq!(list, 1);
        // then the card: [a, b, CARD, c] has it at 2; the list out at 1 sits before it
        let card = place_among_all(2, &[list]);
        assert_eq!(card, 3);
        // back, the list first: the card still out at 3 is after it, so it goes to 1 of [a, b, c]
        assert_eq!(place_on_return(list, &[card], 3), 1);
        // then the card: nothing of ours out, 3 of [a, LIST, b, c]
        assert_eq!(place_on_return(card, &[], 4), 3);
        // the other order back: the card first, with the list still out before it, goes to 2 of [a, b, c]
        assert_eq!(place_on_return(card, &[list], 3), 2);
        assert_eq!(place_on_return(list, &[], 4), 1);
    }

    #[test]
    fn places_count_every_other_widget_out_in_front() {
        // two of ours out at 0 and 1; a widget now at 0 was really at 2
        assert_eq!(place_among_all(0, &[1, 0]), 2);
        // one out after it: no change
        assert_eq!(place_among_all(2, &[5]), 2);
        // a home that lost children meanwhile: clamped to what is there
        assert_eq!(place_on_return(7, &[], 3), 3);
        assert_eq!(place_on_return(0, &[0], 0), 0);
    }
}
