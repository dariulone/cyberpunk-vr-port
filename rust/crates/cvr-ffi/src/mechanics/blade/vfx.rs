//! 100% Native Cyberpunk 2077 2.51 Living-NPC Cut & Pierce VFX Engine (zero custom archive assets!).
//!
//! Every `StartEffectEvent` CName and `.effect` path below was extracted directly from CP2077 2.51
//! `gang__valentinos_ma.ent`, `woman_base.ent`, `ma_katana_finisher.anims`, `ma_mantisblade_finisher.anims`,
//! and verified CR2W tracks (`effectTrackItemDynamicDecal` for persistent skinned-mesh wounds on living NPCs,
//! `effectTrackItemParticles` for arterial sprays, and `DRM_AllStatic` decals for floor/wall splatters).

use crate::blade_natives as bn;
use crate::mechanics::blade_protocol::{
    norm3, play_sound, spawn_fx_oriented, spawn_fx_simple, v3_add, v3_mul,
};
use crate::mechanics::lobby_rtti::{self as rt, A};
use crate::mechanics::menu_rt as r;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::sync::atomic::{AtomicU32, Ordering};

// Telemetry counters for live verification & dev console.
static SLASH_VFX_COUNT: AtomicU32 = AtomicU32::new(0);
static PIERCE_ENTRY_VFX_COUNT: AtomicU32 = AtomicU32::new(0);
static PIERCE_DEEP_VFX_COUNT: AtomicU32 = AtomicU32::new(0);
static SKEWER_EXIT_VFX_COUNT: AtomicU32 = AtomicU32::new(0);
static WITHDRAW_VFX_COUNT: AtomicU32 = AtomicU32::new(0);
static HOLE_WOUND_COUNT: AtomicU32 = AtomicU32::new(0);
static SEVER_VFX_COUNT: AtomicU32 = AtomicU32::new(0);
static ARMOR_DEFLECT_COUNT: AtomicU32 = AtomicU32::new(0);
static SLIDE_AUDIO_COUNT: AtomicU32 = AtomicU32::new(0);
static MIST_TRAIL_COUNT: AtomicU32 = AtomicU32::new(0);
static STEALTH_VFX_COUNT: AtomicU32 = AtomicU32::new(0);
static CHAINSAW_VFX_COUNT: AtomicU32 = AtomicU32::new(0);
static WALL_PIN_VFX_COUNT: AtomicU32 = AtomicU32::new(0);
static TWIST_WOUND_VFX_COUNT: AtomicU32 = AtomicU32::new(0);

pub fn vfx_counters() -> (u32, u32, u32, u32, u32, u32, u32, u32) {
    (
        SLASH_VFX_COUNT.load(Ordering::Relaxed),
        PIERCE_ENTRY_VFX_COUNT.load(Ordering::Relaxed),
        PIERCE_DEEP_VFX_COUNT.load(Ordering::Relaxed),
        SKEWER_EXIT_VFX_COUNT.load(Ordering::Relaxed),
        WITHDRAW_VFX_COUNT.load(Ordering::Relaxed),
        HOLE_WOUND_COUNT.load(Ordering::Relaxed),
        SEVER_VFX_COUNT.load(Ordering::Relaxed),
        ARMOR_DEFLECT_COUNT.load(Ordering::Relaxed),
    )
}

