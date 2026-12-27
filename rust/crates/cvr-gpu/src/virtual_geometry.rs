//! Virtual Geometry D3D12 GPU runtime (`cvr-gpu`):
//!   - Embeds all 19 validated SM 6.5 / 6.6 DXIL shaders (Hi-Z, DAG LOD, Cull/Compact,
//!     Indexed G-Buffer, Native Mesh & Amplification Shaders, 64-bit Atomic Visibility Buffer HW+SW,
//!     and Analytical-Derivative Material Resolve).
//!   - Queries D3D12 hardware capabilities (`ViewInstancingTier`, `MeshShaderTier`, `ShaderModel`,
//!     `IDXGIAdapter3::QueryVideoMemoryInfo`) to pick the optimal backend with safe fallback.
//!   - Manages fenced GPU scratch rings (`SUBMIT_RING = 6`), command signatures (`DRAW_INDEXED`,
//!     `DISPATCH_MESH`, `DISPATCH`), independent L/R Hi-Z pyramids, and async Copy Queue uploads.
#![allow(unsafe_op_in_unsafe_fn)]

use core::ffi::c_void;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory4, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO,
};

// All 27 signed SM 6.5 / 6.6 DXIL shader binaries compiled by DXC 1.9 (`cargo xtask shaders`).
pub const DXIL_HIZ_COPY_MIP0: &[u8] = include_bytes!("../shaders/vg_hiz_copy_mip0_cs.dxil");
pub const DXIL_HIZ_REDUCE_MIP: &[u8] = include_bytes!("../shaders/vg_hiz_reduce_mip_cs.dxil");
pub const DXIL_DAG_EVAL_LEVEL: &[u8] = include_bytes!("../shaders/vg_dag_eval_level_cs.dxil");
pub const DXIL_BVH_TRAVERSE: &[u8] = include_bytes!("../shaders/vg_bvh_traverse_cs.dxil");
pub const DXIL_SCENE_VIS: &[u8] = include_bytes!("../shaders/vg_scene_vis_cs.dxil");
pub const DXIL_GLOBAL_DAG_EVAL: &[u8] = include_bytes!("../shaders/vg_global_dag_eval_cs.dxil");
pub const DXIL_GLOBAL_CULL_SCATTER: &[u8] = include_bytes!("../shaders/vg_global_cull_scatter_cs.dxil");
pub const DXIL_GLOBAL_PUBLISH_ARGS: &[u8] = include_bytes!("../shaders/vg_global_publish_args_cs.dxil");
pub const DXIL_DEPTH_ONLY_VS: &[u8] = include_bytes!("../shaders/vg_depth_only_vs.dxil");
pub const DXIL_ABI_VERIFY: &[u8] = include_bytes!("../shaders/vg_abi_verify_cs.dxil");
pub const DXIL_REPLAY_COMPARE: &[u8] = include_bytes!("../shaders/vg_replay_compare_cs.dxil");
pub const DXIL_CULL_CLUSTERS: &[u8] = include_bytes!("../shaders/vg_cull_clusters_cs.dxil");
pub const DXIL_SCATTER_COMPACT_IB: &[u8] = include_bytes!("../shaders/vg_scatter_compact_ib_cs.dxil");
pub const DXIL_PUBLISH_INDIRECT_ARGS: &[u8] = include_bytes!("../shaders/vg_publish_indirect_args_cs.dxil");
pub const DXIL_INDEXED_GBUFFER_VS: &[u8] = include_bytes!("../shaders/vg_indexed_gbuffer_vs.dxil");
pub const DXIL_INDEXED_GBUFFER_PS: &[u8] = include_bytes!("../shaders/vg_indexed_gbuffer_ps.dxil");
pub const DXIL_AMP_AS: &[u8] = include_bytes!("../shaders/vg_amp_as.dxil");
pub const DXIL_MESH_MS: &[u8] = include_bytes!("../shaders/vg_mesh_ms.dxil");
pub const DXIL_MESH_FROM_AMP_MS: &[u8] = include_bytes!("../shaders/vg_mesh_from_amp_ms.dxil");
pub const DXIL_MESH_GBUFFER_PS: &[u8] = include_bytes!("../shaders/vg_mesh_gbuffer_ps.dxil");
pub const DXIL_VISBUFFER_HW_VS: &[u8] = include_bytes!("../shaders/vg_visbuffer_hw_vs.dxil");
pub const DXIL_VISBUFFER_HW_PS: &[u8] = include_bytes!("../shaders/vg_visbuffer_hw_ps.dxil");
pub const DXIL_VISBUFFER_SW_CS: &[u8] = include_bytes!("../shaders/vg_visbuffer_sw_cs.dxil");
pub const DXIL_MAT_CLASSIFY_CS: &[u8] = include_bytes!("../shaders/vg_mat_classify_cs.dxil");
pub const DXIL_MAT_DISPATCH_CS: &[u8] = include_bytes!("../shaders/vg_mat_dispatch_cs.dxil");
pub const DXIL_MAT_RESOLVE_FULL_CS: &[u8] = include_bytes!("../shaders/vg_mat_resolve_full_cs.dxil");
pub const DXIL_MAT_RESOLVE_BINNED_CS: &[u8] = include_bytes!("../shaders/vg_mat_resolve_binned_cs.dxil");

