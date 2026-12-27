//! Stages 4, 6 & 8: Immutable Per-Frame Stereo & Eye-Tracked Foveation Plan (`FramePlan`).
//!
//! Latched once per frame at Present/frame-start so every consumer across both eyes and
//! dependent passes (depth prepass, G-buffer, velocity) observes one frozen snapshot:
//! stereo L/R asymmetric matrices, previous-frame matrices, eye-gaze snapshot from `eye_gaze.rs`,
//! VRAM budget, and page table version.

use crate::virtual_geometry::types::{
    VgEyeCamera, VgFrameConstants, VgInstance, FRAME_FLAG_CONE, FRAME_FLAG_FOVEATION,
    FRAME_FLAG_FRUSTUM, FRAME_FLAG_HIZ, FRAME_FLAG_LOD, FRAME_FLAG_REVERSE_Z,
};
use std::sync::{LazyLock, Mutex};

/// Live latched stereo eye cameras captured straight from REDengine 2.51's world-plane descriptors
/// (`asym_projection` -> `latch_live_world_plane`) and `eye_gaze::status()` once per frame.
/// Matrices are camera-relative around `origin_fixed` (left eye's 1/131072 m fixed-point world origin)
/// so `VgInstance.world` + `eye.view_proj` retain sub-millimeter float32 precision anywhere in Night City.
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveStereoEyes {
    pub valid: bool,
    pub eyes: [VgEyeCamera; 2],
    pub origin_fixed: [i32; 3],
    pub eye_right: [[f32; 3]; 2],
    pub eye_up: [[f32; 3]; 2],
    pub eye_fwd: [[f32; 3]; 2],
    pub eye_width: u32,
    pub eye_height: u32,
    pub gaze_source: u32, // 0=none, 1=openxr_hardware, 2=simulator_or_test
    pub view_det: f32,
}

static LIVE_EYES: LazyLock<Mutex<LiveStereoEyes>> = LazyLock::new(|| Mutex::new(LiveStereoEyes::default()));

/// Builds 6 normalized inward Gribb-Hartmann frustum planes for row-vector reverse-Z clip (`0 <= z <= w`).
pub fn extract_frustum_planes_row_vec(m: &[f32; 16]) -> [[f32; 4]; 6] {
    let norm = |a: f32, b: f32, c: f32, d: f32| -> [f32; 4] {
        let l = (a * a + b * b + c * c).sqrt();
        if l > 1e-12 {
            [a / l, b / l, c / l, d / l]
        } else {
            [0.0, 0.0, 1.0, 0.0]
        }
    };
    [
        norm(m[3] + m[0], m[7] + m[4], m[11] + m[8], m[15] + m[12]), // Left
        norm(m[3] - m[0], m[7] - m[4], m[11] - m[8], m[15] - m[12]), // Right
        norm(m[3] + m[1], m[7] + m[5], m[11] + m[9], m[15] + m[13]), // Bottom
        norm(m[3] - m[1], m[7] - m[5], m[11] - m[9], m[15] - m[13]), // Top
        norm(m[2], m[6], m[10], m[14]),                              // Far (z >= 0)
        norm(m[3] - m[2], m[7] - m[6], m[11] - m[10], m[15] - m[14]), // Near (w - z >= 0)
    ]
}