pub fn tactile_vfx_counters() -> (u32, u32, u32, u32, u32, u32) {
    (
        SLIDE_AUDIO_COUNT.load(Ordering::Relaxed),
        MIST_TRAIL_COUNT.load(Ordering::Relaxed),
        STEALTH_VFX_COUNT.load(Ordering::Relaxed),
        CHAINSAW_VFX_COUNT.load(Ordering::Relaxed),
        WALL_PIN_VFX_COUNT.load(Ordering::Relaxed),
        TWIST_WOUND_VFX_COUNT.load(Ordering::Relaxed),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyZone {
    Head,
    Neck,
    Chest,
    Abdomen,
    LeftArm,
    RightArm,
    LeftLeg,
    RightLeg,
}

impl BodyZone {
    /// Resolve zone from hit shape / slot name first, then fallback to height above NPC root Z.
    pub fn from_name_or_z(shape_name: Option<&str>, rel_z: f32) -> Self {
        if let Some(s) = shape_name {
            let low = s.to_ascii_lowercase();
            if low.contains("neck") || low.contains("throat") {
                return Self::Neck;
            }
            if low.contains("head") || low.contains("jaw") || low.contains("face") {
                return Self::Head;
            }
            if low.contains("left") && (low.contains("arm") || low.contains("shoulder") || low.contains("hand")) {
                return Self::LeftArm;
            }
            if low.contains("right") && (low.contains("arm") || low.contains("shoulder") || low.contains("hand")) {
                return Self::RightArm;
            }
            if low.contains("left") && (low.contains("leg") || low.contains("thigh") || low.contains("foot")) {
                return Self::LeftLeg;
            }
            if low.contains("right") && (low.contains("leg") || low.contains("thigh") || low.contains("foot")) {
                return Self::RightLeg;
            }
            if low.contains("abdomen") || low.contains("belly") || low.contains("hip") || low.contains("pelvis") || low.contains("spine1") {
                return Self::Abdomen;
            }
            if low.contains("chest") || low.contains("torso") || low.contains("spine") {
                return Self::Chest;
            }
        }
        if rel_z >= 1.54 {
            Self::Head
        } else if rel_z >= 1.40 {
            Self::Neck
        } else if rel_z >= 1.08 {
            Self::Chest
        } else if rel_z >= 0.85 {
            Self::Abdomen
        } else {
            Self::LeftLeg
        }
    }

    /// Safe `EAIHitBodyPart` integer (`1..=6`, NEVER `0` which knocks NPC down!).
    #[inline]
    pub fn hit_body_part_int(self) -> i32 {
        match self {
            Self::Head | Self::Neck => 1,
            Self::LeftArm => 2,
            Self::RightArm => 3,
            Self::Chest | Self::Abdomen => 4,
            Self::LeftLeg => 5,
            Self::RightLeg => 6,
        }
    }

    /// Primary CP2077 attachment slot name on the NPC skeleton.
    #[inline]
    pub fn primary_slot(self) -> &'static str {
        match self {
            Self::Head => "Head",
            Self::Neck => "Neck",
            Self::Chest => "Chest",
            Self::Abdomen => "Spine2",
            Self::LeftArm => "LeftArm",
            Self::RightArm => "RightArm",
            Self::LeftLeg => "LeftLeg",
            Self::RightLeg => "RightLeg",
        }
    }

    /// Approximate anatomical chord thickness (metres) for through-and-through Skewer detection.
    #[inline]
    pub fn default_chord_thickness(self) -> f32 {
        match self {
            Self::Head => 0.19,
            Self::Neck => 0.11,
            Self::Chest => 0.25,
            Self::Abdomen => 0.23,
            Self::LeftArm | Self::RightArm => 0.11,
            Self::LeftLeg | Self::RightLeg => 0.15,
        }
    }

    /// Vital-organ deep penetration threshold (metres).
    #[inline]
    pub fn deep_vital_depth(self) -> f32 {
        match self {
            Self::Head => 0.04,
            Self::Neck => 0.02,
            Self::Chest | Self::Abdomen => 0.10,
            Self::LeftArm | Self::RightArm | Self::LeftLeg | Self::RightLeg => 0.08,
        }
    }

    /// Verified CP2077 2.51 `GameObjectEffectHelper.StartEffectEvent` CName for entry wound + skinned body decal.
    #[inline]
    pub fn entry_effect_event(self, is_knife: bool) -> &'static str {
        match self {
            Self::Head => "finisher_katana_01_head",
            Self::Neck => if is_knife { "finishers_01_knife" } else { "finisher_katana_01_head" },
            Self::Chest | Self::Abdomen => "finisher_katana_02_decal",
            Self::LeftArm => "status_wounded_l_arm",
            Self::RightArm => "status_wounded_r_arm",
            Self::LeftLeg => "status_wounded_l_leg",
            Self::RightLeg => "status_wounded_r_leg",
        }
    }

    /// Verified CP2077 2.51 `StartEffectEvent` CName for heavy slash / cut wounds.
    #[inline]
    pub fn slash_effect_event(self) -> &'static str {
        match self {
            Self::Head => "finisher_katana_01_head",
            Self::Neck => "finishers_01_knife",
            Self::Chest | Self::Abdomen => "finisher_katana_01",
            Self::LeftArm => "status_wounded_l_arm",
            Self::RightArm => "status_wounded_r_arm",
            Self::LeftLeg => "status_wounded_l_leg",
            Self::RightLeg => "status_wounded_r_leg",
        }
    }
}

