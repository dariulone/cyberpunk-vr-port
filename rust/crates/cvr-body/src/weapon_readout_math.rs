//! The weapon readout at the gun (cvr-ffi mechanics/weapon_readout.rs, xr_weapon_readout): the arithmetic of where
//! the game's weapon readout hangs beside the gun in hand and how its ammo count blinks, kept here so it is tested
//! with a plain `cargo test`. The numbers are the vr-world-ui mod's (Guns.reds and its settings' defaults), tuned in
//! the headset: halfway from the grip to the muzzle, 12 cm out to the side of the holding hand along the view's level
//! right, at the gun's height, drawn at 0.45 of its HUD size; shown again inside 1.1 of the view's half-size and hidden
//! past 1.2, so a gun at the edge of the view does not flicker; the out-of-ammo blink fades the count to 0.2 and back
//! over 0.45 s each way.

/// How far along the line from the grip (0) to the muzzle (1) the readout hangs.
pub const ALONG: f32 = 0.5;
/// The gap out to the side of the holding hand (m).
pub const GAP_M: f32 = 0.12;
/// Up from the gun's line (m).
pub const HEIGHT_M: f32 = 0.0;
/// The readout's size against the game's HUD drawing of it.
pub const SCALE: f32 = 0.45;
/// A hidden readout shows again inside this much of the view's half-size (a screen point's -1..1).
pub const SHOW_WITHIN: f32 = 1.1;
/// A shown readout hides past this much of the view's half-size.
pub const HIDE_BEYOND: f32 = 1.2;
/// One way of the out-of-ammo blink (s): full to faint, then back in as long.
pub const BLINK_SECONDS: f64 = 0.45;
/// The blink's faintest opacity.
pub const BLINK_LOW: f32 = 0.2;
/// The gun counts as in a hand within this of a palm (m): the grip measured 7 cm from the palm in the mod's runs.
pub const IN_HAND_WITHIN: f32 = 0.3;

/// The point `t` of the way from `grip` to `muzzle`.
pub fn blend(grip: [f32; 3], muzzle: [f32; 3], t: f32) -> [f32; 3] {
    [grip[0] + (muzzle[0] - grip[0]) * t, grip[1] + (muzzle[1] - grip[1]) * t, grip[2] + (muzzle[2] - grip[2]) * t]
}

/// `base` moved `gap` m along the view's level right (`side` +1) or left (-1) of the line from the eye to it, and up by
/// `up` (Z up, as the game's world). The view, not the gun, gives right and left: rolling the gun doesn't swing the
/// readout round it. With no eye known, or the eye straight above or below `base` (under 5 cm apart on the level),
/// only lifted.
pub fn beside(base: [f32; 3], eye: Option<[f32; 3]>, side: f32, gap: f32, up: f32) -> [f32; 3] {
    let Some(eye) = eye else { return [base[0], base[1], base[2] + up] };
    let (dx, dy) = (base[0] - eye[0], base[1] - eye[1]);
    let flat = (dx * dx + dy * dy).sqrt();
    if flat < 0.05 {
        return [base[0], base[1], base[2] + up];
    }
    let m = gap * side;
    [base[0] + dy / flat * m, base[1] - dx / flat * m, base[2] + up]
}

/// The side the readout hangs on, seen from the eye: the outside of the holding hand (+1 right of a right-hand gun,
/// -1 left of a left-hand one).
pub fn outside(left_hand: bool) -> f32 {
    if left_hand {
        -1.0
    } else {
        1.0
    }
}

/// `xr_weapon_readout`: 0 the game's HUD, 1 outside the holding hand (default), 2 inside it. Anything else reads as 1.
pub const ON_THE_HUD: i32 = 0;
pub const INSIDE: i32 = 2;

/// The side for the setting `mode` (1 or 2) and the holding hand: outside, or its mirror inside.
pub fn side(mode: i32, left_hand: bool) -> f32 {
    if mode == INSIDE {
        -outside(left_hand)
    } else {
        outside(left_hand)
    }
}