pub const ALL_VG_DXIL_BLOBS: [(&str, &[u8]); 27] = [
    ("vg_hiz_copy_mip0_cs", DXIL_HIZ_COPY_MIP0),
    ("vg_hiz_reduce_mip_cs", DXIL_HIZ_REDUCE_MIP),
    ("vg_dag_eval_level_cs", DXIL_DAG_EVAL_LEVEL),
    ("vg_bvh_traverse_cs", DXIL_BVH_TRAVERSE),
    ("vg_scene_vis_cs", DXIL_SCENE_VIS),
    ("vg_global_dag_eval_cs", DXIL_GLOBAL_DAG_EVAL),
    ("vg_global_cull_scatter_cs", DXIL_GLOBAL_CULL_SCATTER),
    ("vg_global_publish_args_cs", DXIL_GLOBAL_PUBLISH_ARGS),
    ("vg_depth_only_vs", DXIL_DEPTH_ONLY_VS),
    ("vg_abi_verify_cs", DXIL_ABI_VERIFY),
    ("vg_replay_compare_cs", DXIL_REPLAY_COMPARE),
    ("vg_cull_clusters_cs", DXIL_CULL_CLUSTERS),
    ("vg_scatter_compact_ib_cs", DXIL_SCATTER_COMPACT_IB),
    ("vg_publish_indirect_args_cs", DXIL_PUBLISH_INDIRECT_ARGS),
    ("vg_indexed_gbuffer_vs", DXIL_INDEXED_GBUFFER_VS),
    ("vg_indexed_gbuffer_ps", DXIL_INDEXED_GBUFFER_PS),
    ("vg_amp_as", DXIL_AMP_AS),
    ("vg_mesh_ms", DXIL_MESH_MS),
    ("vg_mesh_from_amp_ms", DXIL_MESH_FROM_AMP_MS),
    ("vg_mesh_gbuffer_ps", DXIL_MESH_GBUFFER_PS),
    ("vg_visbuffer_hw_vs", DXIL_VISBUFFER_HW_VS),
    ("vg_visbuffer_hw_ps", DXIL_VISBUFFER_HW_PS),
    ("vg_visbuffer_sw_cs", DXIL_VISBUFFER_SW_CS),
    ("vg_mat_classify_cs", DXIL_MAT_CLASSIFY_CS),
    ("vg_mat_dispatch_cs", DXIL_MAT_DISPATCH_CS),
    ("vg_mat_resolve_full_cs", DXIL_MAT_RESOLVE_FULL_CS),
    ("vg_mat_resolve_binned_cs", DXIL_MAT_RESOLVE_BINNED_CS),
];

/// Hardware capabilities verified at device initialization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VgGpuCaps {
    pub view_instancing_tier: u32,
    pub mesh_shader_tier: u32,
    pub shader_model_major: u32,
    pub shader_model_minor: u32,
    pub wave_ops: bool,
    pub sm66_int64_atomics: bool,
    pub enhanced_barriers: bool,
    pub copy_queue_timestamps: bool,
    pub vram_budget_bytes: u64,
    pub vram_usage_bytes: u64,
}

