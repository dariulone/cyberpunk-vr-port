//! VRIK (stage 3 of docs/rust-migration-plan.md): the solve for the player's own bones, ported from
//! src/Anim/CharacterRig.cpp and its neighbours.
//!
//!   math, pose, skeleton, gestures, ladder, printf, data, wire, wheel   pure pieces, tested here
//!   menu_swipe                               the VR menu's summon swipe (formerly include/Natives/MenuSwipe.hpp)
//!   smart_reach                              smart guns: the aim's and the barrel check's pure half (for vrik::weapon_aim)
//!   reflex                                   NVIDIA Reflex's options policy and timing ABI (the hook is vrik::reflex_hook)
//!   vrik (feature `engine`)                  the solve itself, on the globals it shares with the C++ half; linked
//!                                            only where those are defined (the DLL, tools/vrik_tests)
pub mod body_place;
pub mod data;
pub mod gestures;
pub mod ladder;
pub mod ladder_climb;
pub mod math;
pub mod melee_slot;
pub mod menu_swipe;
pub mod pose;
pub mod printf;
pub mod reflex;
pub mod skeleton;
pub mod smart_reach;
pub mod wheel;
pub mod wire;
#[cfg(feature = "engine")]
pub mod vrik;

/// The unit tests' stand-in for the C++ subsystems' settings parser cvr-settings names (the DLL's is cvr-render's).
#[cfg(test)]
#[no_mangle]
extern "C" fn cvr_cpp_settings_parse_subsystem(_which: i32, _line: *const core::ffi::c_char, _s: *mut core::ffi::c_void) -> bool {
    false
}

#[cfg(all(test, not(feature = "engine")))]
#[path = "vrik/mantis_tracks.rs"]
mod mantis_tracks;
#[cfg(all(test, not(feature = "engine")))]
#[path = "vrik/mantis_victim_tracks.rs"]
mod mantis_victim_tracks;

/// Real Cyberpunk 2077 MA/MB/WA rig verification for Blade Protocol `body_pose` & `wall_pose` (`body_pose_test.cpp`).
#[cfg(all(test, not(feature = "engine")))]
mod bp_real_rig_tests {
    use super::mantis_victim_tracks::{Frame, JOINTS, JOINT_COUNT, MA_HIT, MB_HIT, PARENTS, WA_HIT};
    use cvr_physhands::bp_body_pose::*;

    fn test_skeleton() -> Skeleton {
        let find = |name: &str| -> i32 {
            if name == "Root" {
                return 0;
            }
            JOINTS.iter().position(|&j| j == name).map_or(-1, |i| i as i32 + 1)
        };
        let mut parents = Vec::with_capacity(JOINT_COUNT + 1);
        parents.push(-1i16);
        for &p in &PARENTS {
            parents.push(find(p) as i16);
        }
        let mut touched = [-1i32; TOUCHED_BONES];
        for (i, &n) in BODY_BONE_NAMES.iter().enumerate() {
            touched[i] = find(n);
        }
        Skeleton { parents, touched }
    }

    fn test_pose(frame: &Frame) -> Vec<Bone> {
        let mut bones = vec![Bone::default(); JOINT_COUNT + 1];
        for i in 0..JOINT_COUNT {
            bones[i + 1].position = [frame[i].position[0], frame[i].position[1], frame[i].position[2], 0.0];
            bones[i + 1].rotation = frame[i].rotation;
        }
        bones
    }

    fn apart(a: V3, b: V3) -> f32 {
        let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
    }

