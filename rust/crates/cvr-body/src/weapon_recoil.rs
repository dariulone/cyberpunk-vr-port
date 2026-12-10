//! Physics-based 3D firearm recoil engine combining VR (`VR`) Verlet spring-damper physics,
//! real-world high-speed POV firearm recoil kinematics (Hudson H9, HK MK23, SIG P226, Wildey .475, AK/M4/12ga),
//! and dynamic pitch-impulse snappy pitch-impulse dynamics:
//! - 3 grip profiles (`OneHanded`, `TwoHanded`, `Stocked`) with decoupled translational vs. rotational hand/shoulder
//!   body mass and closed-form spring stiffness `k` and damping `c` from `(Force, Springiness)`.
//! - Real ballistic momentum impulse (`J` in N*s) at the true wrist-pivot bore height with linear-vs-angular energy
//!   split, subtle unshouldered elbow-flex wrist lift (`+Z`), rifling roll twist, and organic yaw jitter.
//! - Substep-resolution multi-stage reciprocating `ActionType` impulses (`Slide`, `Bolt`, `Fixed`) for crisp
//!   ballistic crack + slide/bolt rear-stop whip + gated battery-return snap (FPS-invariant across 60/90/120 Hz).
//! - 4-substep Velocity-Verlet integrator (`MaxDeltaTime = 0.025 s`), full linear restoring spring stiffness,
//!   slope-1 asymmetric `soft_vel` velocity damping (snappy outbound whip, crisp non-walloping return),
//!   rapid-fire gated cumulative climb drift (`rapid_heat`, zero single-shot drift tail), elastic backstop,
//!   and decaying high-frequency receiver micro-shake.
//! - **VR comfort guarantee**: recoil drives weapon/hand bones ONLY and never touches the VR camera.
//!
//! Coordinate convention (Cyberpunk 2077 weapon/controller local frame):
//! - `+X` = right (pitching muzzle UP is `+X` rotation)
//! - `+Y` = forward along barrel (backward recoil is `-Y` displacement, rifling roll is `Y` rotation)
//! - `+Z` = up (yawing muzzle LEFT is `+Z` rotation)

use crate::cmath::{cos, pow, sin, sqrt};

const MAX_DELTA_TIME: f32 = 0.025;
const SUBSTEPS: usize = 4;
const HALF_PI: f32 = core::f32::consts::FRAC_PI_2;
const INERTIA_POW: f32 = 0.45;
const INERTIA_SCALE: f32 = 0.068;
const DRIFT_K: f32 = 140.0;
const DRIFT_ZETA: f32 = 0.95;
const SLEEP_EPS: f32 = 1.0e-6;
const SHAKE_MIN: f32 = 0.10;
const UNSHOULDERED_ELASTIC: (f32, f32) = (0.06, 0.18);
const SHOULDERED_ELASTIC: (f32, f32) = (0.01, 0.06);
const LIN_VEL_KNEE: f32 = 2.8;
const ANG_VEL_KNEE: f32 = 6.0;
const GLOBAL_IMPULSE_SCALE: f32 = 0.80;
const STAGE1_RAMP_S: f32 = 0.015;
const STAGE2_RAMP_S: f32 = 0.012;
const RETURN_RAMP_S: f32 = 0.016;
const RAPID_WINDOW_S: f32 = 0.35;
const MAX_PENDING_IMPULSES: usize = 9;

/// Holding posture matching VR three `VR` profiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum HoldMode {
    OneHanded = 0,
    TwoHanded = 1,
    Stocked = 2,
}

/// Mechanical action cycling behavior driving multi-stage recoil timing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ActionType {
    /// Reciprocating pistol slide: 65% ballistic crack @ 0 ms, 35% rear-stop whip @ 12 ms, gated return @ 44 ms.
    Slide = 0,
    /// Reciprocating rifle/SMG/auto-shotgun bolt: 72% @ 0 ms, 28% rear-impact @ 15 ms, gated return @ 52 ms.
    Bolt = 1,
    /// Fixed-breech revolver / pump / break-action: 100% immediate ballistic impulse, zero fake slide-return kick.
    Fixed = 2,
}

/// Grip spring-damper profile with decoupled translational vs. rotational hand/shoulder mass coupling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecoilProfile {
    pub linear_force: f32,
    pub linear_springiness: f32,
    pub angular_force: f32,
    pub angular_springiness: f32,
    pub body_mass_lin_kg: f32,
    pub body_mass_ang_kg: f32,
}

pub const PROFILE_ONE_HANDED: RecoilProfile = RecoilProfile {
    linear_force: 1950.0,
    linear_springiness: 0.10,
    angular_force: 13.0,
    angular_springiness: 0.16,
    body_mass_lin_kg: 0.50,
    body_mass_ang_kg: 0.28,
};

pub const PROFILE_TWO_HANDED: RecoilProfile = RecoilProfile {
    linear_force: 3000.0,
    linear_springiness: 0.11,
    angular_force: 24.5,
    angular_springiness: 0.17,
    body_mass_lin_kg: 1.00,
    body_mass_ang_kg: 0.62,
};

pub const PROFILE_STOCKED: RecoilProfile = RecoilProfile {
    linear_force: 4400.0,
    linear_springiness: 0.14,
    angular_force: 49.0,
    angular_springiness: 0.15,
    body_mass_lin_kg: 2.80,
    body_mass_ang_kg: 1.50,
};

impl HoldMode {
    #[inline]
    pub const fn profile(self) -> RecoilProfile {
        match self {
            HoldMode::OneHanded => PROFILE_ONE_HANDED,
            HoldMode::TwoHanded => PROFILE_TWO_HANDED,
            HoldMode::Stocked => PROFILE_STOCKED,
        }
    }
}

/// Physical firearm recoil properties mapped from a Cyberpunk weapon family to its real-world / VR archetype.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeaponBallistics {
    pub family: &'static str,
    pub recoil_ref: &'static str,
    /// Unloaded+loaded weapon mass in kg.
    pub mass_kg: f32,
    /// Ballistic impulse `J = m_bullet*v_muzzle + m_gas*v_gas` in N*s.
    pub impulse_ns: f32,
    /// Bore axis height above wrist pivot when unshouldered (m).
    pub bore_height_m: f32,
    /// Bore axis height above shoulder stock weld when stocked (m).
    pub stock_bore_height_m: f32,
    /// Principal unit-mass moments of inertia `[I_pitch(X), I_roll(Y), I_yaw(Z)]` in m^2.
    pub inertia_no_mass: [f32; 3],
    /// Whether this weapon has a usable shoulder stock.
    pub has_stock: bool,
    /// Distance from trigger wrist back along `-Y` to buttstock pad (m), 0 if stockless.
    pub stock_len_m: f32,
    /// Organic horizontal yaw perturbation fraction per shot.
    pub yaw_jitter: f32,
    /// Rifling / grip roll torque factor.
    pub roll_twist: f32,
    /// Reciprocating action class for multi-stage recoil timing.
    pub action: ActionType,
    /// Fine per-weapon scale factor (1.0 default).
    pub recoil_factor: f32,
}

macro_rules! wpn {
    ($fam:expr, $ref_:expr, $m:expr, $j:expr, $bh:expr, $sbh:expr, [$ix:expr, $iy:expr, $iz:expr], $stock:expr, $slen:expr, $yaw:expr, $roll:expr, $act:expr) => {
        WeaponBallistics {
            family: $fam,
            recoil_ref: $ref_,
            mass_kg: $m,
            impulse_ns: $j,
            bore_height_m: $bh,
            stock_bore_height_m: $sbh,
            inertia_no_mass: [$ix, $iy, $iz],
            has_stock: $stock,
            stock_len_m: $slen,
            yaw_jitter: $yaw,
            roll_twist: $roll,
            action: $act,
            recoil_factor: 1.0,
        }
    };
}