impl VgGpuCaps {
    /// Query live D3D12 device capabilities and local VRAM info via DXGI.
    pub unsafe fn query(device: &ID3D12Device) -> Self {
        let mut caps = Self::default();
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        let mut o3 = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
        let mut o7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        let mut o12 = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        let _ = device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS1,
            &mut o1 as *mut _ as *mut c_void,
            core::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS1>() as u32,
        );
        let _ = device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS3,
            &mut o3 as *mut _ as *mut c_void,
            core::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS3>() as u32,
        );
        if device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS7,
                &mut o7 as *mut _ as *mut c_void,
                core::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS7>() as u32,
            )
            .is_ok()
        {
            caps.mesh_shader_tier = o7.MeshShaderTier.0 as u32;
        }
        if device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                &mut o12 as *mut _ as *mut c_void,
                core::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            )
            .is_ok()
        {
            caps.enhanced_barriers = o12.EnhancedBarriersSupported.as_bool();
        }
        let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
            HighestShaderModel: D3D_SHADER_MODEL_6_8,
        };
        while device
            .CheckFeatureSupport(
                D3D12_FEATURE_SHADER_MODEL,
                &mut sm as *mut _ as *mut c_void,
                core::mem::size_of::<D3D12_FEATURE_DATA_SHADER_MODEL>() as u32,
            )
            .is_err()
            && sm.HighestShaderModel.0 > D3D_SHADER_MODEL_6_0.0
        {
            sm.HighestShaderModel = D3D_SHADER_MODEL(sm.HighestShaderModel.0 - 1);
        }
        caps.view_instancing_tier = o3.ViewInstancingTier.0 as u32;
        caps.shader_model_major = ((sm.HighestShaderModel.0 as u32) >> 4) & 0xF;
        caps.shader_model_minor = (sm.HighestShaderModel.0 as u32) & 0xF;
        caps.wave_ops = o1.WaveOps.as_bool();
        caps.sm66_int64_atomics = caps.shader_model_major > 6
            || (caps.shader_model_major == 6 && caps.shader_model_minor >= 6);
        caps.copy_queue_timestamps = o3.CopyQueueTimestampQueriesSupported.as_bool();

        let (usage, budget) = query_local_vram(device);
        caps.vram_usage_bytes = usage;
        caps.vram_budget_bytes = budget;
        caps
    }

    pub fn supports_mesh_shaders(&self) -> bool {
        self.mesh_shader_tier >= 10 && self.view_instancing_tier >= 2
    }

    pub fn supports_visbuffer_hybrid(&self) -> bool {
        self.sm66_int64_atomics
    }
}

/// Queries live local VRAM usage and budget (`IDXGIAdapter3::QueryVideoMemoryInfo`).
pub unsafe fn query_local_vram(device: &ID3D12Device) -> (u64, u64) {
    let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory4>() else {
        return (0, 0);
    };
    let luid = device.GetAdapterLuid();
    let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter3>(luid) else {
        return (0, 0);
    };
    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    if adapter
        .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
        .is_ok()
    {
        (info.CurrentUsage, info.Budget)
    } else {
        (0, 0)
    }
}

/// GPU pipelines & command signatures created lazily on the game's live D3D12 device.
pub struct VgGpuPipelines {
    pub caps: VgGpuCaps,
    pub rs_hiz: ID3D12RootSignature,
    pub rs_vg: ID3D12RootSignature,
    pub rs_replay_compare: ID3D12RootSignature,
    pub pso_hiz_copy: ID3D12PipelineState,
    pub pso_hiz_reduce: ID3D12PipelineState,
    pub pso_dag_eval: ID3D12PipelineState,
    pub pso_bvh_traverse: ID3D12PipelineState,
    pub pso_scene_vis: ID3D12PipelineState,
    pub pso_global_dag_eval: ID3D12PipelineState,
    pub pso_global_cull_scatter: ID3D12PipelineState,
    pub pso_global_publish_args: ID3D12PipelineState,
    pub pso_depth_only_cw: Option<ID3D12PipelineState>,
    pub pso_depth_only_ccw: Option<ID3D12PipelineState>,
    pub pso_replay_compare: ID3D12PipelineState,
    pub pso_cull: ID3D12PipelineState,
    pub pso_scatter: ID3D12PipelineState,
    pub pso_publish: ID3D12PipelineState,
    pub pso_mesh: Option<ID3D12PipelineState>,
    pub pso_amp_mesh: Option<ID3D12PipelineState>,
    pub pso_mesh_depth_cw: Option<ID3D12PipelineState>,
    pub pso_mesh_depth_ccw: Option<ID3D12PipelineState>,
    pub pso_vis_hw: Option<ID3D12PipelineState>,
    pub pso_vis_sw: Option<ID3D12PipelineState>,
    pub pso_mat_classify: Option<ID3D12PipelineState>,
    pub pso_mat_dispatch: Option<ID3D12PipelineState>,
    pub pso_mat_resolve_full: Option<ID3D12PipelineState>,
    pub pso_mat_resolve_binned: Option<ID3D12PipelineState>,
    pub sig_draw_indexed: ID3D12CommandSignature,
    pub sig_depth_indirect: Option<ID3D12CommandSignature>,
    pub sig_dispatch_mesh: Option<ID3D12CommandSignature>,
    pub sig_dispatch: ID3D12CommandSignature,
    pub copy_queue: Option<ID3D12CommandQueue>,
    pub copy_fence: Option<ID3D12Fence>,
    pub gfx_fence: Option<ID3D12Fence>,
}