    fn turned(a: Quat, b: Quat) -> f32 {
        let d = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]).abs();
        2.0 * d.min(1.0).acos()
    }

    fn qmul(a: Quat, b: Quat) -> Quat {
        [
            a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
            a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
            a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
            a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
        ]
    }

    fn qrot_x(q: Quat) -> f32 {
        let v = [1.0f32, 0.0, 0.0, 0.0];
        let inv = [-q[0], -q[1], -q[2], q[3]];
        qmul(qmul(q, v), inv)[0]
    }

    fn bones_eq(a: &[Bone], b: &[Bone]) -> bool {
        a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.eq_bits(y))
    }

    #[test]
    fn real_rigs_body_pose_hips_knees_feet_and_lifted() {
        let rig = test_skeleton();
        assert!(rig.valid());
        let clips: [&[Frame]; 3] = [&MA_HIT, &MB_HIT, &WA_HIT];
        let moves = [
            Command { hips: [0.12, 0.0, 0.0], feet: [[0.0; 3]; 2], hang: 0.0 },
            Command { hips: [-0.20, 0.05, 0.0], feet: [[0.0; 3]; 2], hang: 0.0 },
            Command { hips: [0.0, -0.25, 0.0], feet: [[0.0; 3]; 2], hang: 0.0 },
            Command { hips: [0.0, 0.18, -0.12], feet: [[0.0; 3]; 2], hang: 0.0 },
            Command { hips: [0.0, 0.0, -0.30], feet: [[0.0; 3]; 2], hang: 0.0 },
            Command { hips: [0.08, 0.0, 0.0], feet: [[-0.25, 0.0, 0.0], [0.0; 3]], hang: 0.0 },
            Command { hips: [0.0, -0.05, 0.0], feet: [[0.0, 0.22, 0.0], [0.0, -0.08, 0.10]], hang: 0.0 },
        ];
        for clip in clips {
            for f in (0..clip.len()).step_by(9) {
                for mv in moves {
                    let rest = test_pose(&clip[f]);
                    let mut bones = rest.clone();
                    let lowered = solve(&rig, &mut bones, mv).expect("standing pose solved");
                    let hips_was = place_of(&rig, &rest, rig.hips()).unwrap().p;
                    let hips = place_of(&rig, &bones, rig.hips()).unwrap().p;
                    assert!((hips[0] - hips_was[0] - mv.hips[0]).abs() < 1e-3);
                    assert!((hips[1] - hips_was[1] - mv.hips[1]).abs() < 1e-3);
                    assert!((hips_was[2] - hips[2] - lowered).abs() < 1e-3);
                    for side in 0..2 {
                        let foot = place_of(&rig, &bones, rig.foot(side)).unwrap().p;
                        let rfoot = place_of(&rig, &rest, rig.foot(side)).unwrap().p;
                        let wanted = [rfoot[0] + mv.feet[side][0], rfoot[1] + mv.feet[side][1], rfoot[2] + mv.feet[side][2]];
                        assert!(apart(foot, wanted) < 0.012);
                        assert!(turned(place_of(&rig, &bones, rig.foot(side)).unwrap().q, place_of(&rig, &rest, rig.foot(side)).unwrap().q) < 0.01);
                    }
                }
                let rest = test_pose(&clip[f]);
                for hang in [0.0f32, 0.4, 1.0] {
                    for lift in [0.12f32, 0.30, 0.50] {
                        let mut bones = rest.clone();
                        let mv = Command { hips: [0.30, -0.35, lift], feet: [[0.30, -0.30, lift], [0.30, -0.30, lift]], hang };
                        let lowered = solve(&rig, &mut bones, mv).unwrap();
                        assert!(lowered < 0.12);
                        for side in 0..2 {
                            let foot = place_of(&rig, &bones, rig.foot(side)).unwrap().p;
                            let ground = place_of(&rig, &rest, rig.foot(side)).unwrap().p;
                            assert!(foot[2] > ground[2] + 0.05);
                            if hang == 1.0 && lift >= 0.25 {
                                let tip = turned(place_of(&rig, &bones, rig.foot(side)).unwrap().q, place_of(&rig, &rest, rig.foot(side)).unwrap().q);
                                assert!((tip - TOE_DROP).abs() < 0.01);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn real_rigs_wall_pose_elbows_wrists_and_restore() {
        let rig = test_skeleton();
        let mut wall = WallRig::default();
        wall.find(|name| JOINTS.iter().position(|&j| j == name).map_or(-1, |i| i as i32 + 1));
        assert!(wall.valid(&rig));

        let clips: [&[Frame]; 3] = [&MA_HIT, &MB_HIT, &WA_HIT];
        for body in [0.0f32, 1.4, -1.4] {
            for clip in clips {
                for frame in clip.iter().step_by(5) {
                    let mut initial = test_pose(frame);
                    let turn = [0.0, 0.0, (body * 0.5).sin(), (body * 0.5).cos()];
                    let hi = rig.hips() as usize;
                    initial[hi].rotation = qmul(turn, initial[hi].rotation);
                    for angle in [-0.70f32, 0.0, 0.70] {
                        for effort in [0.0f32, 1.0] {
                            let mut bones = initial.clone();
                            let chest = place_of(&rig, &bones, wall.index[1]).unwrap().p;
                            let axis = [angle.sin(), angle.cos(), 0.0];
                            let k = 0.19 + 0.035 * effort;
                            let cmd = WallCommand {
                                point: [chest[0] + axis[0] * k, chest[1] + axis[1] * k, chest[2]],
                                out: axis,
                                grip: [1.0, 1.0],
                                look: 0.7,
                                effort,
                            };
                            let mut mem = WallMemory::default();
                            let gaps = mem.apply(&rig, &wall, &mut bones, &cmd, 1.0);
                            for j in 0..2 {
                                let fore = &bones[wall.index[4 + 4 * j] as usize];
                                let hand = &bones[wall.index[5 + 4 * j] as usize];
                                if gaps[j] < 0.0 {
                                    assert!(body != 0.0);
                                    continue;
                                }
                                assert!(gaps[j].is_finite());
                                if gaps[j] > 0.02 {
                                    continue;
                                }
                                assert!(fore.rotation[0].hypot(fore.rotation[1]) < 0.001);
                                assert!(fore.rotation[2] <= 0.0);
                                assert!(fore.rotation[3] >= 0.34);
                                assert!(qrot_x(hand.rotation) > 0.55);
                                assert!((hand.rotation[0] / hand.rotation[3]).atan().abs() < 0.78);
                            }
                            assert!(gaps[0] >= 0.0 || gaps[1] >= 0.0);
                            mem.restore(&wall, &mut bones);
                            assert!(bones_eq(&bones, &initial));
                        }
                    }
                }
            }
        }
    }
}