/// Reads REDengine 2.51's live Left & Right eye camera descriptors directly from `world_plane` (`d0`)
/// right after `sub_1434642E0` builds them (`asym_projection.rs`, runs every frame regardless of diagnostics).
#[cfg(feature = "rust-build")]
pub fn latch_live_world_plane(world_plane: usize) {
    use cvr_engine::code;
    if world_plane == 0 {
        return;
    }
    const EYE_FLAGS: usize = 0x399;
    const HAS_EYES: u8 = 1;
    const LEFT_EYE: usize = 0x3D0;
    const RIGHT_EYE: usize = 0x3D8;

    let has_eyes = code::read::<u8>(world_plane + EYE_FLAGS).is_some_and(|f| (f & HAS_EYES) != 0);
    let eye_ptrs: [usize; 2] = if has_eyes {
        let Some(l) = code::read::<usize>(world_plane + LEFT_EYE).filter(|&p| p != 0) else {
            return;
        };
        let Some(r) = code::read::<usize>(world_plane + RIGHT_EYE).filter(|&p| p != 0) else {
            return;
        };
        [l, r]
    } else {
        [world_plane, world_plane]
    };

    let mut fixed = [[0i32; 3]; 2];
    let mut near_z = [0.05f32; 2];
    let mut view_m = [[0.0f32; 16]; 2];
    let mut proj_m = [[0.0f32; 16]; 2];
    let mut right = [[1.0f32, 0.0, 0.0]; 2];
    let mut fwd = [[0.0f32, 1.0, 0.0]; 2];
    let mut up = [[0.0f32, 0.0, 1.0]; 2];
    let mut width = 0u32;
    let mut height = 0u32;

    for e in 0..2 {
        let p = eye_ptrs[e];
        let Some(fx) = code::read::<[i32; 3]>(p) else { return };
        let Some(nz) = code::read::<f32>(p + 0x40) else { return };
        let Some(vm) = code::read::<[f32; 16]>(p + 0x50) else { return };
        let Some(pm) = code::read::<[f32; 16]>(p + 0x190) else { return };
        let Some(rr) = code::read::<[f32; 3]>(p + 0x250) else { return };
        let Some(ff) = code::read::<[f32; 3]>(p + 0x260) else { return };
        let Some(uu) = code::read::<[f32; 3]>(p + 0x270) else { return };
        let w = code::read::<u32>(p + 0x378).unwrap_or(0);
        let h = code::read::<u32>(p + 0x37C).unwrap_or(0);
        if !nz.is_finite() || nz <= 0.0 || !vm.iter().all(|v| v.is_finite()) || !pm.iter().all(|v| v.is_finite()) {
            return;
        }
        fixed[e] = fx;
        near_z[e] = nz;
        view_m[e] = vm;
        proj_m[e] = pm;
        right[e] = rr;
        fwd[e] = ff;
        up[e] = uu;
        if e == 0 {
            width = w;
            height = h;
        }
    }

    let origin_fixed = fixed[0];
    let mut g = LIVE_EYES.lock().unwrap_or_else(|e| e.into_inner());
    let w = width.max(64);
    let h = height.max(64);

    for e in 0..2 {
        let prev = if g.valid { g.eyes[e].view_proj } else { [0.0; 16] };
        let delta = [
            ((fixed[e][0] as i64 - origin_fixed[0] as i64) as f64 / 131072.0) as f32,
            ((fixed[e][1] as i64 - origin_fixed[1] as i64) as f64 / 131072.0) as f32,
            ((fixed[e][2] as i64 - origin_fixed[2] as i64) as f64 / 131072.0) as f32,
        ];
        // Rebase REDengine's exact row-vector view matrix (+0x50) to `origin_fixed`:
        // p_view = (p_rel - delta) * R_3x3  =>  row 3 = -delta * R_3x3
        let mut v = view_m[e];
        v[12] = -(delta[0] * v[0] + delta[1] * v[4] + delta[2] * v[8]);
        v[13] = -(delta[0] * v[1] + delta[1] * v[5] + delta[2] * v[9]);
        v[14] = -(delta[0] * v[2] + delta[1] * v[6] + delta[2] * v[10]);
        v[15] = 1.0;

        // REDengine 2.51's camera descriptor +0x190 stores Forward-Z projection (P22 = far/(far-near) > 0),
        // while the GPU depth buffer & Hi-Z pyramid are Reverse-Z (1 = near, 0 = far).
        // Convert Forward-Z -> exact Reverse-Z: z_rev_clip = w_clip - z_fwd_clip!
        let mut pm = proj_m[e];
        if pm[10] > 0.0 {
            for row in 0..4 {
                pm[row * 4 + 2] = pm[row * 4 + 3] - pm[row * 4 + 2];
            }
            static LOG_REVZ: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
            if !LOG_REVZ.swap(true, core::sync::atomic::Ordering::Relaxed) {
                cvr_host::log!(
                    "[virtual-geometry] Converted REDengine +0x190 Forward-Z -> exact Reverse-Z (P22={:.6}, P32={:.6}, near={:.4})\n",
                    pm[10], pm[14], near_z[e]
                );
            }
        }
        let mut vp = [0.0f32; 16];
        for row in 0..4 {
            for col in 0..4 {
                let mut sum = 0.0f32;
                for k in 0..4 {
                    sum += v[row * 4 + k] * pm[k * 4 + col];
                }
                vp[row * 4 + col] = sum;
            }
        }
        let planes = extract_frustum_planes_row_vec(&vp);
        g.eyes[e] = VgEyeCamera {
            view_proj: vp,
            prev_view_proj: if g.valid { prev } else { vp },
            frustum_planes: planes,
            eye_pos: [delta[0], delta[1], delta[2], near_z[e].max(0.01)],
            viewport: [(e as u32 * w) as f32, 0.0, w as f32, h as f32],
            gaze_dir: [fwd[e][0], fwd[e][1], fwd[e][2], 0.0],
        };
        g.eye_right[e] = right[e];
        g.eye_up[e] = up[e];
        g.eye_fwd[e] = fwd[e];
    }
    g.origin_fixed = origin_fixed;
    g.eye_width = w;
    g.eye_height = h;
    g.view_det = crate::virtual_geometry::identity::matrix_det3x3(&view_m[0]);
    g.valid = true;
}