// SAFETY: D3D12 root signatures, PSOs, command signatures, queues, and fences are free-threaded COM objects.
unsafe impl Send for VgGpuPipelines {}
unsafe impl Sync for VgGpuPipelines {}

fn serialize_rs(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER],
    flags: D3D12_ROOT_SIGNATURE_FLAGS,
) -> Option<ID3D12RootSignature> {
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: core::ptr::null(),
        Flags: flags,
    };
    let (mut blob, mut err): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    // SAFETY: valid descriptor.
    unsafe {
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut err))
            .ok()?;
        let blob = blob?;
        device
            .CreateRootSignature(
                0,
                core::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()),
            )
            .ok()
    }
}

fn make_cs_pso(
    device: &ID3D12Device,
    rs: &ID3D12RootSignature,
    dxil: &[u8],
) -> Option<ID3D12PipelineState> {
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: core::mem::ManuallyDrop::new(Some(rs.clone())),
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: dxil.as_ptr().cast(),
            BytecodeLength: dxil.len(),
        },
        NodeMask: 0,
        CachedPSO: D3D12_CACHED_PIPELINE_STATE::default(),
        Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
    };
    // SAFETY: desc holds valid root signature & DXIL bytes for duration of CreateComputePipelineState.
    let res = unsafe { device.CreateComputePipelineState(&desc) }.ok();
    let _ = core::mem::ManuallyDrop::into_inner(desc.pRootSignature);
    res
}

