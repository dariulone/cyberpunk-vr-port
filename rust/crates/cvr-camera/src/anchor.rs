//! Where the view goes (formerly include/Camera/AnchorTranslation.hpp): the tracked residual and the calibration
//! composed in their own axes, and THE BODY'S NECK GOES WHERE THE PLAYER'S NECK IS -- a physical turn turns the head
//! about the neck, a stick turn turns the world about the eyes, so the body's neck is put at the player's neck (the
//! calibrated eye less the lever along the tracking forward) and the body turns about its own neck. The live and
//! simulator measurements behind it are at the C++ original's lines.
use cvr_body::cmath::{cos, sin, sqrt};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AnchorVector {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

pub const fn av(x: f32, y: f32, z: f32) -> AnchorVector {
    AnchorVector { x, y, z }
}

/// How far forward of the game's seat camera the view sits in a car (metres), under the user's car offsets.
pub const CAR_CAMERA_AHEAD: f32 = 0.10;

/// The seated view's offset: the user's (the car's or the bike's trio) and, in a car, CAR_CAMERA_AHEAD; none in a
/// passenger's window combat, where the game's own lean-out camera rules.
pub fn active_vehicle_camera_offset(configured: AnchorVector, passenger_combat: bool, bike: bool) -> AnchorVector {
    if passenger_combat {
        AnchorVector::default()
    } else if bike {
        configured
    } else {
        av(configured.x, configured.y + CAR_CAMERA_AHEAD, configured.z)
    }
}

/// How far ahead of the neutral neck the on-foot camera sits (metres): a man's body, a woman's.
pub const NECK_CAMERA_AHEAD_MALE: f32 = 0.12;
pub const NECK_CAMERA_AHEAD_FEMALE: f32 = 0.10;

/// The camera's mount on the neck (formerly include/Camera/NeckCameraMount.hpp): neutral rig geometry only -- no
/// animated feet, current head rotation, previous bake or rendered-camera feedback enters it.
pub fn neck_camera_offset(neutral_neck: AnchorVector, eye_height: f32, reference_camera: AnchorVector, female: bool) -> AnchorVector {
    av(
        neutral_neck.x - reference_camera.x,
        neutral_neck.y + (if female { NECK_CAMERA_AHEAD_FEMALE } else { NECK_CAMERA_AHEAD_MALE }) - reference_camera.y,
        eye_height + 0.10 - reference_camera.z,
    )
}
pub fn neck_camera_eye_offset(neutral_neck: AnchorVector, neutral_eyes: AnchorVector, female: bool) -> AnchorVector {
    neck_camera_offset(neutral_neck, neutral_eyes.z, neutral_eyes, female)
}

pub fn rotate_anchor_yaw(v: AnchorVector, yaw: f32) -> AnchorVector {
    let (c, s) = (cos(yaw), sin(yaw));
    av(c * v.x - s * v.y, s * v.x + c * v.y, v.z)
}

/// head_residual and tracking_offset in the recenter axes; model_offset in model axes.
pub fn compose_anchor_translation(head_residual: AnchorVector, tracking_offset: AnchorVector, model_offset: AnchorVector,
    tracking_yaw: f32, model_yaw: f32) -> AnchorVector {
    let room = rotate_anchor_yaw(
        av(head_residual.x + tracking_offset.x, head_residual.y + tracking_offset.y, head_residual.z + tracking_offset.z),
        tracking_yaw,
    );
    let body = rotate_anchor_yaw(model_offset, model_yaw);
    av(room.x + body.x, room.y + body.y, room.z + body.z)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchorRecipe {
    pub tracking_offset: AnchorVector,
    pub model_offset: AnchorVector,
    pub scale: f32,
    pub tracking_yaw: f32,
    pub model_yaw: f32,
    pub centre_yaw: f32,
    /// On foot the HMD owns the optical centre; body yaw places the avatar about that point.
    pub body_orbit: bool,
}

impl Default for AnchorRecipe {
    fn default() -> Self {
        AnchorRecipe {
            tracking_offset: AnchorVector::default(),
            model_offset: AnchorVector::default(),
            scale: 1.0,
            tracking_yaw: 0.0,
            model_yaw: 0.0,
            centre_yaw: 0.0,
            body_orbit: false,
        }
    }
}

pub fn compose_view_translation(residual: AnchorVector, recipe: &AnchorRecipe, tracking_yaw: f32, body_yaw: f32) -> AnchorVector {
    compose_anchor_translation(
        residual,
        recipe.tracking_offset,
        recipe.model_offset,
        tracking_yaw,
        if recipe.body_orbit { recipe.centre_yaw } else { body_yaw },
    )
}

pub const ORBIT_EYE_AHEAD_OF_NECK: f32 = 0.09;
/// Sanity bound on the roomscale rest-neck offset (`previous - consumed - pending`).
/// `PatchCamera` / `build_hand_view_frame` renders using the unclamped `eye - consumed` residual; shifting > 15 cm
/// while roomscale is suspended (vehicle, dialogue, cutscene, menu, ladder, or wall-bump suspend) shifts `rest_neck`
/// by that exact amount. Keeping a generous 1.50 m ceiling (instead of 0.15 m) guards against corrupt multi-metre
/// values while keeping the orbited body locked to the rendered camera with 0 mm drift and 0 leaked `lean_xy`.
pub const ORBIT_REST_NECK_REACH: f32 = 1.50;

pub fn body_orbit_scale(recipe: &AnchorRecipe) -> f32 {
    if recipe.scale.is_finite() && recipe.scale > 0.0 {
        recipe.scale
    } else {
        1.0
    }
}

/// The eye's lever over the neck in model axes (straight ahead), scaled.
pub fn body_orbit_lever(recipe: &AnchorRecipe) -> AnchorVector {
    av(0.0, ORBIT_EYE_AHEAD_OF_NECK * body_orbit_scale(recipe), 0.0)
}

/// THE PLAYER'S NECK, NOT AN ASSUMED ONE: the rest neck from the roomscale ledger, clamped to ORBIT_REST_NECK_REACH.
pub fn body_orbit_neck_lever(recipe: &AnchorRecipe, rest_neck: Option<&AnchorVector>) -> AnchorVector {
    let lever = body_orbit_lever(recipe);
    let Some(rest) = rest_neck else { return lever };
    if !rest.x.is_finite() || !rest.y.is_finite() {
        return lever;
    }
    let mut dx = rest.x;
    let mut dy = rest.y + ORBIT_EYE_AHEAD_OF_NECK;
    let off = sqrt(dx * dx + dy * dy);
    if off > ORBIT_REST_NECK_REACH {
        dx *= ORBIT_REST_NECK_REACH / off;
        dy *= ORBIT_REST_NECK_REACH / off;
    }
    let scale = body_orbit_scale(recipe);
    av(-dx * scale, (ORBIT_EYE_AHEAD_OF_NECK - dy) * scale, 0.0)
}

/// The body's neck in the model, as calibrated: the point a physical turn keeps in place.
pub fn body_orbit_pivot(recipe: &AnchorRecipe) -> AnchorVector {
    let lever = body_orbit_lever(recipe);
    av(recipe.model_offset.x - lever.x, recipe.model_offset.y - lever.y, 0.0)
}

pub fn body_orbit_model(recipe: &AnchorRecipe, body_yaw: f32, tracking_yaw: f32, rest_neck: Option<&AnchorVector>) -> AnchorVector {
    if !recipe.body_orbit {
        return AnchorVector::default();
    }
    let tracking_yaw = if tracking_yaw.is_finite() { tracking_yaw } else { recipe.centre_yaw };
    let lever = body_orbit_neck_lever(recipe, rest_neck);
    let eye = rotate_anchor_yaw(recipe.model_offset, recipe.centre_yaw - body_yaw);
    let behind = rotate_anchor_yaw(lever, tracking_yaw - body_yaw);
    let pivot = body_orbit_pivot(recipe);
    av(eye.x - behind.x - pivot.x, eye.y - behind.y - pivot.y, 0.0)
}

/// Model-space XY standing-eye residual already absorbed by `body_orbit_model`
/// (`lever_0 - rotate(lever, tracking_yaw - body_yaw)`): turning physically in roomscale moves the
/// standing eye's tracking residual around the neck pivot, which `body_orbit_model` already accounts
/// for. Subtracting this from `native_head_delta_model` isolates the head's true displacement relative
/// to the orbited body (strictly zero when standing upright at any roomscale yaw 0°..360°).
pub fn body_orbit_head_delta(recipe: &AnchorRecipe, body_yaw: f32, tracking_yaw: f32, rest_neck: Option<&AnchorVector>) -> AnchorVector {
    if !recipe.body_orbit {
        return AnchorVector::default();
    }
    let tracking_yaw = if tracking_yaw.is_finite() { tracking_yaw } else { recipe.centre_yaw };
    let lever = body_orbit_neck_lever(recipe, rest_neck);
    let lever_0 = body_orbit_lever(recipe);
    let behind = rotate_anchor_yaw(lever, tracking_yaw - body_yaw);
    av(lever_0.x - behind.x, lever_0.y - behind.y, 0.0)
}

pub fn make_anchor_recipe(manual: AnchorVector, vehicle: AnchorVector, baked: AnchorVector, in_vehicle: bool, scale: f32,
    tracking_yaw: f32, model_yaw: f32) -> AnchorRecipe {
    let mut r = AnchorRecipe { scale, tracking_yaw, model_yaw, centre_yaw: model_yaw, model_offset: baked, ..AnchorRecipe::default() };
    if in_vehicle {
        // Seat adjustments keep the vehicle view basis.
        r.tracking_offset = av(manual.x + vehicle.x, manual.y + vehicle.y, manual.z + vehicle.z);
    } else {
        r.model_offset = av(baked.x + manual.x, baked.y + manual.y, baked.z + manual.z);
    }
    r
}

/// The observation already contains the active bake: keep it, add the measured difference.
pub fn absolute_horizontal_camera_bake(active: AnchorVector, body_target: AnchorVector, rendered: AnchorVector) -> AnchorVector {
    av(active.x + body_target.x - rendered.x, active.y + body_target.y - rendered.y, 0.0)
}

#[cfg(test)]
mod orbit_delta_tests {
    use super::*;
    use crate::frames::build_hand_view_frame;
    use cvr_body::xr::Quat;

    #[test]
    fn body_orbit_head_delta_is_zero_relative_to_orbited_body_at_all_roomscale_yaws() {
        let mut recipe = make_anchor_recipe(
            av(0.0, 0.0, 0.0),
            av(0.0, 0.0, 0.0),
            av(0.0, 0.145, 0.141),
            false,
            1.15,
            -1.336,
            -1.336,
        );
        recipe.body_orbit = true;
        let rest_neck = av(0.02, -ORBIT_EYE_AHEAD_OF_NECK - 0.01, 0.0);
        let id = Quat { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };

        for centre_shift_deg in [0.0f32, 180.0] {
            for turn_deg in [0.0f32, 45.0, 90.0, 135.0, 180.0, -90.0, -135.0] {
                let tracking_yaw = -1.336f32;
                let turn = turn_deg.to_radians();
                let body_yaw = tracking_yaw + turn;
                recipe.centre_yaw = tracking_yaw + centre_shift_deg.to_radians();
                // Standing upright facing `body_yaw`: eyes sit at `rest_neck + rotate((0, 0.09), turn)` in tracking XY.
                let eye_from_neck = rotate_anchor_yaw(av(0.0, ORBIT_EYE_AHEAD_OF_NECK, 0.0), turn);
                let hmd_trk = av(rest_neck.x + eye_from_neck.x, rest_neck.y + eye_from_neck.y, 0.0);
                // OpenXR residual: x right, y up, z back (-y_trk).
                let hmd_xr = av(hmd_trk.x, 0.0, -hmd_trk.y);

                let frame = build_hand_view_frame(av(0.0, 0.0, 1.6), &recipe, hmd_xr, id, body_yaw, tracking_yaw, id);
                let neutral = build_hand_view_frame(av(0.0, 0.0, 1.6), &recipe, av(0.0, 0.0, 0.0), id, body_yaw, tracking_yaw, id);
                let native_hd = av(
                    frame.position.x - neutral.position.x,
                    frame.position.y - neutral.position.y,
                    frame.position.z - neutral.position.z,
                );
                let orbit = body_orbit_model(&recipe, body_yaw, tracking_yaw, Some(&rest_neck));
                let orbit_hd = body_orbit_head_delta(&recipe, body_yaw, tracking_yaw, Some(&rest_neck));
                let body_hd = av(native_hd.x - orbit_hd.x, native_hd.y - orbit_hd.y, native_hd.z);

                assert!(
                    body_hd.x.abs() < 1e-5 && body_hd.y.abs() < 1e-5,
                    "standing upright at turn={turn_deg} centre={centre_shift_deg} leaked lean {body_hd:?}"
                );
                // Orbited body's camera anchor (`model_offset + orbit + body_hd`) matches rendered `frame.position`!
                let body_cam_x = recipe.model_offset.x + orbit.x + body_hd.x;
                let body_cam_y = recipe.model_offset.y + orbit.y + body_hd.y;
                assert!(
                    (body_cam_x - frame.position.x).abs() < 1e-5 && (body_cam_y - frame.position.y).abs() < 1e-5,
                    "orbited body camera mismatch at turn={turn_deg} centre={centre_shift_deg}: ({body_cam_x},{body_cam_y}) vs {:?}",
                    frame.position
                );
            }
        }
    }

    #[test]
    fn body_orbit_head_delta_preserves_true_lean_after_180_roomscale_turn() {
        let mut recipe = make_anchor_recipe(
            av(0.0, 0.0, 0.0),
            av(0.0, 0.0, 0.0),
            av(0.0, 0.145, 0.141),
            false,
            1.0,
            0.0,
            0.0,
        );
        recipe.body_orbit = true;
        let rest_neck = av(0.0, -ORBIT_EYE_AHEAD_OF_NECK, 0.0);
        let id = Quat { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };
        let tracking_yaw = 0.0f32;
        let body_yaw = core::f32::consts::PI;

        // Genuine 25 cm forward + 12 cm right lean in MODEL space while turned 180° in roomscale:
        // model (+0.12, +0.25) -> tracking (-0.12, -0.25).
        let lean_model = av(0.12, 0.25, 0.0);
        let lean_trk = rotate_anchor_yaw(lean_model, body_yaw - tracking_yaw);
        let eye_from_neck = rotate_anchor_yaw(av(0.0, ORBIT_EYE_AHEAD_OF_NECK, 0.0), body_yaw - tracking_yaw);
        let hmd_trk = av(rest_neck.x + eye_from_neck.x + lean_trk.x, rest_neck.y + eye_from_neck.y + lean_trk.y, 0.0);
        let hmd_xr = av(hmd_trk.x, -0.07, -hmd_trk.y);

        let frame = build_hand_view_frame(av(0.0, 0.0, 1.6), &recipe, hmd_xr, id, body_yaw, tracking_yaw, id);
        let neutral = build_hand_view_frame(av(0.0, 0.0, 1.6), &recipe, av(0.0, 0.0, 0.0), id, body_yaw, tracking_yaw, id);
        let native_hd = av(
            frame.position.x - neutral.position.x,
            frame.position.y - neutral.position.y,
            frame.position.z - neutral.position.z,
        );
        let orbit_hd = body_orbit_head_delta(&recipe, body_yaw, tracking_yaw, Some(&rest_neck));
        let body_hd = av(native_hd.x - orbit_hd.x, native_hd.y - orbit_hd.y, native_hd.z);

        assert!((body_hd.x - 0.12).abs() < 1e-5, "got {body_hd:?}");
        assert!((body_hd.y - 0.25).abs() < 1e-5, "got {body_hd:?}");
        assert!((body_hd.z - (-0.07)).abs() < 1e-5, "got {body_hd:?}");
    }

    #[test]
    fn body_orbit_stays_locked_to_eyes_after_large_rest_neck_shift() {
        // Simulates shifting 20..50 cm in the playspace while roomscale is suspended (vehicle, dialogue,
        // cutscene, menu, ladder) so `rest_neck` sits past the old 0.15 m clamp.
        let mut recipe = make_anchor_recipe(
            av(0.0, 0.0, 0.0),
            av(0.0, 0.0, 0.0),
            av(0.0, 0.145, 0.141),
            false,
            1.15,
            -0.8,
            -0.8,
        );
        recipe.body_orbit = true;
        let id = Quat { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };
        let tracking_yaw = -0.8f32;

        for shift in [av(0.0, -0.22, 0.0), av(0.18, -0.32, 0.0), av(-0.25, 0.35, 0.0), av(0.0, -0.50, 0.0)] {
            let rest_neck = av(shift.x, shift.y - ORBIT_EYE_AHEAD_OF_NECK, 0.0);
            for turn_deg in [0.0f32, 90.0, 180.0, -90.0] {
                let turn = turn_deg.to_radians();
                let body_yaw = tracking_yaw + turn;
                let eye_from_neck = rotate_anchor_yaw(av(0.0, ORBIT_EYE_AHEAD_OF_NECK, 0.0), turn);
                let hmd_trk = av(rest_neck.x + eye_from_neck.x, rest_neck.y + eye_from_neck.y, 0.0);
                let hmd_xr = av(hmd_trk.x, 0.0, -hmd_trk.y);

                let frame = build_hand_view_frame(av(0.0, 0.0, 1.6), &recipe, hmd_xr, id, body_yaw, tracking_yaw, id);
                let neutral = build_hand_view_frame(av(0.0, 0.0, 1.6), &recipe, av(0.0, 0.0, 0.0), id, body_yaw, tracking_yaw, id);
                let native_hd = av(
                    frame.position.x - neutral.position.x,
                    frame.position.y - neutral.position.y,
                    frame.position.z - neutral.position.z,
                );
                let orbit = body_orbit_model(&recipe, body_yaw, tracking_yaw, Some(&rest_neck));
                let orbit_hd = body_orbit_head_delta(&recipe, body_yaw, tracking_yaw, Some(&rest_neck));
                let body_hd = av(native_hd.x - orbit_hd.x, native_hd.y - orbit_hd.y, native_hd.z);

                assert!(
                    body_hd.x.abs() < 1e-5 && body_hd.y.abs() < 1e-5,
                    "shift={shift:?} turn={turn_deg} leaked fake lean {body_hd:?}"
                );
                let body_cam_x = recipe.model_offset.x + orbit.x;
                let body_cam_y = recipe.model_offset.y + orbit.y;
                assert!(
                    (body_cam_x - frame.position.x).abs() < 1e-5 && (body_cam_y - frame.position.y).abs() < 1e-5,
                    "shift={shift:?} turn={turn_deg} body drifted from eyes: ({body_cam_x},{body_cam_y}) vs {:?}",
                    frame.position
                );
            }
        }
    }
}