/// The readout's anchor point across: the edge toward the gun is the pinned point, so it grows away from the gun.
pub fn edge(side: f32) -> f32 {
    if side > 0.0 {
        0.0
    } else {
        1.0
    }
}

/// The out-of-ammo blink's opacity `t` s after it started: 1.0 down to [`BLINK_LOW`] over [`BLINK_SECONDS`], then back
/// up as long, again and again (the game's own ping-pong transparency animation, kept here as a number per frame).
pub fn blink_opacity(t: f64) -> f32 {
    if !t.is_finite() || t <= 0.0 {
        return 1.0;
    }
    let phase = t % (2.0 * BLINK_SECONDS);
    let k = if phase < BLINK_SECONDS { phase / BLINK_SECONDS } else { 2.0 - phase / BLINK_SECONDS };
    1.0 - (1.0 - BLINK_LOW) * k as f32
}

/// A screen point (x, y in -1..1, w 1 when valid) is in view: inside [`SHOW_WITHIN`] while the readout is hidden,
/// inside [`HIDE_BEYOND`] while it shows.
pub fn in_view(p: [f32; 4], hidden: bool) -> bool {
    let limit = if hidden { SHOW_WITHIN } else { HIDE_BEYOND };
    p[3] >= 0.5 && p[0].abs() <= limit && p[1].abs() <= limit
}

/// Where a screen point (-1..1) falls on a canvas of `size` pixels, from its top-left.
pub fn canvas_point(p: [f32; 4], size: [f32; 2]) -> [f32; 2] {
    [(p[0] + 1.0) * 0.5 * size[0], (p[1] + 1.0) * 0.5 * size[1]]
}