impl VgGpuPipelines {
    /// Initializes all Virtual Geometry GPU pipelines, command signatures, and async Copy Queue.
    /// Automatically disables optional Mesh Shader / SM 6.6 VisBuffer pipelines on older GPUs.
    pub unsafe fn create(device: &ID3D12Device) -> Option<Self> {
        let caps = VgGpuCaps::query(device);
        if caps.shader_model_major < 6 || (caps.shader_model_major == 6 && caps.shader_model_minor < 6) {
            return None;
        }

        // Hi-Z root sig: b0 (8 constants), t0 (SRV), u0 (UAV)
        let hiz_srv = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let hiz_uav = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let hiz_params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 8,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &hiz_srv,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &hiz_uav,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let rs_hiz = serialize_rs(device, &hiz_params, D3D12_ROOT_SIGNATURE_FLAG_NONE)?;

        // Unified VG root sig: b0 CBV, b1 4 constants, t0..t7 SRV table, u0..u7 UAV table
        let vg_srv = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 8,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let vg_uav = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 8,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let vg_params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 1,
                        RegisterSpace: 0,
                        Num32BitValues: 4,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &vg_srv,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &vg_uav,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let rs_vg = serialize_rs(device, &vg_params, D3D12_ROOT_SIGNATURE_FLAG_NONE)?;

        // Replay comparator root sig: b0 (4 constants), t0..t11 SRV table (12), u0 UAV table (1)
        let rep_srv = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 12,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let rep_uav = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let rep_params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 4,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &rep_srv,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &rep_uav,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let rs_replay_compare = serialize_rs(device, &rep_params, D3D12_ROOT_SIGNATURE_FLAG_NONE)?;

        let pso_hiz_copy = make_cs_pso(device, &rs_hiz, DXIL_HIZ_COPY_MIP0)?;
        let pso_hiz_reduce = make_cs_pso(device, &rs_hiz, DXIL_HIZ_REDUCE_MIP)?;
        let pso_dag_eval = make_cs_pso(device, &rs_vg, DXIL_DAG_EVAL_LEVEL)?;
        let pso_bvh_traverse = make_cs_pso(device, &rs_vg, DXIL_BVH_TRAVERSE)?;
        let pso_scene_vis = make_cs_pso(device, &rs_vg, DXIL_SCENE_VIS)?;
        let pso_global_dag_eval = make_cs_pso(device, &rs_vg, DXIL_GLOBAL_DAG_EVAL)?;
        let pso_global_cull_scatter = make_cs_pso(device, &rs_vg, DXIL_GLOBAL_CULL_SCATTER)?;
        let pso_global_publish_args = make_cs_pso(device, &rs_vg, DXIL_GLOBAL_PUBLISH_ARGS)?;
        let pso_depth_only_cw = make_depth_only_stereo_pso(device, &rs_vg, DXIL_DEPTH_ONLY_VS, false);
        let pso_depth_only_ccw = make_depth_only_stereo_pso(device, &rs_vg, DXIL_DEPTH_ONLY_VS, true);
        let pso_replay_compare = make_cs_pso(device, &rs_replay_compare, DXIL_REPLAY_COMPARE)?;
        let pso_cull = make_cs_pso(device, &rs_vg, DXIL_CULL_CLUSTERS)?;
        let pso_scatter = make_cs_pso(device, &rs_vg, DXIL_SCATTER_COMPACT_IB)?;
        let pso_publish = make_cs_pso(device, &rs_vg, DXIL_PUBLISH_INDIRECT_ARGS)?;

        // Stage 9 Native Mesh Shader Stereo PSOs (matching REDengine G-buffer MRT formats + D32_S8X24 & Depth-Only!)
        let (pso_mesh, pso_amp_mesh, pso_mesh_depth_cw, pso_mesh_depth_ccw) = if caps.supports_mesh_shaders() {
            (
                make_mesh_stereo_pso(device, &rs_vg, None, DXIL_MESH_MS, Some(DXIL_MESH_GBUFFER_PS), false),
                make_mesh_stereo_pso(device, &rs_vg, Some(DXIL_AMP_AS), DXIL_MESH_FROM_AMP_MS, Some(DXIL_MESH_GBUFFER_PS), false),
                make_mesh_stereo_pso(device, &rs_vg, None, DXIL_MESH_MS, None, false),
                make_mesh_stereo_pso(device, &rs_vg, None, DXIL_MESH_MS, None, true),
            )
        } else {
            (None, None, None, None)
        };

        let (pso_vis_hw, pso_vis_sw, pso_mat_classify, pso_mat_dispatch, pso_mat_resolve_full, pso_mat_resolve_binned) =
            if caps.supports_visbuffer_hybrid() {
                (
                    make_vis_hw_pso(device, &rs_vg, DXIL_VISBUFFER_HW_VS, DXIL_VISBUFFER_HW_PS),
                    make_cs_pso(device, &rs_vg, DXIL_VISBUFFER_SW_CS),
                    make_cs_pso(device, &rs_vg, DXIL_MAT_CLASSIFY_CS),
                    make_cs_pso(device, &rs_vg, DXIL_MAT_DISPATCH_CS),
                    make_cs_pso(device, &rs_vg, DXIL_MAT_RESOLVE_FULL_CS),
                    make_cs_pso(device, &rs_vg, DXIL_MAT_RESOLVE_BINNED_CS),
                )
            } else {
                (None, None, None, None, None, None)
            };

        let make_sig = |ty: D3D12_INDIRECT_ARGUMENT_TYPE, stride: u32| -> Option<ID3D12CommandSignature> {
            let arg = D3D12_INDIRECT_ARGUMENT_DESC {
                Type: ty,
                Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0::default(),
            };
            let desc = D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: stride,
                NumArgumentDescs: 1,
                pArgumentDescs: &arg,
                NodeMask: 0,
            };
            let mut sig: Option<ID3D12CommandSignature> = None;
            device.CreateCommandSignature(&desc, None, &mut sig).ok()?;
            sig
        };