#[cfg(not(feature = "rust-build"))]
pub fn latch_live_world_plane(_world_plane: usize) {}

/// Applies live eye-gaze direction from `eye_gaze::status()` or explicit test gaze yaw/pitch (deg) into `FramePlan`.
pub fn snapshot_live_eyes(test_gaze_yaw_deg_x10: i32, test_gaze_pitch_deg_x10: i32) -> LiveStereoEyes {
    #[allow(unused_mut)]
    let mut snap = *LIVE_EYES.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "rust-build")]
    {
        let gs = crate::eye_gaze::status();
        let test_override = test_gaze_yaw_deg_x10 != 0 || test_gaze_pitch_deg_x10 != 0;
        if test_override {
            let yaw = (test_gaze_yaw_deg_x10 as f32 * 0.1).to_radians();
            let pitch = (test_gaze_pitch_deg_x10 as f32 * 0.1).to_radians();
            let (sy, cy) = yaw.sin_cos();
            let (sp, cp) = pitch.sin_cos();
            for e in 0..2 {
                let r = snap.eye_right[e];
                let u = snap.eye_up[e];
                let f = snap.eye_fwd[e];
                let gx = f[0] * (cy * cp) + r[0] * (sy * cp) + u[0] * sp;
                let gy = f[1] * (cy * cp) + r[1] * (sy * cp) + u[1] * sp;
                let gz = f[2] * (cy * cp) + r[2] * (sy * cp) + u[2] * sp;
                let gl = (gx * gx + gy * gy + gz * gz).sqrt().max(1e-6);
                snap.eyes[e].gaze_dir = [gx / gl, gy / gl, gz / gl, 1.0];
            }
            snap.gaze_source = 2;
        } else if gs.valid && gs.state.is_driving() {
            for e in 0..2 {
                let cx = (gs.eye_uv[e][0] - 0.5) * 1.4;
                let cy = (0.5 - gs.eye_uv[e][1]) * 1.4;
                let r = snap.eye_right[e];
                let u = snap.eye_up[e];
                let f = snap.eye_fwd[e];
                let gx = f[0] + r[0] * cx + u[0] * cy;
                let gy = f[1] + r[1] * cx + u[1] * cy;
                let gz = f[2] + r[2] * cx + u[2] * cy;
                let gl = (gx * gx + gy * gy + gz * gz).sqrt().max(1e-6);
                snap.eyes[e].gaze_dir = [gx / gl, gy / gl, gz / gl, 1.0];
            }
            snap.gaze_source = 1;
        }
    }
    #[cfg(not(feature = "rust-build"))]
    {
        let _ = (test_gaze_yaw_deg_x10, test_gaze_pitch_deg_x10);
    }
    snap
}

