//! THE DRAWN HANDS for a loose thing's contacts (cvr-physhands' hand_contact.rs; gun_flight.rs in cvr-ffi's mechanics):
//! the wrist, the fingers' joints and the elbow from the whole-rig snapshot (the pose as it was drawn: every finger layer
//! and the arm's solve in it), in the world by the player's entity; and the skin's widths for V's body.
use super::env::{
    g_VRBoneParent, g_VRFKSnapCount, g_VRFKSnapEntityPos, g_VRFKSnapEntityQuat, g_VRFKSnapEntityValid,
    g_VRFKSnapPos, g_VRFKSnapRot,
};
use super::rig::VRIK_LadderFingerBone;
use super::shared_globals::g_VRFKSnapSeq;
use core::sync::atomic::Ordering::Acquire;
use cvr_physhands::hand_contact::Bones;
use cvr_physhands::loose_body::{add, len, qmul, qnorm, qrot, sub, Q, V3};

extern "C" {
    static CyberpunkVR_PlayerEntityPos: [f32; 3];
    static CyberpunkVR_PlayerEntityQuat: [f32; 4];
}
/// The wrists and the weapon slots' bones (left, right): the rig's own numbers the reload and the holsters use.
const WRIST: [i32; 2] = [23, 24];
const SLOT: [i32; 2] = [26, 28];
/// Each finger's joints in the ladder profile's slots (finger_contact.rs).
const CHAINS: [[i32; 3]; 5] = [[6, 11, 15], [7, 12, 16], [8, 13, 17], [9, 14, 18], [0, 5, 10]];

/// A hand as drawn, in the world, and its weapon slot's pose.
pub struct Hand {
    pub bones: Bones,
    pub slot: (V3, Q),
}
fn f3(v: [f32; 3]) -> V3 {
    v.map(f64::from)
}
fn f4(v: [f32; 4]) -> Q {
    v.map(f64::from)
}
/// The hand now (side 0 left, 1 right), None before the first snapshot or for a rig without its bones.
pub fn drawn(side: usize) -> Option<Hand> {
    if side > 1 {
        return None;
    }
    for _ in 0..8 {
        let seq = g_VRFKSnapSeq.load(Acquire);
        if seq & 1 != 0 {
            core::hint::spin_loop();
            continue;
        }
        // SAFETY: the snapshot's plain arrays; read again when one was written meanwhile.
        let h = unsafe { read(side) };
        core::sync::atomic::fence(Acquire);
        if g_VRFKSnapSeq.load(Acquire) == seq {
            return h;
        }
    }
    None
}
unsafe fn read(side: usize) -> Option<Hand> {
    let count = core::ptr::read_volatile(&raw const g_VRFKSnapCount);
    let paired = core::ptr::read_volatile(&raw const g_VRFKSnapEntityValid) != 0;
    let ep = f3(if paired {
        core::ptr::read_volatile(&raw const g_VRFKSnapEntityPos)
    } else {
        core::ptr::read_volatile(&raw const CyberpunkVR_PlayerEntityPos)
    });
    let eq = qnorm(f4(if paired {
        core::ptr::read_volatile(&raw const g_VRFKSnapEntityQuat)
    } else {
        core::ptr::read_volatile(&raw const CyberpunkVR_PlayerEntityQuat)
    }));
    let bone = |i: i32| -> Option<(V3, Q)> {
        if i < 0 || i >= count || i as usize >= super::MAX_BONES {
            return None;
        }
        let p = f3(core::ptr::read_volatile(&raw const g_VRFKSnapPos[i as usize]));
        let q = f4(core::ptr::read_volatile(&raw const g_VRFKSnapRot[i as usize]));
        let ok = p.iter().chain(q.iter()).all(|x| x.is_finite());
        ok.then(|| (add(ep, qrot(eq, p)), qnorm(qmul(eq, q))))
    };
    let wrist = bone(WRIST[side])?;
    let slot = bone(SLOT[side])?;
    let mut bones = Bones { wrist, ..Default::default() };
    for f in 0..5 {
        for s in 0..3 {
            bones.joint[f][s] = bone(VRIK_LadderFingerBone(side as i32, CHAINS[f][s]))?;
        }
    }
    // the elbow: the first bone up the arm a forearm's length away
    let mut i = WRIST[side];
    for _ in 0..4 {
        i = g_VRBoneParent[i as usize] as i32;
        let Some((p, _)) = bone(i) else { break };
        if (0.18..0.36).contains(&len(sub(p, wrist.0))) {
            bones.elbow = Some(p);
            break;
        }
    }
    Some(Hand { bones, slot })
}
/// The skin of V's body on that hand (a man's before the body is known).
pub fn skin(side: usize) -> &'static cvr_physhands::hand_skin::HandSkin {
    let f = super::physhands::body_female();
    cvr_physhands::hand_skin::skin_for(f.max(0), side as i32).unwrap_or(&cvr_physhands::hand_skin::HAND_SKIN[0][side.min(1)])
}