        let sig_draw_indexed = make_sig(
            D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED,
            core::mem::size_of::<D3D12_DRAW_INDEXED_ARGUMENTS>() as u32,
        )?;
        // Multi-draw ExecuteIndirect signature for Stage 3 Depth Prepass Mega-Buffer:
        // [0] CONSTANT (root param 1, offset 0, 1 uint = instance_slot), [1] DRAW_INDEXED (20B) => stride 24B!
        let sig_depth_indirect = {
            let mut arg0 = D3D12_INDIRECT_ARGUMENT_DESC {
                Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
                ..Default::default()
            };
            arg0.Anonymous.Constant = D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
                RootParameterIndex: 1,
                DestOffsetIn32BitValues: 0,
                Num32BitValuesToSet: 1,
            };
            let arg1 = D3D12_INDIRECT_ARGUMENT_DESC {
                Type: D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED,
                ..Default::default()
            };
            let args = [arg0, arg1];
            let desc = D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: 4 + core::mem::size_of::<D3D12_DRAW_INDEXED_ARGUMENTS>() as u32,
                NumArgumentDescs: 2,
                pArgumentDescs: args.as_ptr(),
                NodeMask: 0,
            };
            let mut sig: Option<ID3D12CommandSignature> = None;
            device.CreateCommandSignature(&desc, &rs_vg, &mut sig).ok().and(sig)
        };
        let sig_dispatch_mesh = if caps.supports_mesh_shaders() {
            make_sig(
                D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,
                core::mem::size_of::<D3D12_DISPATCH_MESH_ARGUMENTS>() as u32,
            )
        } else {
            None
        };
        let sig_dispatch = make_sig(
            D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH,
            core::mem::size_of::<D3D12_DISPATCH_ARGUMENTS>() as u32,
        )?;

        let copy_queue_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COPY,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        };
        let copy_queue: Option<ID3D12CommandQueue> = device.CreateCommandQueue(&copy_queue_desc).ok();
        let copy_fence: Option<ID3D12Fence> = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok();
        let gfx_fence: Option<ID3D12Fence> = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok();

        Some(Self {
            caps,
            rs_hiz,
            rs_vg,
            rs_replay_compare,
            pso_hiz_copy,
            pso_hiz_reduce,
            pso_dag_eval,
            pso_bvh_traverse,
            pso_scene_vis,
            pso_global_dag_eval,
            pso_global_cull_scatter,
            pso_global_publish_args,
            pso_depth_only_cw,
            pso_depth_only_ccw,
            pso_replay_compare,
            pso_cull,
            pso_scatter,
            pso_publish,
            pso_mesh,
            pso_amp_mesh,
            pso_mesh_depth_cw,
            pso_mesh_depth_ccw,
            pso_vis_hw,
            pso_vis_sw,
            pso_mat_classify,
            pso_mat_dispatch,
            pso_mat_resolve_full,
            pso_mat_resolve_binned,
            sig_draw_indexed,
            sig_depth_indirect,
            sig_dispatch_mesh,
            sig_dispatch,
            copy_queue,
            copy_fence,
            gfx_fence,
        })
    }
}

/// Builds a Stage 10 Hardware Visibility Buffer PSO (no RTVs, SM 6.6 64-bit atomic UAV writes).
unsafe fn make_vis_hw_pso(
    device: &ID3D12Device,
    rs: &ID3D12RootSignature,
    vs: &[u8],
    ps: &[u8],
) -> Option<ID3D12PipelineState> {
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
    let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC::default();
    desc.pRootSignature = core::mem::ManuallyDrop::new(Some(rs.clone()));
    desc.VS = D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() };
    desc.PS = D3D12_SHADER_BYTECODE { pShaderBytecode: ps.as_ptr().cast(), BytecodeLength: ps.len() };
    desc.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
    desc.SampleMask = u32::MAX;
    desc.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
    desc.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
    desc.RasterizerState.FrontCounterClockwise = false.into();
    desc.RasterizerState.DepthClipEnable = true.into();
    desc.DepthStencilState.DepthEnable = false.into();
    desc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    desc.NumRenderTargets = 0;
    desc.DSVFormat = DXGI_FORMAT_UNKNOWN;
    desc.SampleDesc = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
    let res = device.CreateGraphicsPipelineState(&desc).ok();
    let _ = core::mem::ManuallyDrop::into_inner(desc.pRootSignature);
    res
}