/// Complete table of Cyberpunk 2077 + Phantom Liberty weapon families calibrated against real-world POV firing footage
/// (Hudson H9, HK MK23, SIG P226, Wildey .475, AK/M4/12ga) and VR ballistic archetypes.
pub const WEAPON_TABLE: &[WeaponBallistics] = &[
    // --- Handguns ---
    // Unity: Hudson H9 low-bore heavy steel front frame (crisp 12.5 deg 2H / 20 deg 1H vertical snap @ 22-33 ms)
    wpn!("unity",         "Hudson H9 / HK USP / M1911 (.45/9mm)", 1.08,  3.7, 0.046, 0.046, [0.0044, 0.0014, 0.0044], false, 0.00, 0.13, 0.24, ActionType::Slide),
    // Liberty: HK MK23 / M1911 (.45 ACP, deeper punch & snappier flip)
    wpn!("liberty",       "HK MK23 / M1911 (.45 ACP)",             1.20,  4.7, 0.050, 0.050, [0.0049, 0.0015, 0.0049], false, 0.00, 0.14, 0.27, ActionType::Slide),
    // Arasaka Tamayura: SIG P226 / Walther PPK higher-bore classic DA/SA pistol
    wpn!("tamayura",      "Walther PPK / PM + Hudson H9 (9mm)",    0.96,  3.6, 0.055, 0.055, [0.0042, 0.0013, 0.0042], false, 0.00, 0.13, 0.24, ActionType::Slide),
    // Tsunami Nue: IWI Jericho 941 / CZ 75 / .45-10mm heavy steel slide
    wpn!("nue",           "IWI Jericho 941 / CZ 75 / Deagle",      1.35,  6.2, 0.052, 0.052, [0.0056, 0.0017, 0.0056], false, 0.00, 0.15, 0.30, ActionType::Slide),
    // Militech M-10AF Lexington: weighted front-shroud compensated full-auto 9mm machine pistol (Beretta 93R / Steyr TMP)
    // Low inline bore axis and damped slide kick keep 480-650 RPM full-auto flat, crisp, and sight-trackable.
    wpn!("lexington",     "Beretta 93R / Steyr TMP / B&T MP9 (9mm Auto)", 1.12, 2.05, 0.032, 0.032, [0.0049, 0.0016, 0.0049], false, 0.00, 0.09, 0.13, ActionType::Slide),
    // Malorian Arms 3516: Wildey .475 Magnum / AMT AutoMag / Desert Eagle hand cannon
    wpn!("silverhand",    "Wildey Hunter / AMT AutoMag / Deagle",  1.95, 11.8, 0.064, 0.064, [0.0086, 0.0024, 0.0086], false, 0.00, 0.17, 0.38, ActionType::Slide),
    // Arasaka JKE-12 Kenshin: HK VP70 / Tech Burst
    wpn!("kenshin",       "H&K VP70 / Tech Burst (9mm)",           0.98,  3.4, 0.050, 0.050, [0.0043, 0.0014, 0.0043], false, 0.00, 0.13, 0.24, ActionType::Slide),
    // Militech M-76e Omaha: Steyr GB / H&K P7 gas-delayed low-bore
    wpn!("omaha",         "Steyr GB / H&K P7 (9mm Tech)",          1.05,  3.5, 0.047, 0.047, [0.0045, 0.0014, 0.0045], false, 0.00, 0.13, 0.24, ActionType::Slide),
    // Militech Ticon / Pariah / Scorch: 3-round high-speed burst tech pistol (calibrated per-round so full burst stays controllable)
    wpn!("ticon",         "Militech Ticon Burst Tech",             1.12,  2.40, 0.046, 0.046, [0.0047, 0.0014, 0.0047], false, 0.00, 0.10, 0.16, ActionType::Slide),
    wpn!("grit",          "Compact Auto Pistol (9mm)",             0.86,  3.2, 0.051, 0.051, [0.0040, 0.0013, 0.0040], false, 0.00, 0.15, 0.25, ActionType::Slide),
    // Budget Arms Slaught-O-Matic: lightweight disposable blowback
    wpn!("slaughtomatic", "FP-45 Liberator / Hi-Point (.380)",     0.65,  2.8, 0.056, 0.056, [0.0036, 0.0012, 0.0036], false, 0.00, 0.20, 0.26, ActionType::Slide),
    // Kang Tao Chao / Arasaka Yukimura / Kappa: Gyrojet mini-rocket smart pistols (ultra-low crisp pop)
    wpn!("chao",          "Gyrojet / Smart Pistol",                0.78,  0.62, 0.036, 0.036, [0.0040, 0.0013, 0.0040], false, 0.00, 0.05, 0.07, ActionType::Fixed),
    wpn!("yukimura",      "Gyrojet / Smart Pistol",                0.82,  0.68, 0.036, 0.036, [0.0041, 0.0013, 0.0041], false, 0.00, 0.05, 0.08, ActionType::Slide),
    wpn!("kappa",         "Gyrojet / Smart Pistol",                0.80,  0.70, 0.036, 0.036, [0.0040, 0.0013, 0.0040], false, 0.00, 0.05, 0.08, ActionType::Fixed),
    wpn!("toygun",        "Light Polymer Pistol",                  0.55,  1.1, 0.042, 0.042, [0.0036, 0.0011, 0.0036], false, 0.00, 0.08, 0.10, ActionType::Slide),

    // --- Revolvers (Fixed breech: 100% immediate crack, zero fake slide return) ---
    // Malorian Overture: Chiappa Rhino / Mateba 6 Unica (6-o'clock bottom chamber inline with wrist -> strong straight-back punch, minimal vertical flip!)
    wpn!("overture",      "Chiappa Rhino / Mateba 6 Unica (.44)",  1.42,  8.4, 0.015, 0.015, [0.0068, 0.0019, 0.0068], false, 0.00, 0.14, 0.24, ActionType::Fixed),
    // Darra Polytechnic DR-5 Nova: Colt Python / S&W Model 29 (high bore -> dramatic vertical magnum whip!)
    wpn!("nova",          "Colt Python / S&W Model 29 (.44 Mag)",  1.38,  8.0, 0.060, 0.060, [0.0068, 0.0019, 0.0068], false, 0.00, 0.17, 0.35, ActionType::Fixed),
    // Techtronika RT-46 Burya: S&W Model 500 handheld railgun cannon
    wpn!("burya",         "MTs-255 / S&W Model 500 Railgun",       2.05, 14.5, 0.064, 0.064, [0.0098, 0.0026, 0.0098], false, 0.00, 0.20, 0.42, ActionType::Fixed),
    // Darra Polytechnic DR-12 Quasar: Mateba MTR-8 tech revolver
    wpn!("quasar",        "Mateba MTR-8 Tech Revolver",            1.58,  6.0, 0.048, 0.048, [0.0074, 0.0020, 0.0074], false, 0.00, 0.14, 0.25, ActionType::Fixed),
    wpn!("metel",         "Heavy Magnum (.454 Casull)",            1.65, 10.8, 0.062, 0.062, [0.0080, 0.0022, 0.0080], false, 0.00, 0.18, 0.38, ActionType::Fixed),

    // --- Submachine Guns ---
    // Militech M221 Saratoga: KRISS Vector Super-V (ultra-low bore, super controllable stocked)
    wpn!("saratoga",      "KRISS Vector / HK UMP45 / P90",         2.65,  3.6, 0.034, 0.020, [0.0135, 0.0030, 0.0135], true,  0.24, 0.14, 0.16, ActionType::Bolt),
    wpn!("shingen",       "FN P90 / HK MP7 (Smart)",               2.40,  3.0, 0.040, 0.022, [0.0120, 0.0028, 0.0120], true,  0.23, 0.12, 0.15, ActionType::Bolt),
    wpn!("shigure",       "HK MP5K / B&T MP9 (9mm)",               1.95,  3.5, 0.044, 0.026, [0.0102, 0.0025, 0.0102], true,  0.20, 0.16, 0.18, ActionType::Bolt),
    wpn!("pulsar",        "PP-19 Bizon / Calico M960 (9mm)",       2.45,  3.6, 0.044, 0.026, [0.0128, 0.0028, 0.0128], true,  0.23, 0.16, 0.18, ActionType::Bolt),
    wpn!("guillotine",    "MAC-10 / Ingram / TEC-9 (.45)",         2.25,  4.6, 0.052, 0.034, [0.0115, 0.0028, 0.0115], false, 0.00, 0.24, 0.26, ActionType::Bolt),
    wpn!("dian",          "Steyr AUG Para / OICW Bullpup",         2.35,  2.9, 0.042, 0.024, [0.0115, 0.0027, 0.0115], true,  0.21, 0.12, 0.15, ActionType::Bolt),
    wpn!("warden",        "CZ Scorpion EVO 3 / SIG MPX (9mm)",     2.55,  3.6, 0.042, 0.024, [0.0132, 0.0030, 0.0132], true,  0.24, 0.14, 0.17, ActionType::Bolt),
    wpn!("senkoh",        "FN P90 Tech (5.7x28mm)",                2.50,  3.2, 0.042, 0.023, [0.0125, 0.0030, 0.0125], true,  0.22, 0.13, 0.16, ActionType::Bolt),
    wpn!("erebus",        "FN P90 / Blackwall Tactical",           2.70,  4.2, 0.044, 0.025, [0.0138, 0.0032, 0.0138], true,  0.24, 0.16, 0.20, ActionType::Bolt),

    // --- Assault Rifles & Carbines ---
    // Militech M-251s Ajax: AK-12 / SCAR-L (crisp 1.6 deg STK / 5.0 deg 2H / 7.1 deg 1H)
    wpn!("ajax",          "AK-12 / AK-74M / FN SCAR-L (5.45/5.56)",3.35,  6.8, 0.052, 0.028, [0.0185, 0.0038, 0.0185], true,  0.28, 0.17, 0.19, ActionType::Bolt),
    wpn!("copperhead",    "IMI Galil / M4A1 / SIG SG 550 (5.56)",  3.20,  6.2, 0.050, 0.026, [0.0175, 0.0035, 0.0175], true,  0.27, 0.16, 0.18, ActionType::Bolt),
    wpn!("masamune",      "FAMAS / H&K G11 Burst (5.56mm)",        3.50,  6.0, 0.048, 0.025, [0.0190, 0.0038, 0.0190], true,  0.27, 0.14, 0.16, ActionType::Bolt),
    wpn!("nowaki",        "Howa Type 89 / H&K G36 (5.56mm)",       3.40,  6.3, 0.051, 0.027, [0.0188, 0.0037, 0.0188], true,  0.28, 0.15, 0.18, ActionType::Bolt),
    // Darra Polytechnic DA8 Umbra: AKM 7.62x39 (snappier heavier kick)
    wpn!("umbra",         "AKM / VSS Vintorez / AS Val (7.62x39)", 3.15,  8.5, 0.058, 0.034, [0.0175, 0.0036, 0.0175], true,  0.26, 0.22, 0.23, ActionType::Bolt),
    wpn!("hercules",      "FN F2000 / Steyr AUG Bullpup (5.56)",   3.85,  6.2, 0.048, 0.024, [0.0205, 0.0040, 0.0205], true,  0.27, 0.13, 0.17, ActionType::Bolt),
    wpn!("kyubi",         "SCAR-H / M14 DMR (7.62x51mm)",          3.85, 11.2, 0.056, 0.032, [0.0225, 0.0044, 0.0225], true,  0.30, 0.15, 0.20, ActionType::Bolt),
    wpn!("sidewinder",    "M4A1 Smart (5.56mm)",                   3.20,  4.9, 0.048, 0.024, [0.0180, 0.0036, 0.0180], true,  0.27, 0.12, 0.15, ActionType::Bolt),

    // --- Light & Heavy Machine Guns ---
    wpn!("defender",      "M249 SAW (5.56mm)",                     7.00,  6.8, 0.054, 0.030, [0.0360, 0.0078, 0.0360], true,  0.30, 0.20, 0.18, ActionType::Bolt),
    wpn!("ma70",          "PKM / M240 (7.62x51mm)",                8.20, 10.6, 0.056, 0.032, [0.0410, 0.0086, 0.0410], true,  0.30, 0.22, 0.20, ActionType::Bolt),
    wpn!("hmg",           "M2 Browning / XM556 Microgun (.50)",   14.50, 20.5, 0.058, 0.038, [0.0580, 0.0130, 0.0580], false, 0.00, 0.24, 0.22, ActionType::Bolt),

    // --- Precision & Sniper Rifles ---
    wpn!("achilles",      "M24A1 Tech (.308)",                     4.20, 11.2, 0.054, 0.030, [0.0250, 0.0048, 0.0250], true,  0.30, 0.13, 0.18, ActionType::Bolt),
    wpn!("sor22",         "M14 EBR / FN FAL (7.62x51mm)",          4.45, 12.4, 0.056, 0.032, [0.0270, 0.0050, 0.0270], true,  0.31, 0.15, 0.20, ActionType::Bolt),
    wpn!("kolac",         "M24A2 (.308 Heavy)",                    4.40, 14.0, 0.058, 0.034, [0.0280, 0.0052, 0.0280], true,  0.31, 0.14, 0.20, ActionType::Bolt),
    wpn!("ashura",        "M24A1 Smart",                           5.20, 12.2, 0.054, 0.030, [0.0305, 0.0056, 0.0305], true,  0.32, 0.11, 0.16, ActionType::Bolt),
    wpn!("nekomata",      "M24A2 Rail (.338)",                     6.50, 20.5, 0.058, 0.035, [0.0360, 0.0064, 0.0360], true,  0.32, 0.12, 0.20, ActionType::Bolt),
    wpn!("rasetsu",       "Heavy Tech Sniper (.338+)",             7.50, 23.0, 0.058, 0.035, [0.0400, 0.0068, 0.0400], true,  0.33, 0.12, 0.20, ActionType::Bolt),
    wpn!("osprey",        "Auto Anti-Materiel Sniper",             8.50, 24.5, 0.060, 0.036, [0.0430, 0.0072, 0.0430], true,  0.33, 0.14, 0.22, ActionType::Bolt),
    wpn!("grad",          "OSV-96 / PTRD-41 / Barrett M82 (.50)", 11.20, 30.0, 0.060, 0.038, [0.0520, 0.0085, 0.0520], true,  0.34, 0.12, 0.22, ActionType::Bolt),

    // --- Shotguns ---
    wpn!("carnage",       "KS-23 (4-Gauge) / Remington 870",       4.40, 25.0, 0.062, 0.044, [0.0270, 0.0052, 0.0270], true,  0.30, 0.22, 0.32, ActionType::Fixed),
    wpn!("tactician",     "Benelli M4 Super 90 / Mossberg 590",    3.65, 17.5, 0.058, 0.036, [0.0225, 0.0044, 0.0225], true,  0.29, 0.17, 0.24, ActionType::Bolt),
    wpn!("igla",          "IZh-43 / TOZ-66 Double (12ga)",         3.30, 19.5, 0.060, 0.040, [0.0215, 0.0042, 0.0215], true,  0.28, 0.20, 0.28, ActionType::Fixed),
    wpn!("testera",       "IZh-43 / TOZ-66 Sawed-Off (12ga)",      3.10, 22.0, 0.060, 0.040, [0.0205, 0.0040, 0.0205], true,  0.27, 0.21, 0.30, ActionType::Fixed),
    wpn!("satara",        "DP-12 / Double-Barrel Gauss (12ga)",    4.25, 21.0, 0.060, 0.038, [0.0255, 0.0048, 0.0255], true,  0.29, 0.18, 0.26, ActionType::Fixed),
    wpn!("zhuo",          "Pancor Jackhammer / IWI Tavor TS12",    4.20, 14.5, 0.054, 0.032, [0.0245, 0.0046, 0.0245], true,  0.28, 0.16, 0.20, ActionType::Bolt),
    wpn!("crusher",       "USAS12 / M1014 Semi (12ga)",            3.75, 16.0, 0.056, 0.035, [0.0230, 0.0044, 0.0230], true,  0.29, 0.18, 0.24, ActionType::Bolt),
    wpn!("pozhar",        "USAS12 Auto (12ga)",                    3.90, 15.2, 0.055, 0.034, [0.0235, 0.0045, 0.0235], true,  0.29, 0.20, 0.24, ActionType::Bolt),
    wpn!("palica",        "Smart Pump Shotgun (12ga)",             3.60, 14.0, 0.054, 0.032, [0.0225, 0.0043, 0.0225], true,  0.28, 0.16, 0.22, ActionType::Fixed),
    wpn!("buck",          "Stakeout Pump (12ga)",                  2.80, 17.0, 0.058, 0.038, [0.0185, 0.0038, 0.0185], false, 0.00, 0.22, 0.28, ActionType::Fixed),

    // --- Ordnance / Misc ---
    wpn!("rocketlauncher","Ordnance Launcher",                     6.50, 26.0, 0.056, 0.036, [0.0360, 0.0072, 0.0360], true,  0.30, 0.14, 0.18, ActionType::Fixed),
    wpn!("cpo",           "Heavy Shotgun",                         3.60, 15.5, 0.056, 0.035, [0.0230, 0.0044, 0.0230], true,  0.28, 0.18, 0.24, ActionType::Bolt),
];