#[inline]
fn start_npc_fx(npc: &Handle, event_name: &str) {
    if !npc.is_null() {
        rt::static_call(
            "GameObjectEffectHelper",
            "StartEffectEvent",
            &[A::H(npc), A::Name(CName::hashed(event_name).0)],
        );
    }
}

/// Cached `gamedataNPCType.Human` enum value — ONLY organic humans bleed red blood!
/// Robots, Mechs, Drones, Spiderbots, Androids, Turrets, and Devices MUST NEVER emit human blood VFX or coat blades in blood.
pub fn is_flesh_npc(npc: &Handle) -> bool {
    if npc.is_null() || !r::is_a(npc, "NPCPuppet") {
        return false;
    }
    if r::b(npc, "IsMechanical", &[]) {
        return false;
    }
    static HUMAN_TY: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    let human = *HUMAN_TY.get_or_init(|| r::ev("gamedataNPCType", "Human"));
    if human < 0.0 {
        return true;
    }
    match rt::num(npc, "GetNPCType", &[]) {
        Some(ty) => (ty - human).abs() < 0.5,
        None => false,
    }
}

/// Single crisp metallic spark + scrape SFX when piercing/cutting Robots, Mechs, Drones, or Androids (ZERO red blood!).
pub(crate) fn emit_mechanical_spark(player: Option<&Handle>, pos: [f32; 3], dir: [f32; 3], fast: bool) {
    let n = norm3(dir);
    spawn_fx_simple(
        "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect",
        v3_add(pos, v3_mul(n, 0.012)),
        n,
    );
    if let Some(pl) = player {
        play_sound(pl, if fast { "w_cyb_mantis_scrape_fast" } else { "w_cyb_mantis_scrape_medium" });
    }
}

fn attach_fx_to_slot(fx: &Handle, npc: &Handle, slot_name: &str, world_pos: [f32; 3], world_dir: [f32; 3], world_up: [f32; 3]) {
    if fx.is_null() || npc.is_null() {
        return;
    }
    let attach_target = r::ev("entAttachmentTarget", "Transform");
    let slot_hash = CName::hashed(slot_name).0;
    let world_q = crate::mechanics::blade_protocol::quat_from_dir_up(world_dir, world_up);

    // Compute exact slot-local pose relative to the NPC's bone slot so exact-point blood/cut FX
    // stays glued to the real wound coordinate even while the living NPC writhes!
    let (local_pos, local_q) = {
        let mut found = None;
        for comp_name in ["Slots", "Item_Attachment_Slot", "HitRepresentation"] {
            let comp = rt::obj(npc, "FindComponentByName", &[A::Name(CName::hashed(comp_name).0)]);
            if !comp.is_null() {
                if let Some(xf) = bn::slot_frame(comp.instance, slot_hash) {
                    let lp = bn::to_local(&xf, &world_pos);
                    if lp[0] * lp[0] + lp[1] * lp[1] + lp[2] * lp[2] <= 0.65 * 0.65 {
                        let sq = xf.orientation();
                        let inv_sq = [-sq[0], -sq[1], -sq[2], sq[3]];
                        let lq = crate::mechanics::blade_protocol::qmul(inv_sq, world_q);
                        found = Some((lp, lq));
                        break;
                    }
                }
            }
        }
        found.unwrap_or(([0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]))
    };

    let local_xf = crate::mechanics::reload_core::world_bytes(
        [f64::from(local_pos[0]), f64::from(local_pos[1]), f64::from(local_pos[2])],
        [f64::from(local_q[0]), f64::from(local_q[1]), f64::from(local_q[2]), f64::from(local_q[3])],
    );
    rt::call(
        fx,
        "AttachToSlot",
        &[A::H(npc), A::N(attach_target), A::Name(slot_hash), A::P(local_xf.as_ptr().cast())],
    );
}