/// Builds a Stage 9 Stereo View-Instanced Mesh Shader PSO (`ID3D12Device2::CreatePipelineState`).
/// When `ps_dxil` is `None`, creates a Depth-Only Stereo Mesh Shader PSO (`NumRenderTargets = 0`, `D32_FLOAT_S8X24_UINT`).
unsafe fn make_mesh_stereo_pso(
    device: &ID3D12Device,
    rs: &ID3D12RootSignature,
    as_dxil: Option<&[u8]>,
    ms_dxil: &[u8],
    ps_dxil: Option<&[u8]>,
    front_ccw: bool,
) -> Option<ID3D12PipelineState> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Dxgi::Common::*;
    let dev2: ID3D12Device2 = device.cast().ok()?;
    #[repr(C, align(8))]
    struct Sub<T> {
        ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE,
        val: T,
    }
    #[repr(C)]
    struct Stream {
        rs: Sub<*mut c_void>,
        as_bc: Sub<D3D12_SHADER_BYTECODE>,
        ms_bc: Sub<D3D12_SHADER_BYTECODE>,
        ps_bc: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        rast: Sub<D3D12_RASTERIZER_DESC>,
        ds: Sub<D3D12_DEPTH_STENCIL_DESC>,
        rtvs: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samp: Sub<DXGI_SAMPLE_DESC>,
        vi: Sub<D3D12_VIEW_INSTANCING_DESC>,
    }
    let locs = [
        D3D12_VIEW_INSTANCE_LOCATION { ViewportArrayIndex: 0, RenderTargetArrayIndex: 0 },
        D3D12_VIEW_INSTANCE_LOCATION { ViewportArrayIndex: 1, RenderTargetArrayIndex: 0 },
    ];
    let mut blend = D3D12_BLEND_DESC::default();
    for i in 0..4 {
        blend.RenderTarget[i].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
    }
    let mut rast = D3D12_RASTERIZER_DESC::default();
    rast.FillMode = D3D12_FILL_MODE_SOLID;
    rast.CullMode = if ps_dxil.is_some() { D3D12_CULL_MODE_NONE } else { D3D12_CULL_MODE_BACK };
    rast.FrontCounterClockwise = front_ccw.into();
    rast.DepthClipEnable = true.into();
    let mut ds = D3D12_DEPTH_STENCIL_DESC::default();
    ds.DepthEnable = true.into();
    ds.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
    ds.DepthFunc = D3D12_COMPARISON_FUNC_GREATER_EQUAL;
    let mut rtvs = D3D12_RT_FORMAT_ARRAY {
        NumRenderTargets: if ps_dxil.is_some() { 4 } else { 0 },
        RTFormats: [DXGI_FORMAT_UNKNOWN; 8],
    };
    if ps_dxil.is_some() {
        rtvs.RTFormats[0] = DXGI_FORMAT_R10G10B10A2_UNORM;
        rtvs.RTFormats[1] = DXGI_FORMAT_R10G10B10A2_UNORM;
        rtvs.RTFormats[2] = DXGI_FORMAT_R8G8B8A8_UNORM;
        rtvs.RTFormats[3] = DXGI_FORMAT_R16G16_FLOAT;
    }
    let mut stream = Stream {
        rs: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, val: rs.as_raw() },
        as_bc: Sub {
            ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS,
            val: match as_dxil {
                Some(b) => D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr().cast(), BytecodeLength: b.len() },
                None => D3D12_SHADER_BYTECODE::default(),
            },
        },
        ms_bc: Sub {
            ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS,
            val: D3D12_SHADER_BYTECODE { pShaderBytecode: ms_dxil.as_ptr().cast(), BytecodeLength: ms_dxil.len() },
        },
        ps_bc: Sub {
            ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS,
            val: match ps_dxil {
                Some(b) => D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr().cast(), BytecodeLength: b.len() },
                None => D3D12_SHADER_BYTECODE::default(),
            },
        },
        blend: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, val: blend },
        rast: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, val: rast },
        ds: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, val: ds },
        rtvs: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, val: rtvs },
        dsv: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, val: DXGI_FORMAT_D32_FLOAT_S8X24_UINT },
        samp: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, val: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 } },
        vi: Sub {
            ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VIEW_INSTANCING,
            val: D3D12_VIEW_INSTANCING_DESC {
                ViewInstanceCount: 2,
                pViewInstanceLocations: locs.as_ptr(),
                Flags: D3D12_VIEW_INSTANCING_FLAG_ENABLE_VIEW_INSTANCE_MASKING,
            },
        },
    };
    let sd = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: core::mem::size_of::<Stream>(),
        pPipelineStateSubobjectStream: (&raw mut stream).cast(),
    };
    dev2.CreatePipelineState(&sd).ok()
}