#[derive(Clone, Copy, Debug)]
pub struct FramePlan {
    pub frame_index: u64,
    pub scene_epoch: u64,
    pub page_table_version: u32,
    pub mode: u32,
    pub backend: u32,
    pub depth_source: u32,
    pub foveation_enabled: bool,
    pub saccade_widening: bool,
    pub error_threshold_px: f32,
    pub fovea_inner_rad: f32,
    pub fovea_outer_rad: f32,
    pub fovea_max_scale: f32,
    pub vram_budget_bytes: u64,
    pub vram_usage_bytes: u64,
    pub eyes: [VgEyeCamera; 2],
    pub eye_width: u32,
    pub eye_height: u32,
}

impl Default for FramePlan {
    fn default() -> Self {
        Self {
            frame_index: 0,
            scene_epoch: 1,
            page_table_version: 1,
            mode: 0,
            backend: 0,
            depth_source: 0,
            foveation_enabled: false,
            saccade_widening: false,
            error_threshold_px: 0.5,
            fovea_inner_rad: 0.14,  // ~8 deg full detail center
            fovea_outer_rad: 0.52,  // ~30 deg periphery
            fovea_max_scale: 4.0,   // 0.5 px center -> 2.0 px periphery
            vram_budget_bytes: 0,
            vram_usage_bytes: 0,
            eyes: [VgEyeCamera::default(); 2],
            eye_width: 1864,
            eye_height: 2016,
        }
    }
}

impl FramePlan {
    /// Builds the GPU `VgFrameConstants` matching `vg_common.hlsli` and C++ `vg_builder.cpp`.
    pub fn to_gpu_constants(
        &self,
        instance_count: u32,
        cluster_count: u32,
        group_count: u32,
        max_vis_clusters: u32,
        max_output_indices: u32,
    ) -> VgFrameConstants {
        let mut flags = FRAME_FLAG_REVERSE_Z;
        if self.mode >= 4 {
            flags |= FRAME_FLAG_FRUSTUM | FRAME_FLAG_CONE;
            if self.depth_source >= 1 {
                flags |= FRAME_FLAG_HIZ;
            }
        }
        if self.mode >= 5 {
            flags |= FRAME_FLAG_LOD;
            if self.foveation_enabled {
                flags |= FRAME_FLAG_FOVEATION;
            }
        }
        // Saccade guard (Plan Stage 8 line 299): widen full-detail fovea ring during fast eye motion
        let inner_rad = if self.saccade_widening {
            (self.fovea_inner_rad * 1.75).min(self.fovea_outer_rad)
        } else {
            self.fovea_inner_rad
        };

        let mips = (self.eye_width.max(self.eye_height).max(1) as f32).log2().floor() as u32 + 1;
        VgFrameConstants {
            eyes: self.eyes,
            error_threshold_px: self.error_threshold_px.clamp(0.10, 4.0),
            fovea_inner_rad: inner_rad,
            fovea_outer_rad: self.fovea_outer_rad.max(inner_rad + 0.05),
            fovea_max_scale: self.fovea_max_scale.clamp(1.0, 4.0),
            instance_count,
            cluster_count,
            group_count,
            dag_level: 0,
            hiz_width: self.eye_width,
            hiz_height: self.eye_height,
            hiz_mips: mips,
            flags,
            hiz_epsilon: 1e-4,
            sw_raster_max_px: 16.0,
            max_visible_clusters: max_vis_clusters,
            max_output_indices,
            max_page_requests: 1024,
            frame_index: self.frame_index as u32,
            page_table_version: self.page_table_version,
            compact_ib_start_index: 0,
        }
    }
}

/// Exact Rust mirror of `compute_projection_jacobian_bound` (C++ & HLSL) for unit verification.
pub fn projection_jacobian_bound(eye: &VgEyeCamera, center_world: [f32; 3], radius_world: f32) -> f32 {
    let m = &eye.view_proj;
    let vx = [m[0], m[4], m[8]];
    let vy = [m[1], m[5], m[9]];
    let vw = [m[3], m[7], m[11]];

    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let len = |a: [f32; 3]| dot(a, a).sqrt();
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };

    let xc = dot(center_world, vx) + m[12];
    let yc = dot(center_world, vy) + m[13];
    let wc = dot(center_world, vw) + m[15];

    let w_min = wc - radius_world * len(vw);
    let near_guard = (eye.eye_pos[3] * 0.5).max(1e-4);
    if w_min <= near_guard {
        return 1e30;
    }

    let sub_scaled = |a: [f32; 3], sa: f32, b: [f32; 3], sb: f32| {
        [a[0] * sa - b[0] * sb, a[1] * sa - b[1] * sb, a[2] * sa - b[2] * sb]
    };
    let gx = len(sub_scaled(vx, wc, vw, xc)) + radius_world * len(cross(vx, vw));
    let gy = len(sub_scaled(vy, wc, vw, yc)) + radius_world * len(cross(vy, vw));
    let inv_w2 = 1.0 / (w_min * w_min);
    let jx = 0.5 * eye.viewport[2] * gx * inv_w2;
    let jy = 0.5 * eye.viewport[3] * gy * inv_w2;
    (jx * jx + jy * jy).sqrt()
}