const FALLBACK_PISTOL: WeaponBallistics =
    wpn!("pistol_default", "G17Gen3 (9mm)", 1.00, 3.6, 0.050, 0.050, [0.0044, 0.0014, 0.0044], false, 0.0, 0.14, 0.25, ActionType::Slide);
const FALLBACK_RIFLE: WeaponBallistics =
    wpn!("rifle_default", "M4A1 (5.56x45mm)", 3.20, 6.6, 0.051, 0.027, [0.0180, 0.0036, 0.0180], true, 0.27, 0.17, 0.20, ActionType::Bolt);
const FALLBACK_SHOTGUN: WeaponBallistics =
    wpn!("shotgun_default", "Model37 Pump (12ga)", 3.50, 17.5, 0.058, 0.036, [0.0225, 0.0044, 0.0225], true, 0.29, 0.18, 0.26, ActionType::Fixed);
const FALLBACK_SNIPER: WeaponBallistics =
    wpn!("sniper_default", "M24A1 (.308)", 5.00, 15.0, 0.056, 0.032, [0.0295, 0.0054, 0.0295], true, 0.31, 0.13, 0.20, ActionType::Bolt);

/// Resolve a weapon's ballistic profile from its lower-case family/record name and Cyberpunk class
/// (`1` handgun/revolver, `2` rifle/SMG/LMG, `3` shotgun, `4` sniper/precision).
pub fn lookup_ballistics(family: &str, weapon_class: i32) -> WeaponBallistics {
    if !family.is_empty() {
        let mut best: Option<WeaponBallistics> = None;
        let mut best_len = 0usize;
        for &w in WEAPON_TABLE {
            if family == w.family {
                return w;
            }
            if w.family.len() > best_len && contains_ascii_ci(family, w.family) {
                best = Some(w);
                best_len = w.family.len();
            }
        }
        if let Some(w) = best {
            return w;
        }
    }
    match weapon_class {
        1 => FALLBACK_PISTOL,
        2 => FALLBACK_RIFLE,
        3 => FALLBACK_SHOTGUN,
        4 => FALLBACK_SNIPER,
        _ => FALLBACK_PISTOL,
    }
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return false;
    }
    for i in 0..=(h.len() - n.len()) {
        let mut ok = true;
        for j in 0..n.len() {
            if h[i + j].to_ascii_lowercase() != n[j].to_ascii_lowercase() {
                ok = false;
                break;
            }
        }
        if ok {
            return true;
        }
    }
    false
}