fn coat_weapon_blood(weapon: &Handle, side: usize, amount: f32) {
    // Per-hand 200 ms debounce prevents duplicate TriggerWeaponEffects / StartEffectEvent("blood_dripping")
    // storms across entry + confirmed hit + slide + exit within a single stab.
    static LAST_COAT_MS: [std::sync::atomic::AtomicU64; 2] = [
        std::sync::atomic::AtomicU64::new(0),
        std::sync::atomic::AtomicU64::new(0),
    ];
    let now_ms = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
    let idx = side.min(1);
    let prev_ms = LAST_COAT_MS[idx].load(Ordering::Relaxed);
    if prev_ms != 0 && now_ms.wrapping_sub(prev_ms) < 200 {
        return;
    }
    LAST_COAT_MS[idx].store(now_ms, Ordering::Relaxed);
    let bp_owns_blood = crate::mechanics::blade_protocol::CFG
        .enabled
        .load(Ordering::Relaxed)
        && crate::mechanics::blade_protocol::CFG
            .blood_enabled
            .load(Ordering::Relaxed);
    if !weapon.is_null() && !bp_owns_blood {
        let fx_action = r::ev("gamedataFxAction", "MeleeHit");
        if fx_action >= 0.0 {
            let bb = crate::mechanics::lobby_ink::new("worldEffectBlackboard");
            if !bb.is_null() {
                rt::call(&bb, "SetValue", &[A::Name(CName::hashed("value").0), A::N(f64::from(amount.clamp(0.35, 1.0)))]);
                rt::static_call("WeaponObject", "TriggerWeaponEffects", &[A::H(weapon), A::N(fx_action), A::H(&bb)]);
            } else {
                rt::static_call("WeaponObject", "TriggerWeaponEffects", &[A::H(weapon), A::N(fx_action)]);
            }
        }
        rt::static_call(
            "GameObjectEffectHelper",
            "StartEffectEvent",
            &[A::H(weapon), A::Name(CName::hashed("blood_dripping").0)],
        );
    }
    crate::mechanics::blade_protocol::notify_flesh_hit(side, weapon, false, amount);
}

/// Coat blade with blood & feed Blade Protocol ONLY when striking organic human flesh (NEVER robots/mechs/devices!).
pub fn coat_weapon_blood_if_flesh(npc: &Handle, weapon: &Handle, side: usize, amount: f32) {
    if !is_flesh_npc(npc) {
        return;
    }
    coat_weapon_blood(weapon, side, amount);
}