/// Conservative minimum angular distance from eye gaze ray to world sphere `[0..pi]`.
pub fn min_gaze_angle_rad(eye: &VgEyeCamera, center_world: [f32; 3], radius_world: f32) -> f32 {
    if eye.gaze_dir[3] < 0.5 {
        return 0.0;
    }
    let to_c = [
        center_world[0] - eye.eye_pos[0],
        center_world[1] - eye.eye_pos[1],
        center_world[2] - eye.eye_pos[2],
    ];
    let dist = (to_c[0] * to_c[0] + to_c[1] * to_c[1] + to_c[2] * to_c[2]).sqrt();
    if dist <= radius_world + 1e-4 {
        return 0.0;
    }
    let dir = [to_c[0] / dist, to_c[1] / dist, to_c[2] / dist];
    let gl = (eye.gaze_dir[0] * eye.gaze_dir[0]
        + eye.gaze_dir[1] * eye.gaze_dir[1]
        + eye.gaze_dir[2] * eye.gaze_dir[2])
        .sqrt()
        .max(1e-12);
    let gaze = [eye.gaze_dir[0] / gl, eye.gaze_dir[1] / gl, eye.gaze_dir[2] / gl];
    let dp = (dir[0] * gaze[0] + dir[1] * gaze[1] + dir[2] * gaze[2]).clamp(-1.0, 1.0);
    let center_angle = dp.acos();
    let ang_rad = (radius_world / dist).clamp(0.0, 1.0).asin();
    (center_angle - ang_rad).max(0.0)
}

/// Shared worst-eye stereo + foveated LOD score matching C++ & HLSL bit-for-bit.
pub fn stereo_lod_score(
    fc: &VgFrameConstants,
    inst: &VgInstance,
    lod_center_local: [f32; 3],
    lod_radius_local: f32,
    lod_error_local: f32,
) -> f32 {
    if lod_error_local <= 0.0 {
        return 0.0;
    }
    if lod_error_local >= 1e29 {
        return 1e30;
    }
    let w = &inst.world;
    let cw = [
        lod_center_local[0] * w[0] + lod_center_local[1] * w[4] + lod_center_local[2] * w[8] + w[12],
        lod_center_local[0] * w[1] + lod_center_local[1] * w[5] + lod_center_local[2] * w[9] + w[13],
        lod_center_local[0] * w[2] + lod_center_local[1] * w[6] + lod_center_local[2] * w[10] + w[14],
    ];
    let scale = inst.stretch_upper_bound.max(1e-6);
    let error_world = lod_error_local * scale;
    let radius_world = lod_radius_local * scale + error_world;
    let base_tol = fc.error_threshold_px.max(1e-4);
    let use_fov = (fc.flags & FRAME_FLAG_FOVEATION) != 0;

    let mut worst = 0.0f32;
    for e in 0..2 {
        let jac = projection_jacobian_bound(&fc.eyes[e], cw, radius_world);
        let px_err = error_world * jac;
        let mut tol = base_tol;
        if use_fov && fc.eyes[e].gaze_dir[3] >= 0.5 {
            let angle = min_gaze_angle_rad(&fc.eyes[e], cw, radius_world);
            let t = ((angle - fc.fovea_inner_rad) / (fc.fovea_outer_rad - fc.fovea_inner_rad).max(1e-4)).clamp(0.0, 1.0);
            tol = base_tol * (1.0 + t * (fc.fovea_max_scale.max(1.0) - 1.0));
        }
        worst = worst.max(px_err / tol);
    }
    worst
}
