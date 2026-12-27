//! Stage 1: Deterministic Engine-to-GPU Geometry & Instance Identity.
//!
//! Correlates `RenderElements` (`0x33F76D0`), packet submission spans (`0x34EF0C0`),
//! and D3D12 `DrawIndexedInstanced` / `broadcast_draw` commands without relying on
//! stale 2.5 address/hash guards (`0x335900` / `0x34EF9E0`).
//!
//! Invariant: GPU virtual address reuse or mod mesh replacement never aliases an old mesh key;
//! identical meshes with distinct transforms/materials maintain separate instance generations.

use crate::virtual_geometry::types::{fnv1a64, VgMeshKey, CVG_VERSION, FNV1A64_BASIS};

/// Bound IA + material snapshot captured right at the D3D12 draw boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawBindingSnapshot {
    pub frame_id: u64,
    pub list_ptr: usize,
    pub list_generation: u64,
    pub node_rva: u32,
    pub stage_id: u32,
    pub view_side: i32,
    pub pso_ptr: usize,
    pub root_sig_ptr: usize,
    pub vs_hash: u64,
    pub ps_hash: u64,
    pub topology: i32,
    pub predication_active: bool,
    pub ib_gpu_va: u64,
    pub ib_size_bytes: u32,
    pub ib_format: u32,
    pub vb0_gpu_va: u64,
    pub vb0_size_bytes: u32,
    pub vb0_stride: u32,
    pub index_count: u32,
    pub instance_count: u32,
    pub start_index: u32,
    pub base_vertex: i32,
    pub start_instance: u32,
    pub packet_span_seq: u64,
    pub packet_span_begin: u64,
    pub packet_span_end: u64,
    pub broadcast_single_pass: bool,
}

impl DrawBindingSnapshot {
    /// Builds a deterministic content-bound `VgMeshKey`.
    /// When CPU/GPU readback content hash is unavailable (`content_fp == 0`), mixes
    /// all immutable range descriptors plus resource generation so recycled GPU VAs
    /// are detected and invalidated on epoch change.
    pub fn build_mesh_key(&self, resource_gen: u64, content_fp: u64, builder_params_hash: u64) -> VgMeshKey {
        let mut src_lo = FNV1A64_BASIS;
        for v in [
            self.vs_hash,
            self.ps_hash,
            self.ib_gpu_va,
            self.vb0_gpu_va,
            resource_gen,
        ] {
            src_lo = fnv1a64(&v.to_le_bytes(), src_lo);
        }
        let mut src_hi = FNV1A64_BASIS;
        for v in [
            self.ib_size_bytes as u64,
            self.vb0_size_bytes as u64,
            self.start_index as u64,
            self.index_count as u64,
            self.base_vertex as i64 as u64,
            self.vb0_stride as u64,
            self.ib_format as u64,
        ] {
            src_hi = fnv1a64(&v.to_le_bytes(), src_hi);
        }

        let effective_content = if content_fp != 0 {
            content_fp
        } else {
            fnv1a64(&src_hi.to_le_bytes(), src_lo)
        };

        VgMeshKey {
            format_version: CVG_VERSION,
            lod_index: 0,
            material_section: (self.ps_hash & 0xFFFF_FFFF) as u32,
            vb_stride: self.vb0_stride,
            ib_format: if self.ib_format == 57 { 16 } else { 32 }, // DXGI_FORMAT_R16_UINT=57, R32_UINT=42
            index_count: self.index_count,
            base_vertex: self.base_vertex,
            flags: 0,
            source_hash_lo: src_lo,
            source_hash_hi: src_hi,
            content_hash: effective_content,
            builder_params_hash,
        }
    }

    /// Distinguishes two instances of the exact same mesh by their start instance,
    /// material tables, and packet span origin.
    pub fn instance_fingerprint(&self, table0_gpu: u64, table18_gpu: u64) -> u64 {
        let mut h = FNV1A64_BASIS;
        for v in [
            self.start_instance as u64,
            self.instance_count as u64,
            table0_gpu,
            table18_gpu,
            self.packet_span_begin,
            self.pso_ptr as u64,
        ] {
            h = fnv1a64(&v.to_le_bytes(), h);
        }
        h
    }
}

/// Computes conservative Frobenius/spectral upper bound on the linear 3x3 stretch of a 4x4 row-major matrix,
/// matching `cvr::vg::compute_matrix_stretch_bound` in C++.
pub fn matrix_stretch_upper_bound(m: &[f32; 16]) -> f32 {
    let mut frob2 = 0.0f64;
    let mut row_sums = [0.0f64; 3];
    let mut col_sums = [0.0f64; 3];
    for r in 0..3 {
        for c in 0..3 {
            let v = m[r * 4 + c] as f64;
            frob2 += v * v;
            row_sums[r] += v.abs();
            col_sums[c] += v.abs();
        }
    }
    let r0 = (m[0] as f64).powi(2) + (m[1] as f64).powi(2) + (m[2] as f64).powi(2);
    let r1 = (m[4] as f64).powi(2) + (m[5] as f64).powi(2) + (m[6] as f64).powi(2);
    let r2 = (m[8] as f64).powi(2) + (m[9] as f64).powi(2) + (m[10] as f64).powi(2);
    let d01 = (m[0] as f64 * m[4] as f64 + m[1] as f64 * m[5] as f64 + m[2] as f64 * m[6] as f64).abs();
    let d02 = (m[0] as f64 * m[8] as f64 + m[1] as f64 * m[9] as f64 + m[2] as f64 * m[10] as f64).abs();
    let d12 = (m[4] as f64 * m[8] as f64 + m[5] as f64 * m[9] as f64 + m[6] as f64 * m[10] as f64).abs();
    let max_r = r0.max(r1).max(r2);
    if d01 + d02 + d12 <= 1e-4 * max_r.max(1.0) {
        return max_r.sqrt() as f32;
    }
    let norm_frob = frob2.sqrt();
    let norm_1 = col_sums[0].max(col_sums[1]).max(col_sums[2]);
    let norm_inf = row_sums[0].max(row_sums[1]).max(row_sums[2]);
    norm_frob.min((norm_1 * norm_inf).sqrt()) as f32
}

/// Determinant of the upper 3x3 transform (negative => mirrored winding!).
pub fn matrix_det3x3(m: &[f32; 16]) -> f32 {
    m[0] * (m[5] * m[10] - m[6] * m[9])
        - m[1] * (m[4] * m[10] - m[6] * m[8])
        + m[2] * (m[4] * m[9] - m[5] * m[8])
}