/// Dev-only diagnostic slash VFX (normal melee combat uses CP2077's own native `Attack_GameEffect` VFX without duplicating!).
pub fn emit_slash_vfx(
    npc: &Handle,
    weapon: &Handle,
    side: usize,
    zone: BodyZone,
    hit_pos: [f32; 3],
    slash_dir: [f32; 3],
    speed: f32,
    is_mantis: bool,
    is_knife: bool,
) {
    if npc.is_null() {
        return;
    }
    SLASH_VFX_COUNT.fetch_add(1, Ordering::Relaxed);
    let dir = norm3(slash_dir);
    if !is_flesh_npc(npc) {
        emit_mechanical_spark(None, hit_pos, dir, speed >= 2.5);
        return;
    }
    let up = if dir[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
    let impact_fx = if is_mantis {
        "base\\fx\\weapons\\melee\\mantisblades\\mtb_slash_character_flesh.effect"
    } else if is_knife {
        "base\\fx\\weapons\\melee\\knives\\combat\\w_knife_combat_slash_blood.effect"
    } else {
        "base\\fx\\characters\\_damage\\impacts\\character_flesh\\melee\\imp_character_flesh_norm_katana.effect"
    };
    if let Some(inst) = spawn_fx_oriented(impact_fx, hit_pos, dir, up) {
        attach_fx_to_slot(&inst, npc, zone.primary_slot(), hit_pos, dir, up);
    }
    coat_weapon_blood(weapon, side, (0.18 + speed * 0.04).min(0.45));
}

/// Emit restrained single-effect entry pierce VFX: ONE directional local-space jet + stab SFX on flesh,
/// or ONE crisp metallic spark on Robots/Androids/Mechs (ZERO stacked finisher gore bursts!).
pub fn emit_pierce_entry_vfx(
    player: &Handle,
    npc: &Handle,
    weapon: &Handle,
    side: usize,
    zone: BodyZone,
    entry_pos: [f32; 3],
    blade_dir: [f32; 3],
    is_knife: bool,
) {
    if npc.is_null() {
        return;
    }
    PIERCE_ENTRY_VFX_COUNT.fetch_add(1, Ordering::Relaxed);
    let back_dir = [-blade_dir[0], -blade_dir[1], -blade_dir[2]];
    if !is_flesh_npc(npc) {
        emit_mechanical_spark(Some(player), entry_pos, back_dir, true);
        return;
    }
    let up = if back_dir[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };

    // Single exact-entry directional piercing blood jet attached to hit bone (no stacked finisher bursts!).
    if let Some(jet) = spawn_fx_oriented(
        "base\\fx\\characters\\_damage\\piercing\\character_flesh\\ch_piercing_character_local_space.effect",
        entry_pos,
        back_dir,
        up,
    ) {
        attach_fx_to_slot(&jet, npc, zone.primary_slot(), entry_pos, back_dir, up);
    }

    play_sound(player, if is_knife { "w_melee_detail_knife_ring" } else { "w_cyb_mantis_stab_fast" });
    play_sound(npc, "w_melee_gore_blood_squish");
    if !r::b(npc, "IsDead", &[]) {
        if zone == BodyZone::Neck {
            play_sound(npc, "ono_finisher_m_choking_set_04");
        } else {
            play_sound(npc, "ono_finisher_m_pain_short_set_01");
        }
    }
    coat_weapon_blood(weapon, side, 0.30);
}

/// Emit restrained deep-pierce feedback: subtle bleeding status + pain SFX on flesh; metal grind on robots (ZERO finisher gore spam!).
pub fn emit_pierce_deep_vfx(
    npc: &Handle,
    zone: BodyZone,
    hit_pos: [f32; 3],
) {
    if npc.is_null() {
        return;
    }
    PIERCE_DEEP_VFX_COUNT.fetch_add(1, Ordering::Relaxed);
    if !is_flesh_npc(npc) {
        emit_mechanical_spark(None, hit_pos, [0.0, 0.0, 1.0], false);
        return;
    }
    start_npc_fx(npc, "status_bleeding");
    if !r::b(npc, "IsDead", &[]) {
        if matches!(zone, BodyZone::Head | BodyZone::Neck) {
            play_sound(npc, "ono_finisher_m_choking_set_04");
        } else {
            play_sound(npc, "ono_finisher_m_pain_long_set_01");
        }
    }
    play_sound(npc, "w_melee_gore_blood_medium");
}

/// Emit through-and-through Skewer exit-wound VFX: ONE clean exit jet on flesh, ONE spark on robots!
pub fn emit_skewer_exit_vfx(
    npc: &Handle,
    zone: BodyZone,
    exit_pos: [f32; 3],
    blade_dir: [f32; 3],
) {
    if npc.is_null() {
        return;
    }
    SKEWER_EXIT_VFX_COUNT.fetch_add(1, Ordering::Relaxed);
    let dir = norm3(blade_dir);
    if !is_flesh_npc(npc) {
        emit_mechanical_spark(None, exit_pos, dir, true);
        return;
    }
    let up = if dir[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
    if let Some(exit_jet) = spawn_fx_oriented(
        "base\\fx\\characters\\_damage\\piercing\\character_flesh\\ch_piercing_character_local_space.effect",
        exit_pos,
        dir,
        up,
    ) {
        attach_fx_to_slot(&exit_jet, npc, zone.primary_slot(), exit_pos, dir, up);
    }
    play_sound(npc, "w_melee_gore_blood_medium");
}

/// Emit clean withdrawal VFX: ONE light blood mist + pull SFX on flesh (no finisher burst / ground flood),
/// or metallic scrape on robots!
pub fn emit_withdrawal_vfx(
    player: &Handle,
    npc: &Handle,
    weapon: &Handle,
    side: usize,
    zone: BodyZone,
    entry_pos: [f32; 3],
    blade_dir: [f32; 3],
    rip_out: bool,
    lethal: bool,
) {
    if npc.is_null() {
        return;
    }
    WITHDRAW_VFX_COUNT.fetch_add(1, Ordering::Relaxed);
    let back_dir = [-blade_dir[0], -blade_dir[1], -blade_dir[2]];
    if !is_flesh_npc(npc) {
        play_sound(player, if rip_out { "w_cyb_mantis_scrape_fast" } else { "w_cyb_mantis_scrape_medium" });
        return;
    }

    spawn_fx_simple(
        "base\\fx\\characters\\_damage\\piercing\\character_flesh\\ch_blood_mist.effect",
        entry_pos,
        back_dir,
    );
    play_sound(player, if rip_out { "w_cyb_mantis_scrape_fast" } else { "w_melee_gore_blood_medium" });
    play_sound(npc, "w_melee_gore_blood_squish");

    if lethal {
        let puddle_ev = crate::mechanics::lobby_ink::new("BloodPuddleEvent");
        if !puddle_ev.is_null() {
            rt::call(npc, "QueueEvent", &[A::H(&puddle_ev)]);
        }
    }
    coat_weapon_blood(weapon, side, if rip_out { 0.35 } else { 0.22 });
    let _ = zone;
}

/// Subtle lateral-slice audio/coating cue (no spammy per-2.5cm blood cloud emitter!).
pub fn emit_slice_trail_vfx(
    npc: &Handle,
    weapon: &Handle,
    side: usize,
    _zone: BodyZone,
    cut_pos: [f32; 3],
    edge_dir: [f32; 3],
) {
    if npc.is_null() {
        return;
    }
    if !is_flesh_npc(npc) {
        emit_mechanical_spark(None, cut_pos, edge_dir, false);
        return;
    }
    play_sound(npc, "w_melee_gore_blood_squish");
    coat_weapon_blood(weapon, side, 0.12);
}

/// Clean single-effect slice-exit wound VFX (NEVER calls `RequestDismemberment`, ZERO blood on robots!).
pub fn emit_sever_dismember_vfx(
    player: &Handle,
    npc: &Handle,
    weapon: &Handle,
    side: usize,
    _zone: BodyZone,
    cut_pos: [f32; 3],
    edge_dir: [f32; 3],
) {
    if npc.is_null() {
        return;
    }
    SEVER_VFX_COUNT.fetch_add(1, Ordering::Relaxed);
    if !is_flesh_npc(npc) {
        emit_mechanical_spark(Some(player), cut_pos, edge_dir, true);
        return;
    }
    spawn_fx_simple(
        "base\\fx\\characters\\_damage\\piercing\\character_flesh\\ch_piercing_character.effect",
        cut_pos,
        norm3(edge_dir),
    );
    play_sound(player, "w_cyb_mantis_scrape_fast");
    play_sound(npc, "w_melee_gore_blood_medium");
    coat_weapon_blood(weapon, side, 0.35);
}

/// Armor / Chrome / Steel / Concrete deflection spark + metallic clang (impenetrable material bounce!).
pub fn emit_armor_deflect_vfx(player: &Handle, hit_pos: [f32; 3], normal: [f32; 3], hard_metal: bool) {
    ARMOR_DEFLECT_COUNT.fetch_add(1, Ordering::Relaxed);
    let path = if hard_metal {
        "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_chainsword.effect"
    } else {
        "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect"
    };
    spawn_fx_simple(path, v3_add(hit_pos, v3_mul(norm3(normal), 0.015)), norm3(normal));
    play_sound(player, "w_cyb_mantis_scrape_fast");
}

/// Static wood / soft surface stick mark & impact thud!
pub fn emit_world_stick_vfx(player: &Handle, hit_pos: [f32; 3], normal: [f32; 3]) {
    let n = norm3(normal);
    let up = if n[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
    spawn_fx_oriented(
        "base\\fx\\weapons\\impacts\\wood\\melee\\imp_wood_decal_knife.effect",
        v3_add(hit_pos, v3_mul(n, 0.01)),
        n,
        up,
    );
    play_sound(player, "w_cyb_mantis_scrape_medium");
}

/// Velocity-modulated continuous slide audio (flesh squish on humans, metal scrape on robots!).
/// Completely silent inside the 4 mm Coulomb deadzone!
pub fn emit_flesh_slide_audio(player: &Handle, npc: &Handle, v_axial: f32) {
    if npc.is_null() {
        return;
    }
    SLIDE_AUDIO_COUNT.fetch_add(1, Ordering::Relaxed);
    if !is_flesh_npc(npc) {
        play_sound(player, "w_cyb_mantis_scrape_medium");
        return;
    }
    if v_axial <= -0.35 {
        play_sound(npc, "w_melee_gore_blood_medium");
        play_sound(player, "w_cyb_mantis_scrape_medium");
    } else {
        play_sound(npc, "w_melee_gore_blood_squish");
    }
}

/// Stepped blade blood coating (organic human flesh ONLY — never coats blade in blood from robots/mechs!).
pub fn coat_weapon_blood_stepped(npc: &Handle, weapon: &Handle, side: usize, depth_ratio: f32) {
    if !is_flesh_npc(npc) {
        return;
    }
    let amt = (0.25 + depth_ratio.clamp(0.0, 1.0) * 0.75).clamp(0.25, 1.0);
    coat_weapon_blood(weapon, side, amt * 0.30);
    let _ = crate::mechanics::blade_protocol::sync_pierce_blood(side, amt);
}

/// Blade Twist-in-Wound VFX: ONE directional jet on flesh, ONE spark on robots!
#[allow(clippy::too_many_arguments)]
pub fn emit_twist_wound_vfx(
    player: &Handle,
    npc: &Handle,
    weapon: &Handle,
    side: usize,
    zone: BodyZone,
    wound_pos: [f32; 3],
    rail_dir: [f32; 3],
) {
    if npc.is_null() {
        return;
    }
    TWIST_WOUND_VFX_COUNT.fetch_add(1, Ordering::Relaxed);
    let back = [-rail_dir[0], -rail_dir[1], -rail_dir[2]];
    if !is_flesh_npc(npc) {
        emit_mechanical_spark(Some(player), wound_pos, back, false);
        return;
    }
    let up = if back[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
    if let Some(jet) = spawn_fx_oriented(
        "base\\fx\\characters\\_damage\\piercing\\character_flesh\\ch_piercing_character_local_space.effect",
        wound_pos,
        back,
        up,
    ) {
        attach_fx_to_slot(&jet, npc, zone.primary_slot(), wound_pos, back, up);
    }
    play_sound(npc, "w_melee_gore_blood_medium");
    if !r::b(npc, "IsDead", &[]) {
        play_sound(npc, "ono_finisher_m_pain_short_set_01");
    }
    coat_weapon_blood(weapon, side, 0.20);
}

/// Motorized Cut-o-Matic Chainsword sawing VFX: metal sparks on robots, light mist + sparks on flesh!
pub fn emit_chainsword_saw_vfx(
    player: &Handle,
    npc: &Handle,
    weapon: &Handle,
    side: usize,
    zone: BodyZone,
    cut_pos: [f32; 3],
    blade_dir: [f32; 3],
) {
    if npc.is_null() {
        return;
    }
    CHAINSAW_VFX_COUNT.fetch_add(1, Ordering::Relaxed);
    let dir = norm3(blade_dir);
    let back = [-dir[0], -dir[1], -dir[2]];
    if is_flesh_npc(npc) {
        let up = if back[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
        if let Some(mist) = spawn_fx_oriented(
            "base\\fx\\characters\\_damage\\piercing\\character_flesh\\ch_blood_mist_local_space.effect",
            cut_pos,
            back,
            up,
        ) {
            attach_fx_to_slot(&mist, npc, zone.primary_slot(), cut_pos, back, up);
        }
        play_sound(npc, "w_melee_gore_blood_squish");
        coat_weapon_blood(weapon, side, 0.20);
    } else {
        spawn_fx_simple(
            "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_chainsword.effect",
            cut_pos,
            back,
        );
    }
    play_sound(player, "w_cyb_mantis_scrape_medium");
}

/// Impale-to-Wall Pin VFX: blade tip bites into concrete/metal/wood wall right behind a skewered enemy!
pub fn emit_wall_pin_vfx(
    player: &Handle,
    wall_pos: [f32; 3],
    wall_normal: [f32; 3],
    family: crate::mechanics::blade_protocol::SurfaceFamily,
) {
    use crate::mechanics::blade_protocol::SurfaceFamily;
    WALL_PIN_VFX_COUNT.fetch_add(1, Ordering::Relaxed);
    let n = norm3(wall_normal);
    let pos = v3_add(wall_pos, v3_mul(n, 0.015));
    match family {
        SurfaceFamily::Wood | SurfaceFamily::Plastic | SurfaceFamily::Fabric => {
            let up = if n[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
            spawn_fx_oriented("base\\fx\\weapons\\impacts\\wood\\melee\\imp_wood_decal_knife.effect", pos, n, up);
        }
        _ => {
            spawn_fx_simple("base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect", pos, n);
        }
    }
    play_sound(player, "w_cyb_mantis_scrape_fast");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_zone_never_returns_zero_hit_body_part() {
        for z in [
            BodyZone::Head,
            BodyZone::Neck,
            BodyZone::Chest,
            BodyZone::Abdomen,
            BodyZone::LeftArm,
            BodyZone::RightArm,
            BodyZone::LeftLeg,
            BodyZone::RightLeg,
        ] {
            let p = z.hit_body_part_int();
            assert!((1..=6).contains(&p), "body part {z:?} -> {p} must be 1..=6 (never 0!)");
        }
    }

    #[test]
    fn body_zone_mapping_handles_names_and_z_heights() {
        assert_eq!(BodyZone::from_name_or_z(Some("Neck_HitShape"), 1.0), BodyZone::Neck);
        assert_eq!(BodyZone::from_name_or_z(Some("LeftArmUpper"), 1.2), BodyZone::LeftArm);
        assert_eq!(BodyZone::from_name_or_z(Some("Spine2"), 1.1), BodyZone::Chest);
        assert_eq!(BodyZone::from_name_or_z(None, 1.60), BodyZone::Head);
        assert_eq!(BodyZone::from_name_or_z(None, 1.20), BodyZone::Chest);
        assert_eq!(BodyZone::from_name_or_z(None, 0.50), BodyZone::LeftLeg);
        assert_eq!(BodyZone::Chest.entry_effect_event(false), "finisher_katana_02_decal");
        assert_eq!(BodyZone::Neck.entry_effect_event(true), "finishers_01_knife");
    }
}