/// The gun at `at` is in a hand: within [`IN_HAND_WITHIN`] of a known palm; with no palm known, anywhere but near the
/// world's origin (the first frame after a draw reports the gun at (0, 0, 0)).
pub fn in_hand(at: [f32; 3], palms: &[Option<[f32; 3]>; 2]) -> bool {
    let d = |p: [f32; 3]| ((at[0] - p[0]).powi(2) + (at[1] - p[1]).powi(2) + (at[2] - p[2]).powi(2)).sqrt();
    if palms.iter().all(Option::is_none) {
        return (at[0] * at[0] + at[1] * at[1] + at[2] * at[2]).sqrt() > 1.0;
    }
    palms.iter().flatten().any(|&p| d(p) <= IN_HAND_WITHIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-5)
    }

    #[test]
    fn blend_runs_from_the_grip_to_the_muzzle() {
        let (g, m) = ([1.0, 2.0, 3.0], [3.0, 2.0, -1.0]);
        assert!(near(blend(g, m, 0.0), g));
        assert!(near(blend(g, m, 1.0), m));
        assert!(near(blend(g, m, ALONG), [2.0, 2.0, 1.0]));
    }

    #[test]
    fn beside_goes_to_the_views_level_right_or_left() {
        // looking along +Y from the origin: the view's right is +X
        let eye = Some([0.0, 0.0, 1.7]);
        let base = [0.0, 0.5, 1.2];
        assert!(near(beside(base, eye, 1.0, GAP_M, 0.0), [0.12, 0.5, 1.2]));
        assert!(near(beside(base, eye, -1.0, GAP_M, 0.0), [-0.12, 0.5, 1.2]));
        // looking along +X: the view's right is -Y
        assert!(near(beside([2.0, 0.0, 1.0], Some([0.0, 0.0, 1.7]), 1.0, 0.1, 0.0), [2.0, -0.1, 1.0]));
        // the height goes straight up, whatever the eye's height
        assert!(near(beside(base, eye, 1.0, GAP_M, 0.05), [0.12, 0.5, 1.25]));
        // the gap is level: a gun far below the eye still moves only sideways
        let p = beside([0.0, 1.0, -5.0], eye, 1.0, 0.2, 0.0);
        assert!(near(p, [0.2, 1.0, -5.0]));
    }

    #[test]
    fn beside_with_no_eye_or_straight_below_only_lifts() {
        assert!(near(beside([1.0, 2.0, 3.0], None, 1.0, GAP_M, 0.1), [1.0, 2.0, 3.1]));
        assert!(near(beside([1.0, 2.0, 0.0], Some([1.01, 2.0, 1.7]), 1.0, GAP_M, 0.0), [1.0, 2.0, 0.0]));
    }

    #[test]
    fn outside_and_edge_follow_the_hand() {
        assert_eq!(outside(false), 1.0);
        assert_eq!(outside(true), -1.0);
        assert_eq!(edge(outside(false)), 0.0);
        assert_eq!(edge(outside(true)), 1.0);
        // the setting: 1 outside, 2 inside (the mirror), anything else as outside
        assert_eq!(side(1, false), 1.0);
        assert_eq!(side(1, true), -1.0);
        assert_eq!(side(INSIDE, false), -1.0);
        assert_eq!(side(INSIDE, true), 1.0);
        assert_eq!(side(7, false), 1.0);
    }

    #[test]
    fn blink_ping_pongs_between_full_and_faint() {
        assert_eq!(blink_opacity(0.0), 1.0);
        assert_eq!(blink_opacity(-1.0), 1.0);
        assert_eq!(blink_opacity(f64::NAN), 1.0);
        assert!((blink_opacity(BLINK_SECONDS) - BLINK_LOW).abs() < 1e-5);
        assert!((blink_opacity(BLINK_SECONDS / 2.0) - 0.6).abs() < 1e-5);
        assert!((blink_opacity(BLINK_SECONDS * 1.5) - 0.6).abs() < 1e-5);
        assert!((blink_opacity(BLINK_SECONDS * 2.0) - 1.0).abs() < 1e-5);
        assert!((blink_opacity(BLINK_SECONDS * 3.0) - BLINK_LOW).abs() < 1e-5);
        for i in 0..200 {
            let o = blink_opacity(f64::from(i) * 0.013);
            assert!((BLINK_LOW - 1e-5..=1.0 + 1e-5).contains(&o));
        }
    }

    #[test]
    fn view_hysteresis_has_a_gap() {
        let at = |x: f32| [x, 0.0, 0.5, 1.0];
        // inside both limits: shown either way
        assert!(in_view(at(1.0), true) && in_view(at(1.0), false));
        // between 1.1 and 1.2: stays as it is
        assert!(!in_view(at(1.15), true));
        assert!(in_view(at(-1.15), false));
        // past 1.2: hidden either way
        assert!(!in_view(at(1.25), true) && !in_view(at(1.25), false));
        // the vertical counts too, and no projection is never in view
        assert!(!in_view([0.0, -1.3, 0.5, 1.0], false));
        assert!(!in_view([0.0, 0.0, 0.0, 0.0], false));
    }

    #[test]
    fn canvas_point_maps_the_view_onto_the_canvas() {
        assert_eq!(canvas_point([-1.0, -1.0, 0.0, 1.0], [3840.0, 2160.0]), [0.0, 0.0]);
        assert_eq!(canvas_point([0.0, 0.0, 0.0, 1.0], [3840.0, 2160.0]), [1920.0, 1080.0]);
        assert_eq!(canvas_point([1.0, 0.5, 0.0, 1.0], [3840.0, 2160.0]), [3840.0, 1620.0]);
    }

    #[test]
    fn in_hand_needs_a_palm_near_or_a_place_away_from_the_origin() {
        let palms = [Some([0.3, 0.4, 1.1]), Some([-0.3, 0.4, 1.1])];
        assert!(in_hand([0.32, 0.45, 1.05], &palms));
        assert!(!in_hand([0.0, 0.0, 0.0], &palms));
        assert!(!in_hand([0.0, 1.5, 1.1], &palms));
        assert!(in_hand([-0.3, 0.6, 1.1], &[None, Some([-0.3, 0.4, 1.1])]));
        assert!(!in_hand([0.0, 0.0, 0.0], &[None, None]));
        assert!(in_hand([10.0, 5.0, 1.0], &[None, None]));
    }
}
