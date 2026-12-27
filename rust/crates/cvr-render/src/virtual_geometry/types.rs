//! Byte-exact ABI structures shared between Rust (`cvr-render` / `cvr-gpu`),
//! C++20 (`tools/virtual_geometry/include/vg_types.hpp`), and HLSL SM 6.5/6.6
//! (`rust/shaders/hlsl/vg_common.hlsli`).

pub const CVG_MAGIC: u32 = 0x3147_5643; // "CVG1"
pub const CVG_VERSION: u32 = 1;
pub const VG_INVALID_ID: u32 = 0xFFFF_FFFF;
pub const MAX_CLUSTER_VERTS: u32 = 128;
pub const MAX_CLUSTER_TRIS: u32 = 128;
pub const MAX_DAG_LEVELS: u32 = 16;
pub const MAX_PAGE_BYTES: u32 = 128 * 1024;

// Cluster flags
pub const CLUSTER_FLAG_CONE_VALID: u32 = 1 << 0;
pub const CLUSTER_FLAG_IS_LEAF: u32 = 1 << 1;
pub const CLUSTER_FLAG_IS_ROOT: u32 = 1 << 2;
pub const CLUSTER_FLAG_TWO_SIDED: u32 = 1 << 3;
pub const CLUSTER_FLAG_ALPHA_TEST: u32 = 1 << 4;
pub const CLUSTER_FLAG_THIN_LOCKED: u32 = 1 << 5;

// Instance flags
pub const INSTANCE_FLAG_MIRRORED: u32 = 1 << 0;
pub const INSTANCE_FLAG_TWO_SIDED: u32 = 1 << 1;
pub const INSTANCE_FLAG_ALPHA_TEST: u32 = 1 << 2;
pub const INSTANCE_FLAG_DYNAMIC: u32 = 1 << 3;
pub const INSTANCE_FLAG_FORCE_LEAF: u32 = 1 << 4;
pub const INSTANCE_FLAG_SHADOW: u32 = 1 << 5;
pub const INSTANCE_FLAG_FRONT_CCW: u32 = 1 << 6;