/// Velocity-Verlet 3D vector integrator matching `VR`.
#[derive(Clone, Copy, Debug, Default)]
struct Verlet3 {
    pos: [f32; 3],
    vel: [f32; 3],
    acc: [f32; 3],
}

impl Verlet3 {
    #[inline]
    fn predict_pos(&self, dt: f32) -> [f32; 3] {
        let h = 0.5 * dt * dt;
        [
            self.pos[0] + self.vel[0] * dt + self.acc[0] * h,
            self.pos[1] + self.vel[1] * dt + self.acc[1] * h,
            self.pos[2] + self.vel[2] * dt + self.acc[2] * h,
        ]
    }
    #[inline]
    fn predict_vel(&self, dt: f32) -> [f32; 3] {
        [
            self.vel[0] + self.acc[0] * dt,
            self.vel[1] + self.acc[1] * dt,
            self.vel[2] + self.acc[2] * dt,
        ]
    }
    #[inline]
    fn update(&mut self, dt: f32, new_acc: [f32; 3]) {
        let h = 0.5 * dt * dt;
        for i in 0..3 {
            let a = if new_acc[i].is_finite() { new_acc[i] } else { 0.0 };
            self.pos[i] += self.vel[i] * dt + self.acc[i] * h;
            self.vel[i] += 0.5 * (self.acc[i] + a) * dt;
            self.acc[i] = a;
        }
    }
}

/// Scheduled substep-resolution finite-duration mechanical impulse pulse (smooth ballistic burn,
/// slide/bolt rear stop, or gated battery return).
#[derive(Clone, Copy, Debug, Default)]
struct PendingImpulse {
    active: bool,
    /// When `true`, only injects while `ang.pos[0] > 0.03 rad` (battery return snap, prevents downward nose-dip).
    gated_return: bool,
    /// Delay before pulse starts (s).
    delay: f32,
    /// Total duration over which `dv` / `dw` are smoothly distributed (s).
    duration: f32,
    /// Remaining pulse duration (s).
    remaining: f32,
    dv: [f32; 3],
    dw: [f32; 3],
}

#[inline]
fn v3_len_sq(v: [f32; 3]) -> f32 {
    v[0] * v[0] + v[1] * v[1] + v[2] * v[2]
}

#[inline]
fn v3_len(v: [f32; 3]) -> f32 {
    sqrt(v3_len_sq(v))
}

/// Slope-1 soft velocity saturation: `lim_{m->0} f(m)/m = 1.0` (preserves crisp return damping),
/// while smoothly yielding above `v_knee` so explosive outbound impulses produce a sharp snap.
#[inline]
fn soft_vel(v: [f32; 3], v_knee: f32) -> [f32; 3] {
    let m = v3_len(v);
    if m <= 1.0e-9 {
        return [0.0; 3];
    }
    let eff = v_knee * (sqrt(1.0 + 2.0 * m / v_knee) - 1.0);
    let s = eff / m;
    [v[0] * s, v[1] * s, v[2] * s]
}

/// Closed-form VR spring stiffness `k` and damping `c` from `(force, springiness, mass)`.
#[inline]
fn solve_spring_kc(force: f32, springiness: f32, mass: f32) -> (f32, f32) {
    let sp = springiness.clamp(0.0, 0.999);
    let zeta = (1.0 - sp).clamp(0.0, 1.0);
    let f_eff = if sp > 0.0 && sp < 1.0 && zeta > 1.0e-5 { force / zeta } else { force };
    let d = 2.0 * zeta;
    let d2m = d * d * mass;
    let k = (f_eff + 0.5 * d2m - 0.5 * d * sqrt((mass * (4.0 * f_eff + d2m)).max(0.0))).max(0.0);
    let c = d * sqrt((mass * k).max(0.0));
    (k, c)
}

/// Deterministic organic PRNG in `[-1, 1]` from shot counter + channel.
#[inline]
fn shot_noise(shot: u32, salt: u32) -> f32 {
    let mut x = shot.wrapping_mul(0x9E37_79B9).wrapping_add(salt.wrapping_mul(0x85EB_CA6B));
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    ((x & 0x00FF_FFFF) as f32 / 8_388_608.0) - 1.0
}

/// Full 3D firearm recoil simulator instance (one per active firearm hand; never affects VR camera).
#[derive(Clone, Copy, Debug)]
pub struct WeaponRecoilSim {
    lin: Verlet3,
    ang: Verlet3,
    drift_lin: Verlet3,
    drift_ang: Verlet3,
    shake: f32,
    shake_time: f32,
    asleep: bool,
    shot_count: u32,
    last_mass_ang: f32,
    last_inertia_no_mass: [f32; 3],
    /// Seconds elapsed since previous shot (advances even while asleep so isolated shots keep `rapid_heat == 0`).
    time_since_shot: f32,
    /// Rapid-fire burst climb gate in `[0.0, 1.0]`: `0` on isolated shots (zero drift tail), climbs on bursts.
    rapid_heat: f32,
    /// Substep-resolution queue for secondary slide/bolt impact and gated forward battery return.
    pending: [PendingImpulse; MAX_PENDING_IMPULSES],
}

impl Default for WeaponRecoilSim {
    fn default() -> Self {
        Self::new()
    }
}