/// Builds a Stereo View-Instanced Depth-Only Mega-Buffer PSO (`SV_ViewID`, 2 views, PS=None, Reverse-Z GREATER_EQUAL).
unsafe fn make_depth_only_stereo_pso(
    device: &ID3D12Device,
    rs: &ID3D12RootSignature,
    vs_dxil: &[u8],
    front_ccw: bool,
) -> Option<ID3D12PipelineState> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Dxgi::Common::*;
    let dev2: ID3D12Device2 = device.cast().ok()?;
    #[repr(C, align(8))]
    struct Sub<T> {
        ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE,
        val: T,
    }
    #[repr(C)]
    struct Stream {
        rs: Sub<*mut c_void>,
        vs_bc: Sub<D3D12_SHADER_BYTECODE>,
        rast: Sub<D3D12_RASTERIZER_DESC>,
        ds: Sub<D3D12_DEPTH_STENCIL_DESC>,
        topo: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
        dsv: Sub<DXGI_FORMAT>,
        samp: Sub<DXGI_SAMPLE_DESC>,
        vi: Sub<D3D12_VIEW_INSTANCING_DESC>,
    }
    let locs = [
        D3D12_VIEW_INSTANCE_LOCATION { ViewportArrayIndex: 0, RenderTargetArrayIndex: 0 },
        D3D12_VIEW_INSTANCE_LOCATION { ViewportArrayIndex: 1, RenderTargetArrayIndex: 0 },
    ];
    let mut rast = D3D12_RASTERIZER_DESC::default();
    rast.FillMode = D3D12_FILL_MODE_SOLID;
    rast.CullMode = D3D12_CULL_MODE_BACK;
    rast.FrontCounterClockwise = front_ccw.into();
    rast.DepthClipEnable = true.into();
    let mut ds = D3D12_DEPTH_STENCIL_DESC::default();
    ds.DepthEnable = true.into();
    ds.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
    ds.DepthFunc = D3D12_COMPARISON_FUNC_GREATER_EQUAL;
    let mut stream = Stream {
        rs: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, val: rs.as_raw() },
        vs_bc: Sub {
            ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS,
            val: D3D12_SHADER_BYTECODE { pShaderBytecode: vs_dxil.as_ptr().cast(), BytecodeLength: vs_dxil.len() },
        },
        rast: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, val: rast },
        ds: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, val: ds },
        topo: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, val: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE },
        dsv: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, val: DXGI_FORMAT_D32_FLOAT_S8X24_UINT },
        samp: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, val: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 } },
        vi: Sub {
            ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VIEW_INSTANCING,
            val: D3D12_VIEW_INSTANCING_DESC {
                ViewInstanceCount: 2,
                pViewInstanceLocations: locs.as_ptr(),
                Flags: D3D12_VIEW_INSTANCING_FLAG_ENABLE_VIEW_INSTANCE_MASKING,
            },
        },
    };
    let sd = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: core::mem::size_of::<Stream>(),
        pPipelineStateSubobjectStream: (&raw mut stream).cast(),
    };
    dev2.CreatePipelineState(&sd).ok()
}

/// Validates that a DXIL container carries the `DXBC` magic and a non-zero validator digest.
pub fn is_signed_dxil(bytes: &[u8]) -> bool {
    bytes.len() >= 32 && &bytes[..4] == b"DXBC" && bytes[4..20].iter().any(|&b| b != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_19_vg_dxil_shaders_are_signed() {
        for (name, bytes) in ALL_VG_DXIL_BLOBS {
            assert!(is_signed_dxil(bytes), "{name}.dxil must be a signed DXBC/DXIL container");
        }
    }
}