// Frame flags
pub const FRAME_FLAG_REVERSE_Z: u32 = 1 << 0;
pub const FRAME_FLAG_FRUSTUM: u32 = 1 << 1;
pub const FRAME_FLAG_CONE: u32 = 1 << 2;
pub const FRAME_FLAG_HIZ: u32 = 1 << 3;
pub const FRAME_FLAG_LOD: u32 = 1 << 4;
pub const FRAME_FLAG_FOVEATION: u32 = 1 << 5;
pub const FRAME_FLAG_TWOPASS_2ND: u32 = 1 << 6;
pub const FRAME_FLAG_SPLIT_MASKS: u32 = 1 << 7;
pub const FRAME_FLAG_MULTI_INST_UNION: u32 = 1 << 8;

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VgVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub tangent: [f32; 4],
}
const _: () = assert!(core::mem::size_of::<VgVertex>() == 48);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct VgMeshKey {
    pub format_version: u32,
    pub lod_index: u32,
    pub material_section: u32,
    pub vb_stride: u32,
    pub ib_format: u32,
    pub index_count: u32,
    pub base_vertex: i32,
    pub flags: u32,
    pub source_hash_lo: u64,
    pub source_hash_hi: u64,
    pub content_hash: u64,
    pub builder_params_hash: u64,
}
const _: () = assert!(core::mem::size_of::<VgMeshKey>() == 64);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VgCluster {
    pub bounds_center: [f32; 3],
    pub bounds_radius: f32,

    pub aabb_min: [f32; 3],
    pub vertex_count: u32,

    pub aabb_max: [f32; 3],
    pub triangle_count: u32,

    pub cone_apex: [f32; 3],
    pub cone_cutoff: f32,

    pub cone_axis: [f32; 3],
    pub flags: u32,

    pub lod_bounds_center: [f32; 3],
    pub lod_bounds_radius: f32,

    pub lod_error: f32,
    pub parent_lod_error: f32,
    pub creator_group_id: u32,
    pub parent_group_id: u32,

    pub page_id: u32,
    pub index_offset: u32,
    pub vertex_offset: u32,
    pub material_section: u32,
}
const _: () = assert!(core::mem::size_of::<VgCluster>() == 128);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VgGroup {
    pub lod_bounds_center: [f32; 3],
    pub lod_bounds_radius: f32,

    pub lod_error: f32,
    pub dag_level: u32,
    pub child_cluster_begin: u32,
    pub child_cluster_count: u32,

    pub parent_cluster_begin: u32,
    pub parent_cluster_count: u32,
    pub child_page_id: u32,
    pub parent_page_id: u32,

    pub parent_group_begin: u32,
    pub parent_group_count: u32,
    pub flags: u32,
    pub _pad0: u32,
}
const _: () = assert!(core::mem::size_of::<VgGroup>() == 64);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VgBvhNode {
    pub aabb_min: [f32; 3],
    pub min_lod_error: f32,

    pub aabb_max: [f32; 3],
    pub max_parent_error: f32,

    pub sphere_center: [f32; 3],
    pub sphere_radius: f32,

    pub child_begin: u32,
    pub right_or_count: u32,
    pub is_leaf: u32,
    pub _pad0: u32,
}
const _: () = assert!(core::mem::size_of::<VgBvhNode>() == 64);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VgInstance {
    pub world: [f32; 16],
    pub prev_world: [f32; 16],
    pub inv_world: [f32; 12],
    pub stretch_upper_bound: f32,
    pub mesh_id: u32,
    pub material_id: u32,
    pub flags: u32,
    pub cluster_begin: u32,
    pub cluster_count: u32,
    pub group_begin: u32,
    pub group_count: u32,
    pub generation: u32,
    pub bvh_root_node: u32,
    pub bvh_node_count: u32,
    pub page_offset: u32,
}
const _: () = assert!(core::mem::size_of::<VgInstance>() == 224);
const _: () = assert!(core::mem::offset_of!(VgInstance, page_offset) == 220);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VgEyeCamera {
    pub view_proj: [f32; 16],
    pub prev_view_proj: [f32; 16],
    pub frustum_planes: [[f32; 4]; 6],
    pub eye_pos: [f32; 4],
    pub viewport: [f32; 4],
    pub gaze_dir: [f32; 4],
}
const _: () = assert!(core::mem::size_of::<VgEyeCamera>() == 272);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VgFrameConstants {
    pub eyes: [VgEyeCamera; 2],
    pub error_threshold_px: f32,
    pub fovea_inner_rad: f32,
    pub fovea_outer_rad: f32,
    pub fovea_max_scale: f32,

    pub instance_count: u32,
    pub cluster_count: u32,
    pub group_count: u32,
    pub dag_level: u32,

    pub hiz_width: u32,
    pub hiz_height: u32,
    pub hiz_mips: u32,
    pub flags: u32,

    pub hiz_epsilon: f32,
    pub sw_raster_max_px: f32,
    pub max_visible_clusters: u32,
    pub max_output_indices: u32,

    pub max_page_requests: u32,
    pub frame_index: u32,
    pub page_table_version: u32,
    pub compact_ib_start_index: u32,
}
const _: () = assert!(core::mem::size_of::<VgFrameConstants>() == 624);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VgVisibleCluster {
    pub instance_id: u32,
    pub cluster_id: u32,
    pub eye_mask: u32,
    pub page_slot: u32,
    pub material_id: u32,
    pub flags: u32,
    pub first_output_index: u32,
    pub _pad0: u32,
}
const _: () = assert!(core::mem::size_of::<VgVisibleCluster>() == 32);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VgPageRequest {
    pub mesh_id: u32,
    pub page_id: u32,
    pub priority_bits: u32,
    pub generation: u32,
}
const _: () = assert!(core::mem::size_of::<VgPageRequest>() == 16);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VgDrawIndexedArgs {
    pub index_count_per_instance: u32,
    pub instance_count: u32,
    pub start_index_location: u32,
    pub base_vertex_location: i32,
    pub start_instance_location: u32,
}
const _: () = assert!(core::mem::size_of::<VgDrawIndexedArgs>() == 20);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VgDispatchArgs {
    pub x: u32,
    pub y: u32,
    pub z: u32,
}
const _: () = assert!(core::mem::size_of::<VgDispatchArgs>() == 12);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CvgFileHeader {
    pub magic: u32,
    pub version: u32,
    pub header_crc32: u32,
    pub payload_crc32: u32,

    pub vertex_count: u32,
    pub orig_index_count: u32,
    pub cluster_count: u32,
    pub group_count: u32,

    pub bvh_node_count: u32,
    pub page_count: u32,
    pub root_page_count: u32,
    pub max_dag_level: u32,

    pub page_size_bytes: u32,
    pub max_cluster_verts: u32,
    pub max_cluster_tris: u32,
    pub flags: u32,

    pub key: VgMeshKey,
}
const _: () = assert!(core::mem::size_of::<CvgFileHeader>() == 128);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CvgPageDesc {
    pub page_id: u32,
    pub is_root: u32,
    pub file_offset: u32,
    pub byte_size: u32,

    pub cluster_begin: u32,
    pub cluster_count: u32,
    pub parent_page_id: u32,
    pub crc32: u32,

    pub vertex_begin: u32,
    pub vertex_count: u32,
    pub index_begin: u32,
    pub index_count: u32,
}
const _: () = assert!(core::mem::size_of::<CvgPageDesc>() == 48);

/// IEEE 802.3 CRC32 matching `cvr::vg::crc32_compute` in C++.
pub fn crc32_compute(data: &[u8], seed: u32) -> u32 {
    let mut crc = !seed;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// FNV-1a 64 matching `cvr::vg::fnv1a64` in C++ and `native_recording::fingerprint`.
pub fn fnv1a64(data: &[u8], seed: u64) -> u64 {
    let mut h = seed;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(1_099_511_628_211);
    }
    h
}

pub const FNV1A64_BASIS: u64 = 14_695_981_039_346_656_037;