impl WeaponRecoilSim {
    pub const fn new() -> Self {
        const EMPTY_IMP: PendingImpulse = PendingImpulse {
            active: false,
            gated_return: false,
            delay: 0.0,
            duration: 0.0,
            remaining: 0.0,
            dv: [0.0; 3],
            dw: [0.0; 3],
        };
        Self {
            lin: Verlet3 { pos: [0.0; 3], vel: [0.0; 3], acc: [0.0; 3] },
            ang: Verlet3 { pos: [0.0; 3], vel: [0.0; 3], acc: [0.0; 3] },
            drift_lin: Verlet3 { pos: [0.0; 3], vel: [0.0; 3], acc: [0.0; 3] },
            drift_ang: Verlet3 { pos: [0.0; 3], vel: [0.0; 3], acc: [0.0; 3] },
            shake: 0.0,
            shake_time: 0.0,
            asleep: true,
            shot_count: 0,
            last_mass_ang: 1.4,
            last_inertia_no_mass: [0.005, 0.0015, 0.005],
            time_since_shot: 10.0,
            rapid_heat: 0.0,
            pending: [EMPTY_IMP; MAX_PENDING_IMPULSES],
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn is_asleep(&self) -> bool {
        self.asleep
    }

    fn queue_impulse(&mut self, delay: f32, duration: f32, gated_return: bool, dv: [f32; 3], dw: [f32; 3]) {
        // Fill first inactive slot, or replace the soonest-finishing slot if full.
        let mut slot = 0usize;
        let mut min_t = f32::MAX;
        for i in 0..MAX_PENDING_IMPULSES {
            if !self.pending[i].active {
                slot = i;
                break;
            }
            let rem_tot = self.pending[i].delay.max(0.0) + self.pending[i].remaining;
            if rem_tot < min_t {
                min_t = rem_tot;
                slot = i;
            }
        }
        let dur = duration.max(1.0e-4);
        self.pending[slot] = PendingImpulse {
            active: true,
            gated_return,
            delay: delay.max(0.0),
            duration: dur,
            remaining: dur,
            dv,
            dw,
        };
    }

    /// Inject one fired round's ballistic impulse with smooth finite-duration multi-stage action timing (`Slide`, `Bolt`, `Fixed`).
    /// `scale` combines user `xrRecoilScale` and installed attachment recoil multiplier.
    pub fn add_shot(&mut self, wpn: &WeaponBallistics, mode: HoldMode, scale: f32) {
        let j = wpn.impulse_ns * wpn.recoil_factor * GLOBAL_IMPULSE_SCALE * scale.clamp(0.0, 3.0);
        if j <= 1.0e-5 {
            return;
        }
        let prof = mode.profile();
        let m_lin = (wpn.mass_kg + prof.body_mass_lin_kg).max(0.2);
        let m_ang = (wpn.mass_kg + prof.body_mass_ang_kg).max(0.2);
        let stocked = mode == HoldMode::Stocked;
        let h = if stocked { wpn.stock_bore_height_m } else { wpn.bore_height_m };

        // Rapid-fire climb gate: isolated shots (`dt >= 0.35 s`) keep `rapid_heat = 0` so single-shot return has zero drift tail.
        if self.shot_count > 0 && self.time_since_shot < RAPID_WINDOW_S {
            self.rapid_heat = (self.rapid_heat + 0.55).min(1.0);
        } else {
            self.rapid_heat = 0.0;
        }
        self.time_since_shot = 0.0;

        self.shot_count = self.shot_count.wrapping_add(1);
        let r_yaw = shot_noise(self.shot_count, 1);
        let r_roll = shot_noise(self.shot_count, 2);

        let dv_raw = j / m_lin;
        let i_phys = [
            (m_ang * wpn.inertia_no_mass[0]).max(1.0e-4),
            (m_ang * wpn.inertia_no_mass[1]).max(1.0e-4),
            (m_ang * wpn.inertia_no_mass[2]).max(1.0e-4),
        ];

        // Bore lever r = (0, 0, h) crossed with recoil impulse along -Y gives +X pitch (muzzle UP)
        // plus organic yaw perturbation (+Z) and rifling/grip roll twist (+Y).
        let dw_x = (h * j) / i_phys[0];
        let dw_y = (wpn.roll_twist * (1.0 + 0.35 * r_roll) * j * 0.015) / i_phys[1];
        let dw_z = (wpn.yaw_jitter * r_yaw * h * j) / i_phys[2];
        let dw_mag = v3_len([dw_x, dw_y, dw_z]);

        // Energy split: higher muzzle whip channels impulse out of straight-back shove into sharp upward rotation.
        let rot_frac = ((h * dw_mag) / dv_raw.max(1.0e-5)).clamp(0.0, 0.70);
        let dv_tot = dv_raw * (1.0 - 0.72 * rot_frac);
        let dv_lat = dv_tot * wpn.yaw_jitter * 0.25 * r_yaw;
        let dv_up = if stocked { 0.0 } else { dv_tot * 0.22 };

        let (f0, f1, t1, t_ret, ret_lin, ret_ang) = match wpn.action {
            ActionType::Slide => (0.65f32, 0.35f32, 0.014f32, 0.048f32, 0.07f32, 0.08f32),
            ActionType::Bolt => (0.72f32, 0.28f32, 0.017f32, 0.056f32, 0.06f32, 0.06f32),
            ActionType::Fixed => (1.00f32, 0.00f32, 0.000f32, 0.000f32, 0.00f32, 0.00f32),
        };

        // Stage 1: Smooth finite-duration ballistic burn over STAGE1_RAMP_S (15 ms, removes 1-frame Dirac harshness).
        self.queue_impulse(
            0.0,
            STAGE1_RAMP_S,
            false,
            [f0 * dv_lat, -f0 * dv_tot, f0 * dv_up],
            [f0 * dw_x, f0 * dw_y, f0 * dw_z],
        );

        // Stage 2: Reciprocating slide/bolt rear-stop impact (substep-timed & smoothly ramped for FPS invariance).
        if f1 > 0.0 {
            self.queue_impulse(
                t1,
                STAGE2_RAMP_S,
                false,
                [f1 * dv_lat, -f1 * dv_tot, f1 * dv_up],
                [f1 * dw_x, f1 * dw_y, f1 * dw_z],
            );
        }

        // Stage 3: Gated forward battery-return assist (smoothly settles sights onto target without downward over-dip).
        if t_ret > 0.0 {
            self.queue_impulse(
                t_ret,
                RETURN_RAMP_S,
                true,
                [0.0, ret_lin * dv_tot, 0.0],
                [-ret_ang * dw_x, 0.0, 0.0],
            );
        }

        self.shake = (self.shake + j).min(40.0);
        self.last_mass_ang = m_ang;
        self.last_inertia_no_mass = wpn.inertia_no_mass;
        self.asleep = false;
    }

    /// High-frequency tactile receiver vibration, in radians.
    fn shake_rotation_vec(&self) -> [f32; 3] {
        if self.shake <= 1.0e-4 {
            return [0.0; 3];
        }
        let amp = 0.0050 * self.shake / (1.0 + 0.14 * self.shake);
        let mut out = [0.0f32; 3];
        for i in 0..3 {
            let inertia = (self.last_mass_ang * self.last_inertia_no_mass[i]).max(1.0e-4);
            let phase = (self.shake_time * 8.0) / sqrt(inertia) + i as f32 * 1.7;
            let wave = 0.65 * sin(phase) + 0.35 * cos(phase * 2.17 + 0.9);
            out[i] = wave * amp;
        }
        out
    }

    /// Advance the 4-substep Verlet recoil solver by `dt` seconds.
    /// `posture` in `[0.0, 1.0]` reflects aim alignment (1.0 = square forward).
    pub fn step(&mut self, dt: f32, wpn: &WeaponBallistics, mode: HoldMode, posture: f32) {
        if dt <= 0.0 || !dt.is_finite() {
            return;
        }
        // Always advance shot timer & cool burst heat even while asleep so isolated shots stay drift-free.
        self.time_since_shot = (self.time_since_shot + dt).min(10.0);
        self.rapid_heat = (self.rapid_heat - 1.8 * dt).max(0.0);
        if self.asleep {
            return;
        }

        let prof = mode.profile();
        let m_lin = (wpn.mass_kg + prof.body_mass_lin_kg).max(0.2);
        let m_ang = (wpn.mass_kg + prof.body_mass_ang_kg).max(0.2);
        self.last_mass_ang = m_ang;
        self.last_inertia_no_mass = wpn.inertia_no_mass;
        let stocked = mode == HoldMode::Stocked;

        // Posture modulation (stocked ignores posture attenuation and stays at 1.0).
        let p = if stocked { 1.0 } else { posture.clamp(0.0, 1.0) };
        let posture_force = 0.4 + 0.6 * p;
        let lin_spr_soft = 1.0 - (1.0 - prof.linear_springiness) * (1.0 - prof.linear_springiness);
        let ang_spr_soft = 1.0 - (1.0 - prof.angular_springiness) * (1.0 - prof.angular_springiness);
        let lin_spr = lin_spr_soft + (prof.linear_springiness - lin_spr_soft) * p;
        let ang_spr = ang_spr_soft + (prof.angular_springiness - ang_spr_soft) * p;

        let (k_lin, c_lin) = solve_spring_kc(prof.linear_force * posture_force, lin_spr, m_lin);

        // Compressed spring inertia: keeps pistols snappy (~48-56 rad/s) while preserving heavy rifle/sniper feel.
        let mut i_spr = [0.0f32; 3];
        let mut k_ang = [0.0f32; 3];
        let mut c_ang = [0.0f32; 3];
        for i in 0..3 {
            i_spr[i] = (m_ang * pow(wpn.inertia_no_mass[i].max(1.0e-5), INERTIA_POW) * INERTIA_SCALE).max(1.0e-4);
            let (k, c) = solve_spring_kc(prof.angular_force * posture_force, ang_spr, i_spr[i]);
            k_ang[i] = k;
            c_ang[i] = c;
        }

        // Critically damped rapid-fire climb recenter spring.
        let k_drift = DRIFT_K;
        let c_drift = 2.0 * DRIFT_ZETA * sqrt(k_drift);

        let dt_clamped = dt.min(MAX_DELTA_TIME);
        let sub_dt = dt_clamped / SUBSTEPS as f32;

        // Shake decay: `10 * (shake + 0.1) * dt`.
        let shake_dec = dt_clamped * (self.shake + SHAKE_MIN) * 10.0;
        self.shake = (self.shake - shake_dec).max(0.0);

        let (el_min, el_max) = if stocked { SHOULDERED_ELASTIC } else { UNSHOULDERED_ELASTIC };
        let h = if stocked { wpn.stock_bore_height_m } else { wpn.bore_height_m };

        for _ in 0..SUBSTEPS {
            self.shake_time += sub_dt;

            // 0. Integrate substep-timed finite-duration impulse pulses smoothly over their duration.
            for imp in &mut self.pending {
                if !imp.active {
                    continue;
                }
                let mut avail = sub_dt;
                if imp.delay > 0.0 {
                    if imp.delay >= avail {
                        imp.delay -= avail;
                        continue;
                    }
                    avail -= imp.delay;
                    imp.delay = 0.0;
                }
                let take = avail.min(imp.remaining);
                let frac = take / imp.duration;
                if !imp.gated_return || self.ang.pos[0] > 0.03 {
                    for i in 0..3 {
                        self.lin.vel[i] += imp.dv[i] * frac;
                        self.ang.vel[i] += imp.dw[i] * frac;
                    }
                }
                imp.remaining -= take;
                if imp.remaining <= 1.0e-6 {
                    imp.active = false;
                }
            }

            // 1. Drift recenter Verlet springs (active only during rapid bursts).
            let dl_acc = [
                -c_drift * self.drift_lin.vel[0] - k_drift * self.drift_lin.pos[0],
                -c_drift * self.drift_lin.vel[1] - k_drift * self.drift_lin.pos[1],
                -c_drift * self.drift_lin.vel[2] - k_drift * self.drift_lin.pos[2],
            ];
            self.drift_lin.update(sub_dt, dl_acc);

            let da_acc = [
                -c_drift * self.drift_ang.vel[0] - k_drift * self.drift_ang.pos[0],
                -c_drift * self.drift_ang.vel[1] - k_drift * self.drift_ang.pos[1],
                -c_drift * self.drift_ang.vel[2] - k_drift * self.drift_ang.pos[2],
            ];
            self.drift_ang.update(sub_dt, da_acc);

            // 2. Recenter target (drift + 0.5 * shake for angular).
            let rec_p = self.drift_lin.pos;
            let sh = self.shake_rotation_vec();
            let rec_r = [
                self.drift_ang.pos[0] + 0.5 * sh[0],
                self.drift_ang.pos[1] + 0.5 * sh[1],
                self.drift_ang.pos[2] + 0.5 * sh[2],
            ];
            let prev_lin = self.lin.pos;

            // 3. Linear Verlet: full linear spring stiffness + slope-1 soft velocity damping.
            let pred_p = self.lin.predict_pos(sub_dt);
            let pred_v = self.lin.predict_vel(sub_dt);
            let sp_v = soft_vel(pred_v, LIN_VEL_KNEE);
            let lin_acc = [
                (-k_lin * (pred_p[0] - rec_p[0]) - c_lin * sp_v[0]) / m_lin,
                (-k_lin * (pred_p[1] - rec_p[1]) - c_lin * sp_v[1]) / m_lin,
                (-k_lin * (pred_p[2] - rec_p[2]) - c_lin * sp_v[2]) / m_lin,
            ];
            self.lin.update(sub_dt, lin_acc);

            // 4. Angular Verlet: full linear spring stiffness + smooth asymmetric velocity damping
            //    (smooth blend into soft_vel on outbound upward whip, full nominal linear damping on downward return).
            let pred_rp = self.ang.predict_pos(sub_dt);
            let pred_rv = self.ang.predict_vel(sub_dt);
            let sp_rv = soft_vel(pred_rv, ANG_VEL_KNEE);
            let out_blend = if pred_rp[0] >= 0.0 { (pred_rv[0] / 3.0).clamp(0.0, 1.0) } else { 0.0 };
            let damp_pitch_v = pred_rv[0] + (sp_rv[0] - pred_rv[0]) * out_blend;
            let ang_acc = [
                (-k_ang[0] * (pred_rp[0] - rec_r[0]) - c_ang[0] * damp_pitch_v) / i_spr[0],
                (-k_ang[1] * (pred_rp[1] - rec_r[1]) - c_ang[1] * sp_rv[1]) / i_spr[1],
                (-k_ang[2] * (pred_rp[2] - rec_r[2]) - c_ang[2] * sp_rv[2]) / i_spr[2],
            ];
            self.ang.update(sub_dt, ang_acc);

            // 5. Elastic linear backstop: excess linear recoil softly stops and converts into upward muzzle pitch.
            let r_now = v3_len(self.lin.pos);
            let r_prev = v3_len(prev_lin);
            if r_now > el_min && r_now > r_prev {
                let dr = r_now - r_prev;
                let t = ((r_now - el_min) / (el_max - el_min).max(1.0e-4)).clamp(0.0, 1.0);
                let absorbed = dr * t;
                let scale_back = ((r_now - absorbed) / r_now).max(0.0);
                for i in 0..3 {
                    self.lin.pos[i] *= scale_back;
                }
                let pitch_gain = absorbed * (h / wpn.inertia_no_mass[0].max(0.008)) * 0.18;
                self.ang.pos[0] += pitch_gain;
            }
            let r_clamped = v3_len(self.lin.pos);
            if r_clamped > el_max {
                let s = el_max / r_clamped;
                for i in 0..3 {
                    self.lin.pos[i] *= s;
                }
            }

            // 6. Angular clamp to [-pi/2, +pi/2] per axis.
            for i in 0..3 {
                self.ang.pos[i] = self.ang.pos[i].clamp(-HALF_PI, HALF_PI);
            }

            // 7. Rapid-fire gated drift climb (zero on isolated single shots!).
            if self.rapid_heat > 1.0e-4 {
                let alpha = (14.0 * self.rapid_heat * sub_dt / m_lin).min(1.0);
                for i in 0..3 {
                    self.drift_lin.pos[i] += (self.lin.pos[i] - self.drift_lin.pos[i]) * alpha;
                    self.drift_ang.pos[i] += (self.ang.pos[i] - self.drift_ang.pos[i]) * alpha;
                }
            }
        }

        // 8. Sleep check (only when no pending stage-2/stage-3 impulse remains).
        let has_pending = self.pending.iter().any(|p| p.active);
        let vel_energy = v3_len_sq(self.lin.vel) + v3_len_sq(self.ang.vel);
        let pos_energy = v3_len_sq(self.lin.pos)
            + v3_len_sq(self.ang.pos)
            + v3_len_sq(self.drift_lin.pos)
            + v3_len_sq(self.drift_ang.pos);
        if !has_pending && 0.01 * vel_energy + pos_energy < SLEEP_EPS && self.shake <= 1.0e-4 {
            self.lin = Verlet3::default();
            self.ang = Verlet3::default();
            self.drift_lin = Verlet3::default();
            self.drift_ang = Verlet3::default();
            self.shake = 0.0;
            self.asleep = true;
        }
    }

    /// Sample current local 3D linear offset (m, weapon frame) and Euler rotation `[pitch_x, roll_y, yaw_z]` (rad).
    pub fn sample_euler(&self) -> ([f32; 3], [f32; 3]) {
        if self.asleep {
            return ([0.0; 3], [0.0; 3]);
        }
        let sh = self.shake_rotation_vec();
        let rot = [
            (self.ang.pos[0] + 0.5 * sh[0]).clamp(-HALF_PI, HALF_PI),
            (self.ang.pos[1] + 0.5 * sh[1]).clamp(-HALF_PI, HALF_PI),
            (self.ang.pos[2] + 0.5 * sh[2]).clamp(-HALF_PI, HALF_PI),
        ];
        (self.lin.pos, rot)
    }

    /// Sample current local 3D linear offset (m, weapon frame) and normalized quaternion `[x, y, z, w]`.
    /// Rotation composition: `q_yaw(Z) * q_pitch(X) * q_roll(Y)` in controller/weapon local frame.
    pub fn sample_pose(&self) -> ([f32; 3], [f32; 4]) {
        let (pos, e) = self.sample_euler();
        if e[0] == 0.0 && e[1] == 0.0 && e[2] == 0.0 {
            return (pos, [0.0, 0.0, 0.0, 1.0]);
        }
        let (sx, cx) = (sin(0.5 * e[0]), cos(0.5 * e[0]));
        let (sy, cy) = (sin(0.5 * e[1]), cos(0.5 * e[1]));
        let (sz, cz) = (sin(0.5 * e[2]), cos(0.5 * e[2]));
        // q = qz * qx * qy
        let mut q = [
            cz * sx * cy - sz * cx * sy,
            cz * cx * sy + sz * sx * cy,
            sz * cx * cy + cz * sx * sy,
            cz * cx * cy - sz * sx * sy,
        ];
        let n = sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
        if n > 1.0e-7 {
            let inv = 1.0 / n;
            q[0] *= inv;
            q[1] *= inv;
            q[2] *= inv;
            q[3] *= inv;
        } else {
            q = [0.0, 0.0, 0.0, 1.0];
        }
        (pos, q)
    }

    /// Current upward muzzle pitch in degrees (diagnostic / legacy compatibility).
    pub fn pitch_deg(&self) -> f32 {
        let (_, e) = self.sample_euler();
        e[0] * (180.0 / core::f32::consts::PI)
    }

    /// Current backward displacement along `-Y` in metres (diagnostic / legacy compatibility).
    pub fn back_m(&self) -> f32 {
        if self.asleep { 0.0 } else { (-self.lin.pos[1]).max(0.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peak_single_shot_at(wpn: &WeaponBallistics, mode: HoldMode, scale: f32, hz: u32) -> (f32, f32, f32, f32) {
        let mut sim = WeaponRecoilSim::new();
        sim.add_shot(wpn, mode, scale);
        let mut max_back = 0.0f32;
        let mut max_rise = 0.0f32;
        let mut t_peak_ms = 0.0f32;
        let dt = 1.0 / hz as f32;
        for f in 1..=(hz * 2) {
            sim.step(dt, wpn, mode, 1.0);
            max_back = max_back.max(sim.back_m());
            let r = sim.pitch_deg();
            if r > max_rise {
                max_rise = r;
                t_peak_ms = f as f32 * dt * 1000.0;
            }
        }
        (max_back * 100.0, max_rise, sim.pitch_deg().abs(), t_peak_ms)
    }

    fn peak_single_shot(wpn: &WeaponBallistics, mode: HoldMode) -> (f32, f32, f32) {
        let (b, r, e, _) = peak_single_shot_at(wpn, mode, 1.0, 90);
        (b, r, e)
    }

    #[test]
    fn lookup_covers_all_key_cyberpunk_archetypes() {
        assert_eq!(lookup_ballistics("tamayura", 1).recoil_ref, "Walther PPK / PM + Hudson H9 (9mm)");
        assert_eq!(lookup_ballistics("arasaka_tamayura", 1).family, "tamayura");
        assert_eq!(lookup_ballistics("ajax", 2).recoil_ref, "AK-12 / AK-74M / FN SCAR-L (5.45/5.56)");
        assert_eq!(lookup_ballistics("militech_ajax", 2).family, "ajax");
        assert_eq!(lookup_ballistics("overture", 1).recoil_ref, "Chiappa Rhino / Mateba 6 Unica (.44)");
        assert_eq!(lookup_ballistics("unity", 1).recoil_ref, "Hudson H9 / HK USP / M1911 (.45/9mm)");
        assert_eq!(lookup_ballistics("tactician", 3).recoil_ref, "Benelli M4 Super 90 / Mossberg 590");
        assert_eq!(lookup_ballistics("grad", 4).recoil_ref, "OSV-96 / PTRD-41 / Barrett M82 (.50)");
        assert_eq!(lookup_ballistics("shigure", 2).recoil_ref, "HK MP5K / B&T MP9 (9mm)");
        assert_eq!(lookup_ballistics("nowaki", 2).recoil_ref, "Howa Type 89 / H&K G36 (5.56mm)");
        assert!(lookup_ballistics("unknown_mod_rifle", 2).has_stock);
        assert!(!lookup_ballistics("unknown_mod_pistol", 1).has_stock);
    }

    #[test]
    fn snappy_pistol_calibration_and_fps_invariance() {
        let unity = lookup_ballistics("unity", 1);
        let (u2_b, u2_r, u2_end, u2_t) = peak_single_shot_at(&unity, HoldMode::TwoHanded, 1.0, 90);
        let (u1_b, u1_r, u1_end, u1_t) = peak_single_shot_at(&unity, HoldMode::OneHanded, 1.0, 90);

        for (fam, cls, mode, label) in [
            ("unity", 1, HoldMode::OneHanded, "Unity 1H"),
            ("unity", 1, HoldMode::TwoHanded, "Unity 2H"),
            ("liberty", 1, HoldMode::TwoHanded, "Liberty 2H"),
            ("tamayura", 1, HoldMode::TwoHanded, "Tamayura 2H"),
            ("silverhand", 1, HoldMode::TwoHanded, "Silverhand 2H"),
            ("overture", 1, HoldMode::TwoHanded, "Overture 2H"),
            ("nova", 1, HoldMode::TwoHanded, "Nova 2H"),
            ("ajax", 2, HoldMode::OneHanded, "Ajax 1H"),
            ("ajax", 2, HoldMode::TwoHanded, "Ajax 2H"),
            ("ajax", 2, HoldMode::Stocked, "Ajax STK"),
            ("tactician", 3, HoldMode::Stocked, "Tactician STK"),
            ("grad", 4, HoldMode::Stocked, "Grad STK"),
        ] {
            let w = lookup_ballistics(fam, cls);
            let (b, r, _, tp) = peak_single_shot_at(&w, mode, 1.0, 90);
            println!("{label:14} peak={r:5.2} deg @ {tp:4.1} ms  back={b:4.2} cm");
        }

        // Smooth -20% calibrated vertical snap on Unity: ~8.5-12.0 deg 2H @ <=48 ms, ~14.0-18.5 deg 1H @ <=58 ms.
        assert!((8.5..=12.0).contains(&u2_r), "Unity 2H peak pitch out of window: {u2_r:.2} deg @ {u2_t:.1} ms");
        assert!((14.0..=18.5).contains(&u1_r), "Unity 1H peak pitch out of window: {u1_r:.2} deg @ {u1_t:.1} ms");
        assert!(u2_t <= 48.0 && u1_t <= 58.0, "Unity peak too sluggish: 2H={u2_t:.1}ms 1H={u1_t:.1}ms");
        assert!(u2_b < 1.35 && u1_b < 1.9, "Unity linear shove too long: 2H={u2_b:.2}cm 1H={u1_b:.2}cm");
        assert!(u2_end < 0.05 && u1_end < 0.05);

        // 60 / 90 / 120 Hz FPS invariance (<5% peak variation).
        let (_, r60, _, _) = peak_single_shot_at(&unity, HoldMode::TwoHanded, 1.0, 60);
        let (_, r120, _, _) = peak_single_shot_at(&unity, HoldMode::TwoHanded, 1.0, 120);
        assert!(((r60 - u2_r).abs() / u2_r) < 0.05, "60Hz vs 90Hz drift: {r60:.2} vs {u2_r:.2}");
        assert!(((r120 - u2_r).abs() / u2_r) < 0.05, "120Hz vs 90Hz drift: {r120:.2} vs {u2_r:.2}");

        // Attachment scaling fidelity (0.80x muzzle brake stays within +/-0.04 of 0.80).
        let (b80, r80, _, _) = peak_single_shot_at(&unity, HoldMode::TwoHanded, 0.80, 90);
        assert!(((r80 / u2_r) - 0.80).abs() < 0.04, "attachment pitch ratio: {:.3}", r80 / u2_r);
        assert!(((b80 / u2_b) - 0.80).abs() < 0.04, "attachment back ratio: {:.3}", b80 / u2_b);
    }

    #[test]
    fn caliber_ordering_and_two_hand_stocked_reduction() {
        let unity = lookup_ballistics("unity", 1);
        let liberty = lookup_ballistics("liberty", 1);
        let overture = lookup_ballistics("overture", 1);
        let nova = lookup_ballistics("nova", 1);
        let ajax = lookup_ballistics("ajax", 2);
        let tactician = lookup_ballistics("tactician", 3);

        let (u1_b, u1_r, u1_end) = peak_single_shot(&unity, HoldMode::OneHanded);
        let (u2_b, u2_r, _) = peak_single_shot(&unity, HoldMode::TwoHanded);
        let (l1_b, l1_r, l1_end) = peak_single_shot(&liberty, HoldMode::OneHanded);
        let (l2_b, l2_r, _) = peak_single_shot(&liberty, HoldMode::TwoHanded);
        let (o1_b, o1_r, o1_end) = peak_single_shot(&overture, HoldMode::OneHanded);
        let (o2_b, o2_r, _) = peak_single_shot(&overture, HoldMode::TwoHanded);
        let (_, n1_r, _) = peak_single_shot(&nova, HoldMode::OneHanded);

        // Caliber progression: Liberty (.45) > Unity (9mm), low-bore Chiappa Rhino Overture < high-bore Nova!
        assert!(l1_r > u1_r && l1_b > u1_b, "1H Liberty vs Unity: ({l1_b},{l1_r}) vs ({u1_b},{u1_r})");
        assert!(o1_b > l1_b && n1_r > o1_r, "Chiappa Rhino low-bore Overture ({o1_r}) vs high-bore Nova ({n1_r})");

        // Two-hand grip substantially dampens pistols and revolvers.
        assert!(u2_r < u1_r * 0.70 && u2_b < u1_b * 0.80, "Unity 2H vs 1H: ({u2_b},{u2_r}) vs ({u1_b},{u1_r})");
        assert!(l2_r < l1_r * 0.70 && l2_b < l1_b * 0.80, "Liberty 2H vs 1H: ({l2_b},{l2_r}) vs ({l1_b},{l1_r})");
        assert!(o2_r < o1_r * 0.70 && o2_b < o1_b * 0.80, "Overture 2H vs 1H: ({o2_b},{o2_r}) vs ({o1_b},{o1_r})");

        // All settle cleanly back near 0 deg within 2 s.
        assert!(u1_end < 0.05 && l1_end < 0.05 && o1_end < 0.05);

        // Rifles & shotguns: Stocked < TwoHanded < OneHanded!
        let (a1_b, a1_r, _) = peak_single_shot(&ajax, HoldMode::OneHanded);
        let (a2_b, a2_r, _) = peak_single_shot(&ajax, HoldMode::TwoHanded);
        let (as_b, as_r, as_end) = peak_single_shot(&ajax, HoldMode::Stocked);
        assert!(as_r < a2_r && a2_r < a1_r, "Ajax rise: stocked={as_r} 2H={a2_r} 1H={a1_r}");
        assert!(as_b < a2_b && a2_b < a1_b, "Ajax back: stocked={as_b} 2H={a2_b} 1H={a1_b}");
        assert!(as_end < 0.05);

        let (s1_b, s1_r, _) = peak_single_shot(&tactician, HoldMode::OneHanded);
        let (ss_b, ss_r, ss_end) = peak_single_shot(&tactician, HoldMode::Stocked);
        assert!(ss_r < s1_r * 0.45 && ss_b < s1_b * 0.65, "Tactician stocked=({ss_b},{ss_r}) 1H=({s1_b},{s1_r})");
        assert!(ss_end < 0.05);
    }

    #[test]
    fn full_auto_ajax_burst_stays_stable_and_returns_to_sleep() {
        let ajax = lookup_ballistics("ajax", 2);
        let mut sim = WeaponRecoilSim::new();
        let dt = 1.0 / 90.0;
        let mut max_rise = 0.0f32;
        for f in 0..300 {
            if f < 55 && f % 11 == 0 {
                sim.add_shot(&ajax, HoldMode::TwoHanded, 1.0);
            }
            sim.step(dt, &ajax, HoldMode::TwoHanded, 1.0);
            let (p, q) = sim.sample_pose();
            assert!(p.iter().all(|v| v.is_finite()) && q.iter().all(|v| v.is_finite()));
            let qlen = sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
            assert!((qlen - 1.0).abs() < 1e-4, "quaternion unit length: {qlen}");
            max_rise = max_rise.max(sim.pitch_deg());
        }
        assert!(max_rise > 3.5 && max_rise < 25.0, "Ajax 2H burst peak: {max_rise}");
        assert!(sim.is_asleep(), "should return to sleep after burst settles");
    }

    #[test]
    fn ticon_three_round_burst_stays_controllable() {
        let ticon = lookup_ballistics("ticon", 1);
        let dt = 1.0 / 90.0;
        for (mode, lo, hi) in [(HoldMode::TwoHanded, 6.0f32, 17.0f32), (HoldMode::OneHanded, 10.0f32, 26.0f32)] {
            let mut sim = WeaponRecoilSim::new();
            let mut max_rise = 0.0f32;
            // 3-round burst at ~55 ms cadence (frames 0, 5, 10 at 90 Hz)
            for f in 0..240 {
                if f == 0 || f == 5 || f == 10 {
                    sim.add_shot(&ticon, mode, 1.0);
                }
                sim.step(dt, &ticon, mode, 1.0);
                max_rise = max_rise.max(sim.pitch_deg());
            }
            assert!(
                (lo..=hi).contains(&max_rise),
                "Ticon {mode:?} 3-round burst peak out of controllable window [{lo}, {hi}]: {max_rise:.2} deg"
            );
            assert!(sim.pitch_deg().abs() < 0.05 && sim.is_asleep(), "Ticon {mode:?} did not settle");
        }
    }

    #[test]
    fn lexington_full_auto_stays_controllable() {
        let lex = lookup_ballistics("lexington", 1);
        let unity = lookup_ballistics("unity", 1);
        let ticon = lookup_ballistics("ticon", 1);
        let chao = lookup_ballistics("chao", 1);
        assert_eq!(lookup_ballistics("Items.Preset_Lexington_Wilson", 1).family, "lexington");
        assert_eq!(lookup_ballistics("Items.Preset_Lexington_Shooting_Competition", 1).family, "lexington");

        // Single-shot: crisp flat machine-pistol snap with solid linear palm kick,
        // clearly heavier than smart gyrojet pistols yet far flatter than semi-auto Unity.
        let (l1_b, l1_r, l1_end, l1_t) = peak_single_shot_at(&lex, HoldMode::OneHanded, 1.0, 90);
        let (l2_b, l2_r, l2_end, l2_t) = peak_single_shot_at(&lex, HoldMode::TwoHanded, 1.0, 90);
        let (_, u2_r, _) = peak_single_shot(&unity, HoldMode::TwoHanded);
        let (_, t2_r, _) = peak_single_shot(&ticon, HoldMode::TwoHanded);
        let (c2_b, c2_r, _) = peak_single_shot(&chao, HoldMode::TwoHanded);

        assert!((4.0..=6.0).contains(&l1_r), "Lexington 1H single-shot pitch out of range: {l1_r:.2} deg");
        assert!((2.5..=4.0).contains(&l2_r), "Lexington 2H single-shot pitch out of range: {l2_r:.2} deg");
        assert!(l1_t <= 48.0 && l2_t <= 45.0, "Lexington snap too sluggish: 1H={l1_t:.1}ms 2H={l2_t:.1}ms");
        assert!(l2_b > 0.50 && l2_b < 1.05, "Lexington 2H palm kick out of range: {l2_b:.2} cm");
        assert!(l1_b > 0.75 && l1_b < 1.40, "Lexington 1H palm kick out of range: {l1_b:.2} cm");
        assert!(l2_r > c2_r * 1.5 && l2_b > c2_b * 1.5, "Lexington must kick harder than smart pistol Chao");
        assert!(l2_r < t2_r * 0.70 && l2_r < u2_r * 0.40, "Lexington 2H must stay much flatter than Ticon/Unity");
        assert!(l1_end < 0.05 && l2_end < 0.05);

        // Sustained 21-round full-auto bursts at base 480 RPM (125 ms) and Dying Night ~630 RPM (95 ms).
        let dt = 1.0 / 90.0;
        let run_burst = |mode: HoldMode, rounds: usize, cadence_ms: f32| {
            let mut sim = WeaponRecoilSim::new();
            let step_frames = ((cadence_ms * 0.001) / dt).round().max(1.0) as usize;
            let mut max_pitch = 0.0f32;
            let mut max_yaw = 0.0f32;
            let mut max_roll = 0.0f32;
            let mut max_back = 0.0f32;
            let total_fire_frames = rounds * step_frames;
            for f in 0..(total_fire_frames + 240) {
                if f < total_fire_frames && f % step_frames == 0 {
                    sim.add_shot(&lex, mode, 1.0);
                }
                sim.step(dt, &lex, mode, 1.0);
                let (_, e) = sim.sample_euler();
                max_pitch = max_pitch.max(e[0].to_degrees());
                max_roll = max_roll.max(e[1].to_degrees().abs());
                max_yaw = max_yaw.max(e[2].to_degrees().abs());
                max_back = max_back.max(sim.back_m() * 100.0);
            }
            (max_pitch, max_yaw, max_roll, max_back, sim.pitch_deg().abs(), sim.is_asleep())
        };

        let (p1_base, y1_base, r1_base, b1_base, end1, sleep1) = run_burst(HoldMode::OneHanded, 21, 125.0);
        let (p2_base, y2_base, r2_base, b2_base, end2, sleep2) = run_burst(HoldMode::TwoHanded, 21, 125.0);
        let (p1_fast, _, _, _, _, sleep1f) = run_burst(HoldMode::OneHanded, 21, 95.0);
        let (p2_fast, y2_fast, r2_fast, _, _, sleep2f) = run_burst(HoldMode::TwoHanded, 21, 95.0);

        assert!((5.5..=9.0).contains(&p1_base), "Lexington 1H 480RPM peak out of range: {p1_base:.2} deg");
        assert!((3.0..=5.5).contains(&p2_base), "Lexington 2H 480RPM peak out of range: {p2_base:.2} deg");
        assert!((6.0..=10.5).contains(&p1_fast), "Lexington 1H 630RPM peak out of range: {p1_fast:.2} deg");
        assert!((3.2..=6.0).contains(&p2_fast), "Lexington 2H 630RPM peak out of range: {p2_fast:.2} deg");
        assert!(y1_base < 1.2 && r1_base < 2.0, "Lexington 1H twist too wild: yaw={y1_base:.2} roll={r1_base:.2}");
        assert!(y2_base < 0.7 && r2_base < 1.2, "Lexington 2H twist too wild: yaw={y2_base:.2} roll={r2_base:.2}");
        assert!(y2_fast < 0.8 && r2_fast < 1.3, "Lexington 2H 630RPM twist too wild: yaw={y2_fast:.2} roll={r2_fast:.2}");
        assert!(b1_base > 1.0 && b2_base > 0.75, "Lexington full-auto must retain crisp palm kick: 1H={b1_base:.2}cm 2H={b2_base:.2}cm");
        assert!(end1 < 0.05 && end2 < 0.05 && sleep1 && sleep2 && sleep1f && sleep2f, "Lexington burst did not settle");

        // 60 / 90 / 120 Hz FPS invariance on Lexington.
        let (_, r60, _, _) = peak_single_shot_at(&lex, HoldMode::TwoHanded, 1.0, 60);
        let (_, r120, _, _) = peak_single_shot_at(&lex, HoldMode::TwoHanded, 1.0, 120);
        assert!(((r60 - l2_r).abs() / l2_r) < 0.05, "Lexington 60Hz drift: {r60:.2} vs {l2_r:.2}");
        assert!(((r120 - l2_r).abs() / l2_r) < 0.05, "Lexington 120Hz drift: {r120:.2} vs {l2_r:.2}");
    }
}
