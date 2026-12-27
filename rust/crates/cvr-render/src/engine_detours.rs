//! Engine detours whose hooks and originals are Rust's, registered from Rust (formerly the CVR_DETOUR lines of
//! src/Stereo/SubmitChain.cpp, GameThreadQueues.cpp, UpscalerViews.cpp, EngineStereoSdk.cpp, RenderGraphShape.cpp,
//! ViewChainTimeline.cpp, AsymProjection.cpp, Dlss.cpp, FrameGraph.cpp, NodeDispatch.cpp, CullVisibility.cpp, ViewReuse.cpp, EngineStereo.cpp, NativeSceneUpdate.cpp, NativeBoundsTrace.cpp, src/Hooks/SeamlessLoading.cpp
//! and MenuMode.cpp, src/Lobby/StartScreen.cpp, PlayerBody.cpp and MenuLobby.cpp): one call at the C++ half's static
//! initialisation (src/Stereo/DetourRegistry.cpp), before the install pass. The game thread's counter wait
//! (0x5D3CFC) is registered by the queues before the timeline, the order of the .cpp files' static initialisation
//! (the newest registration of an RVA installs first).

use core::ffi::c_void;
use core::ptr::{addr_of_mut, null_mut};
use cvr_engine::detours::{register, WantedFn};

// The hooks and originals of cvr-rig (the VRIK build's), by symbol; the rest are this crate's.
extern "C" {
    fn cvr_seamless_can_finish();
    static mut cvr_seamless_can_finish_original: *mut c_void;
    fn cvr_seamless_can_finish_iface();
    static mut cvr_seamless_can_finish_iface_original: *mut c_void;
    fn cvr_seamless_world_loaded_iface();
    static mut cvr_seamless_world_loaded_iface_original: *mut c_void;
    fn cvr_menu_source_get_entry();
    fn cvr_menu_mode_get_entry();
    static mut cvr_menu_source_get_original: usize;
    static mut cvr_menu_mode_get_original: usize;
    fn cvr_menu_source_enabled() -> bool;
    fn cvr_menu_mode_getter_enabled() -> bool;
    fn cvr_player_body_spawn();
    static cvr_player_body_spawn_original: core::sync::atomic::AtomicPtr<c_void>;
}
// The scene update's and the bounds trace's asm thunks and their C-named originals (src/Hooks/*.asm and the .cpp files).
extern "C" {
    fn CvrSceneUpdateQueueDetour();
    static mut CvrSceneUpdateQueueOriginal: *mut c_void;
    fn CvrSceneUpdateProducerDetour();
    static mut CvrSceneUpdateProducerOriginal: *mut c_void;
    fn CvrSceneUpdateGeneralDetour();
    static mut CvrSceneUpdateGeneralOriginal: *mut c_void;
    fn CvrSceneUpdatePreDetour();
    static mut CvrSceneUpdatePreOriginal: *mut c_void;
    fn CvrSceneUpdateMembershipDetour();
    static mut CvrSceneUpdateMembershipOriginal: *mut c_void;
    fn CvrSceneUpdatePostDetour();
    static mut CvrSceneUpdatePostOriginal: *mut c_void;
    fn CvrSceneUpdateGeneralRunnerDetour();
    static mut CvrSceneUpdateGeneralRunnerOriginal: *mut c_void;
    fn CvrSceneUpdateLaneRunnerDetour();
    static mut CvrSceneUpdateLaneRunnerOriginal: *mut c_void;
    fn CvrBoundsDetour();
    static mut CvrBoundsOriginal: *mut c_void;
    fn CvrParticleDetour();
    static mut CvrParticleOriginal: *mut c_void;
    fn cvr_su_wanted() -> bool;
    fn cvr_bt_compatible(which: u32) -> bool;
}
// The scoped native draw origin (formerly src/Stereo/NativeDrawOrigin.cpp's data, predicate and callbacks): the thunk's
// original and the caller it expects, both read by the thunk (asm_thunks/native_draw_origin_thunk.rs) by symbol, and the
// callbacks it calls around the native draw.
#[no_mangle]
pub static mut CvrNativeDrawOriginal: *mut c_void = null_mut();
/// The draw's origin entered (its registers read while early depth draws; an empty origin otherwise).
///
/// # Safety
/// `frame` is the thunk's saved entry frame.
#[no_mangle]
pub unsafe extern "C" fn CvrNativeDrawBefore(frame: *const crate::draw_origin::DrawEntryFrame) {
    let origin = if crate::early_depth_native::cvr_ned_drawing() && !frame.is_null() {
        // SAFETY: the process image's handle.
        let base = unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) }.map_or(0, |m| m.0 as u64);
        // SAFETY: the thunk's frame.
        crate::draw_origin::origin_from_entry(unsafe { &*frame }, base)
    } else {
        crate::draw_origin::DrawOrigin::default()
    };
    // SAFETY: a local origin.
    unsafe { crate::geometry_packets::cvr_gp_draw_origin(&origin) };
}
/// The draw's origin left.
#[no_mangle]
pub extern "C" fn CvrNativeDrawAfter() {
    // SAFETY: null leaves the innermost origin.
    unsafe { crate::geometry_packets::cvr_gp_draw_origin(core::ptr::null()) };
}
#[no_mangle]
pub static mut CvrNativeDrawExpectedCaller: u64 = 0;
extern "C" {
    fn CvrNativeDrawDetour();
}
/// OriginCompatible: the paired root asked for, the game code's draw origin contract held; the expected caller and
/// CyberpunkVR_GeometryOriginCompatible (1 valid, 2 not) written either way once asked.
extern "C" fn draw_origin_compatible() -> bool {
    if std::env::var_os("CVR_STEREO_PAIRED_ROOT").is_none() {
        return false;
    }
    // SAFETY: the executable's own module handle.
    let base = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(core::ptr::null()) } as u64;
    let valid = crate::stereo_code::cvr_stereo_code(0, base);
    // SAFETY: written at the install pass, before the thunk is enabled.
    unsafe { CvrNativeDrawExpectedCaller = if valid { base + 0x33_5496 } else { 0 } };
    crate::declared_moved_exports::CyberpunkVR_GeometryOriginCompatible.store(if valid { 1 } else { 2 }, core::sync::atomic::Ordering::SeqCst);
    valid
}
// The render graph cache lookup's thunk original (asm_thunks/render_graph_cache_thunk.rs reads it by symbol; formerly
// src/Stereo/RenderParity.cpp's) and its site check.
#[no_mangle]
pub static mut CvrRenderGraphCacheOriginal: *mut c_void = null_mut();
extern "C" {
    fn CvrRenderGraphCacheDetour();
}
/// CacheSiteMatches: the lookup's prologue at its RVA.
extern "C" fn graph_cache_site_matches() -> bool {
    const BYTES: [u8; 24] = [
        0x4c, 0x89, 0x44, 0x24, 0x18, 0x89, 0x54, 0x24, 0x10, 0x53, 0x57, 0x41, 0x54, 0x41, 0x55, 0x48, 0x83, 0xec, 0x48, 0x45, 0x33, 0xed,
        0x41, 0x8b,
    ];
    // SAFETY: the executable's own module handle and its code at the lookup's RVA (the image's text is mapped).
    unsafe {
        let base = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(core::ptr::null()) as usize;
        base != 0 && core::slice::from_raw_parts((base + 0x354_CDE0) as *const u8, BYTES.len()) == BYTES
    }
}
extern "C" fn collector_wanted() -> bool {
    crate::collector_probe::cvr_ccp_wanted(0)
}
extern "C" fn query_wanted() -> bool {
    crate::collector_probe::cvr_ccp_wanted(1)
}
extern "C" fn scene_update_wanted() -> bool {
    // SAFETY: a plain query.
    unsafe { cvr_su_wanted() }
}
extern "C" fn bounds_compatible() -> bool {
    // SAFETY: a plain query.
    unsafe { cvr_bt_compatible(0) }
}
extern "C" fn particle_compatible() -> bool {
    // SAFETY: a plain query.
    unsafe { cvr_bt_compatible(1) }
}
use crate::game_thread_queues as gt;
use crate::submit_chain as submit;
use crate::view_chain_timeline as timeline;

extern "C" fn menu_source_wanted() -> bool {
    // SAFETY: a plain query.
    unsafe { cvr_menu_source_enabled() }
}
extern "C" fn menu_mode_wanted() -> bool {
    // SAFETY: a plain query.
    unsafe { cvr_menu_mode_getter_enabled() }
}
/// engine_stereo::Enabled.
extern "C" fn engine_stereo_wanted() -> bool {
    crate::engine_stereo::cvr_engine_stereo_enabled()
}
/// GetEnvironmentVariableW(name, nullptr, 0) != 0: the variable is set (even empty).
fn environment(name: &str) -> bool {
    std::env::var_os(name).is_some()
}
/// engine_stereo::SecondViewWanted: the port's own second view may render (engine stereo off, not a mono launch).
extern "C" fn second_view_wanted() -> bool {
    !crate::engine_stereo::cvr_engine_stereo_enabled() && !crate::engine_stereo::cvr_engine_stereo_mono_launch()
}
extern "C" fn graph_shape_wanted() -> bool {
    environment("CVR_GRAPH_SHAPE")
}
extern "C" fn job_timeline_wanted() -> bool {
    environment("CVR_JOB_TIMELINE")
}
extern "C" fn chain_timeline_wanted() -> bool {
    job_timeline_wanted() || environment("CVR_CHAIN_TIMELINE")
}

/// One detour: its hook's address and its original's slot.
fn detour(name: &'static str, rva: usize, hook: *const (), original: *mut c_void, wanted: Option<WantedFn>) {
    register(name, rva, hook.cast_mut().cast(), original.cast(), wanted, null_mut());
}

/// Registers the detours (at the C++ half's static initialisation).
/// The plugin's registrations at the DLL's static initialisation (STATIC_REGISTRATIONS below), in the order the C++
/// translation units made them when each had its own: the hook table (Hooks/Registry.cpp), the vtable
/// registry's A/B switch (Hooks/SwapChain.cpp), the instance observer's detours (Render/NativeInstanceObserver.cpp), the
/// engine's (Stereo/DetourRegistry.cpp), the definition tracking's (Stereo/NativeDefinitionTracking.cpp) and the paired
/// frame's (Stereo/NativePairedFrame.cpp).
#[no_mangle]
pub extern "C" fn cvr_static_registrations() {
    unsafe extern "C" {
        fn cvr_hooks_register_rust();
        fn cvr_vtable_attach(fast_original_lookup: *mut core::sync::atomic::AtomicU32);
        fn cvr_nio2_attach(host: *const c_void);
    }
    unsafe extern "C-unwind" {
        fn cvr_ndt_attach();
        fn cvr_npf_attach();
    }
    // SAFETY: the registrations, each made once at static initialisation as before; the exported switch lives for the
    // process (the registry only reads it).
    unsafe {
        cvr_hooks_register_rust();
        cvr_vtable_attach((&raw const crate::declared_moved_exports::CyberpunkVR_FastOriginalLookup).cast_mut());
        cvr_nio2_attach(core::ptr::null());
        cvr_engine_detours_attach();
        cvr_ndt_attach();
        cvr_npf_attach();
    }
}
/// The registrations' moment: an entry in the CRT's table of dynamic initializers (`.CRT$XCU`, where MSVC puts C++'s),
/// called while the DLL loads -- formerly src/Hooks/Registry.cpp's one C++ initializer. The C++ ones run first (the
/// Rust library links after the plugin's objects); none of them registers or reads a hook.
#[cfg(not(test))]
#[used]
#[link_section = ".CRT$XCU"]
static STATIC_REGISTRATIONS: extern "C" fn() = cvr_static_registrations;
#[no_mangle]
pub extern "C" fn cvr_engine_detours_attach() {
    // The single-pass probes (formerly Grading.cpp's CVR_DETOUR_IF lines).
    crate::single_pass_probes::register(detour);
    use crate::virtual_geometry::lod;
    detour("[virtual-geometry] persistent transforms sub_1434EE170", lod::PERSISTENT_UPLOAD_RVA, lod::persistent_upload as *const (), lod::PERSISTENT_UPLOAD_ORIGINAL.as_ptr().cast(), None);
    detour("[virtual-geometry] persistent transforms given sub_1434EE2C0", lod::PERSISTENT_GIVE_RVA, lod::persistent_give as *const (), lod::PERSISTENT_GIVE_ORIGINAL.as_ptr().cast(), None);
    detour("[virtual-geometry] a view begins sub_14354D2B0", lod::VIEW_BEGINS_RVA, lod::view_begins as *const (), lod::VIEW_BEGINS_ORIGINAL.as_ptr().cast(), None);
    detour("[virtual-geometry] a chunk's packets sub_14351FC60", lod::contract::REGISTER_CHUNK_RVA, lod::contract::register_chunk as *const (), lod::contract::REGISTER_CHUNK_ORIGINAL.as_ptr().cast(), None);
    use crate::virtual_geometry::groups::early;
    detour("[virtual-geometry] a chunk's packets are appended sub_14344B170", early::EMIT_RVA, early::emit as *const (), early::EMIT_ORIGINAL.as_ptr().cast(), None);
    detour("[virtual-geometry] the frame's numbers are given up sub_1433E0D90", early::RESET_RVA, early::reset as *const (), early::RESET_ORIGINAL.as_ptr().cast(), None);
    detour("[virtual-geometry] instance batch sub_1434EC880", lod::FLUSH_BATCH_RVA, lod::flush_batch as *const (), lod::FLUSH_BATCH_ORIGINAL.as_ptr().cast(), None);
    detour("[virtual-geometry] single instances sub_1434ED6E0", lod::SINGLE_DRAWS_RVA, lod::single_draws as *const (), lod::SINGLE_DRAWS_ORIGINAL.as_ptr().cast(), None);
    detour("[virtual-geometry] a proxy's LOD sub_14354C730", lod::PICK_LEVEL_RVA, lod::pick_level as *const (), lod::PICK_LEVEL_ORIGINAL.as_ptr().cast(), None);
    // The slots are the Rust hooks' own originals, written by the install pass.
    detour("[submit-chain] submission point sub_1438F0310", 0x38F_0310, submit::cvr_submit_point as *const (), addr_of_mut!(submit::cvr_submit_point_original).cast(), None);
    detour("[submit-chain] Present node sub_1433F26A0", 0x33F_26A0, submit::cvr_present_node as *const (), addr_of_mut!(submit::cvr_present_node_original).cast(), None);
    detour("[submit-chain] view job sub_1434CDA50", 0x34C_DA50, submit::cvr_view_builder as *const (), addr_of_mut!(submit::cvr_view_builder_original).cast(), None);
    detour("[framegen-pace] game-thread sleep sub_1433E0990", 0x33E_0990, crate::swapchain::cvr_framegen_gt_sleep as *const (), addr_of_mut!(crate::swapchain::cvr_framegen_gt_sleep_original).cast(), None);
    detour("[gt-queues] game thread dequeue sub_143811B10", 0x381_1B10, gt::cvr_stereo_gt_dequeue as *const (), addr_of_mut!(gt::cvr_stereo_gt_dequeue_original).cast(), None);
    detour("[gt-queues] game thread counter wait sub_143810460", 0x381_0460, gt::cvr_stereo_world_tick_wait as *const (), addr_of_mut!(gt::cvr_stereo_world_tick_wait_original).cast(), None);
    detour("[gt-queues] a job is over sub_14380FD20", 0x380_FD20, gt::cvr_stereo_job_over as *const (), addr_of_mut!(gt::cvr_stereo_job_over_original).cast(), None);
    use crate::monitors;
    detour("[monitors] the desktop's size sub_1433D4520", monitors::DESKTOP_RVA, monitors::desktop as *const (), monitors::DESKTOP_ORIGINAL.as_ptr().cast(), None);
    detour("[monitors] a monitor's frequency sub_1438E30E0", monitors::FREQUENCY_RVA, monitors::frequency as *const (), monitors::FREQUENCY_ORIGINAL.as_ptr().cast(), None);
    detour("[loading] initial loading can finish sub_14326B5A0", 0x326_B5A0, cvr_seamless_can_finish as *const (), addr_of_mut!(cvr_seamless_can_finish_original).cast(), None);
    detour("[loading] initial loading can finish iface sub_14326B960", 0x326_B960, cvr_seamless_can_finish_iface as *const (), addr_of_mut!(cvr_seamless_can_finish_iface_original).cast(), None);
    detour("[loading] initial loading world loaded iface sub_14326B940", 0x326_B940, cvr_seamless_world_loaded_iface as *const (), addr_of_mut!(cvr_seamless_world_loaded_iface_original).cast(), None);
    detour("[startup] native menu source observation", 0xD2_E900, cvr_menu_source_get_entry as *const (), addr_of_mut!(cvr_menu_source_get_original).cast(), Some(menu_source_wanted));
    detour("[startup] native menu source mode", 0xC1_7D20, cvr_menu_mode_get_entry as *const (), addr_of_mut!(cvr_menu_mode_get_original).cast(), Some(menu_mode_wanted));
    detour("[upscaler] FidelityFX API providers sub_143469770", 0x346_9770, crate::upscaler_views::cvr_ffx_api_providers as *const (), addr_of_mut!(crate::upscaler_views::cvr_ffx_api_providers_original).cast(), None);
    detour(
        "[engine-stereo] Odyssey 3D SDK in process sub_14345D0B0",
        0x345_D0B0,
        crate::engine_stereo_sdk::cvr_engine_stereo_wrapper_ctor as *const (),
        addr_of_mut!(crate::engine_stereo_sdk::cvr_engine_stereo_wrapper_ctor_original).cast(),
        Some(engine_stereo_wanted),
    );
    detour("[graph-shape] render graph run sub_14343E5A0", 0x343_E5A0, crate::render_graph_shape::cvr_stereo_graph_run as *const (), addr_of_mut!(crate::render_graph_shape::cvr_stereo_graph_run_original).cast(), Some(graph_shape_wanted));
    detour("[timeline] game-thread job run sub_14380FB40", 0x380_FB40, timeline::cvr_timeline_run_job as *const (), addr_of_mut!(timeline::cvr_timeline_run_job_original).cast(), Some(job_timeline_wanted));
    let chain: Option<WantedFn> = Some(chain_timeline_wanted);
    detour("[timeline] scene wait sub_1434B14E0", 0x34B_14E0, timeline::cvr_timeline_scene_wait as *const (), addr_of_mut!(timeline::cvr_timeline_scene_wait_original).cast(), chain);
    detour("[timeline] frame submit sub_1434B03C0", 0x34B_03C0, timeline::cvr_timeline_frame_submit as *const (), addr_of_mut!(timeline::cvr_timeline_frame_submit_original).cast(), chain);
    detour("[timeline] view flush sub_1434B0910", 0x34B_0910, timeline::cvr_timeline_view_flush as *const (), addr_of_mut!(timeline::cvr_timeline_view_flush_original).cast(), chain);
    detour("[timeline] view job sub_1434CDA50", 0x34C_DA50, timeline::cvr_timeline_view_job as *const (), addr_of_mut!(timeline::cvr_timeline_view_job_original).cast(), chain);
    // always: the frame profiler times the game thread's frame (frame_profiler.rs)
    detour("[timeline] game frame sub_143730C50", 0x373_0C50, timeline::cvr_timeline_game_frame as *const (), addr_of_mut!(timeline::cvr_timeline_game_frame_original).cast(), None);
    detour("[timeline] RenderFrameTick job sub_1434CDEC0", 0x34C_DEC0, timeline::cvr_timeline_frame_tick as *const (), addr_of_mut!(timeline::cvr_timeline_frame_tick_original).cast(), chain);
    detour("[timeline] sub-scene job sub_1434CE260", 0x34C_E260, timeline::cvr_timeline_sub_scene as *const (), addr_of_mut!(timeline::cvr_timeline_sub_scene_original).cast(), chain);
    detour("[timeline] sub-scene list sub_1434AECA0", 0x34A_ECA0, timeline::cvr_timeline_sub_scene_list as *const (), addr_of_mut!(timeline::cvr_timeline_sub_scene_list_original).cast(), chain);
    detour("[timeline] world tick sub_1436E1710", 0x36E_1710, timeline::cvr_timeline_world_tick as *const (), addr_of_mut!(timeline::cvr_timeline_world_tick_original).cast(), chain);
    detour("[timeline] counter wait sub_143810460", 0x381_0460, timeline::cvr_timeline_counter_wait as *const (), addr_of_mut!(timeline::cvr_timeline_counter_wait_original).cast(), chain);
    let start = &crate::start_screen::cvr_start_screen_pre_game_enter_original;
    detour("[boot] pre-game session enter sub_1436EF450", 0x36E_F450, crate::start_screen::cvr_start_screen_pre_game_enter as *const (), start.as_ptr().cast(), None);
    // The player body's own slot (an AtomicPtr, a pointer's layout).
    let spawn = core::ptr::addr_of!(cvr_player_body_spawn_original);
    detour("[body] player spawn sub_1433BB2C0", 0x33B_B2C0, cvr_player_body_spawn as *const (), spawn.cast_mut().cast(), None);
    let asym = &crate::asym_projection::cvr_asym_originals;
    detour("[asym] view prepare sub_1434642E0", 0x346_42E0, crate::asym_projection::cvr_asym_view_prepare as *const (), asym[0].as_ptr().cast(), None);
    detour("[asym] plane override sub_1405E26E0", 0x5E_26E0, crate::asym_projection::cvr_asym_plane_override as *const (), asym[1].as_ptr().cast(), None);
    detour("[asym] cascade fit sub_1435B24A0", 0x35B_24A0, crate::asym_projection::cvr_asym_cascade_fit as *const (), asym[2].as_ptr().cast(), None);
    let lobby = &crate::menu_lobby::cvr_menu_lobby_originals;
    detour("[lobby] world layer tick sub_140AB8780", 0xAB_8780, crate::menu_lobby::cvr_menu_lobby_world_layer_tick as *const (), lobby[0].as_ptr().cast(), None);
    detour("[lobby] main menu music sub_1409FAD60", 0x9F_AD60, crate::menu_lobby::cvr_menu_lobby_menu_music as *const (), lobby[1].as_ptr().cast(), None);
    use crate::frame_graph as fg;
    use crate::stereo_dlss as dlss;
    let graph = &fg::cvr_fg_originals;
    detour("[flagforce] flag-compute sub_14342A4B0", 0x342_A4B0, fg::cvr_fg_flag_compute as *const (), graph[4].as_ptr().cast(), None);
    let upscaler = &dlss::cvr_stereo_dlss_originals;
    detour("[dlss] ApplyDLSS work sub_1433EE3E0", 0x33E_E3E0, dlss::cvr_stereo_apply_dlss as *const (), upscaler[3].as_ptr().cast(), None);
    detour("[dlss] constants driver sub_1434A6EE0", 0x34A_6EE0, dlss::cvr_stereo_dlss_const as *const (), upscaler[1].as_ptr().cast(), None);
    detour("[dlss] tag/eval driver sub_1434A79E0", 0x34A_79E0, dlss::cvr_stereo_dlss_eval as *const (), upscaler[2].as_ptr().cast(), None);
    detour("[dlss] render-res scaler sub_143463A80", 0x346_3A80, dlss::cvr_stereo_render_res as *const (), upscaler[4].as_ptr().cast(), None);
    detour("[sl] SetStreamlineConstants sub_1433ED590", 0x33E_D590, dlss::cvr_stereo_sl_constants as *const (), upscaler[0].as_ptr().cast(), None);
    {
        // Debug Draw's shapes per eye under engine stereo (main's 0.2.4)
        use crate::debug_draw_stereo as dds;
        let o = &dds::cvr_dds_originals;
        detour("[debugdraw-stereo] debug fragments work sub_14354EB90", dds::DEBUG_FRAGMENTS_WORK_RVA, dds::work as *const (), o[0].as_ptr().cast(), None);
        detour("[debugdraw-stereo] set viewport sub_143900590", dds::SET_VIEWPORT_RVA, dds::set_viewport as *const (), o[1].as_ptr().cast(), None);
        detour("[debugdraw-stereo] bind camera sub_143487D30", dds::BIND_CAMERA_RVA, dds::bind_camera as *const (), o[2].as_ptr().cast(), None);
        detour("[debugdraw-stereo] draw fragment list sub_1434EEE80", dds::DRAW_FRAGMENT_LIST_RVA, dds::draw_list as *const (), o[3].as_ptr().cast(), None);
        // 2.51 inlined DebugDraw's span draw onto sub_1434EF0C0; single_pass_probes owns that detour and delegates active debug spans to dds::draw_span_if_active.
    }
    {
        // Engine single pass: a stereo chunk recorded once for both eyes (its records are the two above and the
        // geometry packets' detour; its camera binding is the camera binding probe's)
        use crate::engine_single_pass as esp;
        let o = &esp::cvr_esp_originals;
        let stereo: Option<WantedFn> = Some(engine_stereo_wanted);
        detour("[engine-single-pass] eye switch sub_1433F7E00", esp::EYE_SWITCH_RVA, esp::eye_switch as *const (), o[0].as_ptr().cast(), stereo);
        detour("[engine-single-pass] table materializer sub_143921A70", esp::MATERIALIZE_RVA, esp::materialize as *const (), o[1].as_ptr().cast(), stereo);
    }
    // The archive reader's scratch buffer guard (archive_read_pool.rs) is not installed: with it the streaming stalled
    // for about a minute while driving (0.2.6); the engine allocates and frees its buffers as it always did.
    // 2.51 inlined slDLSSDSetOptions (0x22902D0) into sub_1434A79E0; scope_dlss hooks global slot exe+0x56D3D40 directly.
    detour("[water] state-assign sub_1421E8900", 0x21E_8900, fg::cvr_fg_water_assign as *const (), graph[3].as_ptr().cast(), None);
    detour("[build] full-build sub_141D43040", 0x343_06D0, fg::cvr_fg_full_build as *const (), graph[0].as_ptr().cast(), None);
    detour("[build] incr-build sub_14343BD00", 0x343_BD00, fg::cvr_fg_incr_build as *const (), graph[1].as_ptr().cast(), None);
    detour("[lighting] rect-compute sub_1405E2550", 0x5E_2550, fg::cvr_fg_rect_compute as *const (), graph[2].as_ptr().cast(), None);
    detour("[rtt] view-create sub_14179E140", 0x179_E140, fg::cvr_fg_rtt_view_create as *const (), fg::cvr_fg_rtt_view_create_original.as_ptr().cast(), None);
    let node = &crate::node_features::cvr_nd_originals;
    detour("[featbit] per-bit feature test sub_1433E75A0", 0x33E_75A0, crate::node_features::cvr_nd_feature_bit as *const (), node[0].as_ptr().cast(), Some(crate::node_features::feature_bit_wanted));
    detour("[optics] render-element pass driver sub_1433F76D0", 0x33F_76D0, crate::node_features::cvr_nd_pass_driver as *const (), node[1].as_ptr().cast(), None);
    detour("[stereo] velocity stage identities", 0x342_7590, crate::scene_velocity::cvr_scene_velocity_stage_ctor as *const (),
           crate::scene_velocity::cvr_scene_velocity_stage_original.as_ptr().cast(), None);
    use crate::cull_visibility as cull;
    let culled = &cull::cvr_cull_originals;
    let second: Option<WantedFn> = Some(second_view_wanted);
    let staged = &cull::cvr_cull_stage_originals;
    detour("[cull] DoCulling sub_1433F5940", 0x33F_5940, cull::cvr_cull_doculling as *const (), staged[0].as_ptr().cast(), second);
    detour("[cull] GraphContextPrepare sub_143464F60", 0x346_4F60, cull::cvr_cull_graph_context_prepare as *const (), staged[1].as_ptr().cast(), None);
    detour("[cull] FineMaterialize sub_143607790", 0x360_7790, cull::cvr_cull_fine_materialize as *const (), staged[3].as_ptr().cast(), second);
    // 2.51 inlined MainCullTest (0xC651C4) & MainCullPrepare (0xC65218) into sub_143400430, and PrepareGather (0x4EE6BC) into sub_1434EEF50.
    detour("[cull] GatherCtxInit sub_143467B10 (LOD-thresh sweep)", 0x346_7B10, cull::cvr_cull_gather_ctx_init as *const (), culled[0].as_ptr().cast(), None);
    {
        use crate::occlusion_stability as occ;
        detour("[cull] OcclusionTestAabb sub_1439634A0 (VR guard band)", occ::OCCLUSION_TEST_AABB_RVA, occ::cvr_occlusion_test_aabb as *const (), occ::cvr_occlusion_test_aabb_original.as_ptr().cast(), Some(occ::occlusion_test_aabb_wanted));
    }
    detour("[cull] VisQueryPrepare sub_143606F40 (occlusion gate)", 0x360_6F40, cull::cvr_cull_visquery_prepare as *const (), culled[1].as_ptr().cast(), None);
    detour("[cull] QueryWork sub_14360E0A0", 0x360_E0A0, cull::cvr_cull_querywork as *const (), culled[2].as_ptr().cast(), second);
    detour("[cull] GraphContextReset sub_143539C50", 0x353_9C50, cull::cvr_cull_graph_context_reset as *const (), culled[3].as_ptr().cast(), second);
    detour("[prep] filter sub_1434EE6D0", 0x34E_E6D0, cull::cvr_cull_prepare_filter as *const (), culled[6].as_ptr().cast(), second);
    detour("[prep] finalize sub_1434EE830", 0x34E_E830, cull::cvr_cull_prepare_finalize as *const (), culled[7].as_ptr().cast(), second);
    // 2.51 ICF-folded sortA/sortB/sortC into one address sub_1434F0050; hook once to avoid MH_ERROR_ALREADY_CREATED.
    detour("[prep] sortA sub_1434F0050", 0x34F_0050, cull::cvr_cull_prepare_sort_a as *const (), culled[8].as_ptr().cast(), second);
    detour("[prep] finalSort sub_1434F0270", 0x34F_0270, cull::cvr_cull_prepare_sort_final as *const (), culled[11].as_ptr().cast(), second);
    detour("[prep] stage sub_1434EEF50", 0x34E_EF50, cull::cvr_cull_prepare_stage as *const (), culled[4].as_ptr().cast(), second);
    detour("[cull] VisibleAppend sub_140306270", 0x30_6270, cull::cvr_cull_visible_append as *const (), culled[15].as_ptr().cast(), second);
    detour("[cull] VisibilityCollector sub_1434FE480", 0x34F_E480, cull::cvr_cull_visibility_collector as *const (), culled[13].as_ptr().cast(), second);
    detour("[cull] MaterializeWorker sub_1434FFB10", 0x34F_FB10, cull::cvr_cull_materialize_worker as *const (), culled[14].as_ptr().cast(), second);
    use crate::view_reuse as reuse;
    let reused = &reuse::cvr_reuse_originals;
    detour("[complend] composition state assign sub_140D34C90", 0xD3_4C90, reuse::cvr_reuse_comp_assign as *const (), reused[0].as_ptr().cast(), second);
    detour("[complend] composition element draw keys sub_1434AA8D0", 0x34A_A8D0, reuse::cvr_reuse_comp_elem_keys as *const (), reused[1].as_ptr().cast(), second);
    detour("[complend] composition element rect sub_1405AFE10", 0x5A_FE10, reuse::cvr_reuse_comp_elem_rect as *const (), reused[2].as_ptr().cast(), second);
    detour("[light] RenderLightBuffers sub_143572360 (block-list lend)", 0x357_2360, reuse::cvr_reuse_light_buffers as *const (), reused[3].as_ptr().cast(), second);
    detour("[clouds] cloud-CB sub_1433E7990", 0x33E_7990, reuse::cvr_reuse_cloud_cb_fill as *const (), reused[4].as_ptr().cast(), None);
    detour("[viewrect] sky-scattering node sub_1433F7400", 0x33F_7400, reuse::cvr_reuse_sky_scattering as *const (), reused[5].as_ptr().cast(), None);
    detour("[distant] distant-prepare sub_143583BA0", 0x358_3BA0, reuse::cvr_reuse_distant_prepare as *const (), reused[6].as_ptr().cast(), None);
    detour("[distant] distant-render sub_143583C40", 0x358_3C40, reuse::cvr_reuse_distant_render as *const (), reused[7].as_ptr().cast(), None);
    detour("[localshadow] local-shadow sub_1435549A0", 0x355_49A0, reuse::cvr_reuse_local_shadow as *const (), reused[8].as_ptr().cast(), None);
    detour("[probes] reflection-probe atlas sub_1433F7450", 0x33F_7450, reuse::cvr_reuse_reflection_probes as *const (), reused[9].as_ptr().cast(), None);
    detour("[foliage] speedtree wind sub_1433F99D0", 0x33F_99D0, reuse::cvr_reuse_speedtree_wind as *const (), reused[10].as_ptr().cast(), None);
    detour("[foliage] wind-impulse node sub_14358D310", 0x358_D310, reuse::cvr_reuse_wind_impulse as *const (), reused[11].as_ptr().cast(), None);
    detour("[viewparams] per-view parameter apply sub_140EA6A50", 0xEA_6A50, reuse::cvr_reuse_view_params_apply as *const (), reused[12].as_ptr().cast(), None);
    detour("[viewparams] viewData copy sub_1438837D0", 0x388_37D0, reuse::cvr_reuse_view_data_copy as *const (), reused[13].as_ptr().cast(), None);
    detour("[cascade] clear sub_143553FE0", 0x355_3FE0, reuse::cvr_reuse_cascade_clear as *const (), reused[14].as_ptr().cast(), None);
    detour("[cascade] shadow-cascade node sub_143554200", 0x355_4200, reuse::cvr_reuse_cascade_node as *const (), reused[15].as_ptr().cast(), None);
    detour("[gi] GI-node sub_1433F72E0", 0x33F_72E0, reuse::cvr_reuse_gi_node as *const (), reuse::cvr_gi_node_original.as_ptr().cast(), None);
    use crate::grading_lut as lut;
    use crate::grading_uploads as uploads;
    let uploaders = &uploads::cvr_grading_upload_originals;
    // 2.51 inlined sub_140334328 into sub_1438E9320 (alloc) + sub_1438E94A0 (commit), with non-inlined callers at sub_1438E95E0.
    detour("[sway] buffer alloc sub_1438E9320", 0x38E_9320, uploads::cvr_grading_buf_alloc as *const (), uploads::BUF_ALLOC_ORIGINAL.as_ptr().cast(), None);
    detour("[sway] buffer commit sub_1438E94A0", 0x38E_94A0, uploads::cvr_grading_buf_commit as *const (), uploads::BUF_COMMIT_ORIGINAL.as_ptr().cast(), None);
    detour("[sway] buffer direct sub_1438E95E0", 0x38E_95E0, uploads::cvr_grading_buf_direct as *const (), uploads::BUF_DIRECT_ORIGINAL.as_ptr().cast(), None);
    detour("[gradeup] constant uploader sub_143901BB0", 0x390_1BB0, uploads::cvr_grading_cb_upload as *const (), uploaders[1].as_ptr().cast(), None);
    detour("[wide-merge] pixel-stage b6 uploader sub_143901CC0", 0x390_1CC0, uploads::cvr_grading_ps_b6_upload as *const (), uploads::PS_B6_ORIGINAL.as_ptr().cast(), None);
    detour(
        "[flicker] post-color de-alias sub_1435AC4A0",
        0x35A_C4A0,
        crate::resolve_post_color::cvr_resolve3d20_hook as *const (),
        crate::resolve_post_color::cvr_resolve3d20_original.as_ptr().cast(),
        None,
    );
    let graded = &lut::cvr_grading_lut_originals;
    // 2.51 inlined the diagnostic grading composer (0xC944A4, CyberpunkVR_GradingProbe) into sub_14349F450.
    detour(
        "[grading] GenerateTonemappingLUT sub_143580B40 (vrcam borrows main grading source)",
        0x358_0B40,
        lut::cvr_grading_tonemap_lut as *const (),
        graded[1].as_ptr().cast(),
        None,
    );
    use crate::engine_stereo as stereo;
    let eyes = &stereo::cvr_engine_stereo_originals;
    let engine: Option<WantedFn> = Some(engine_stereo_wanted);
    detour("[engine-stereo] eye windows sub_1405E3A90", 0x5E_3A90, stereo::cvr_engine_stereo_camera_build as *const (), eyes[3].as_ptr().cast(), engine);
    detour("[engine-stereo] one-eye UI inkLayer::Resize sub_140C8C8F0", 0xC8_C8F0, stereo::cvr_engine_stereo_layer_resize as *const (), eyes[4].as_ptr().cast(), engine);
    detour("[engine-stereo] one-eye UI layer target sub_140CE1B20", 0xCE_1B20, stereo::cvr_engine_stereo_layer_target as *const (), eyes[5].as_ptr().cast(), engine);
    detour("[engine-stereo] one-eye UI layer tick sub_140C8CD60", 0xC8_CD60, stereo::cvr_engine_stereo_layer_tick as *const (), eyes[6].as_ptr().cast(), engine);
    detour("[engine-stereo] one-eye UI view projection sub_141A6B380", 0x1A6_B380, stereo::cvr_engine_stereo_view_project as *const (), eyes[7].as_ptr().cast(), engine);
    detour("[engine-stereo] one-eye UI view projection sub_141A6B430", 0x1A6_B430, stereo::cvr_engine_stereo_view_project_other as *const (), eyes[8].as_ptr().cast(), engine);
    detour("[engine-stereo] one-eye UI view unprojection sub_141A6B3E0", 0x1A6_B3E0, stereo::cvr_engine_stereo_view_unproject as *const (), eyes[9].as_ptr().cast(), engine);
    detour("[engine-stereo] convergence sub_1433DC400", 0x33D_C400, stereo::cvr_engine_stereo_convergence as *const (), eyes[2].as_ptr().cast(), engine);
    detour("[engine-stereo] separation sub_1433DC320", 0x33D_C320, stereo::cvr_engine_stereo_separation as *const (), eyes[0].as_ptr().cast(), engine);
    detour("[engine-stereo] weapon separation sub_1433DC380", 0x33D_C380, stereo::cvr_engine_stereo_weapon_separation as *const (), eyes[1].as_ptr().cast(), engine);
    let scene: Option<WantedFn> = Some(scene_update_wanted);
    detour("[single-pass] scene-update queue payload admission", 0x381_0050, CvrSceneUpdateQueueDetour as *const (), addr_of_mut!(CvrSceneUpdateQueueOriginal).cast(), scene);
    detour("[single-pass] scene-update producer scope", 0x34A_EF70, CvrSceneUpdateProducerDetour as *const (), addr_of_mut!(CvrSceneUpdateProducerOriginal).cast(), scene);
    detour("[single-pass] scene-update ordinary command worker", 0x34C_E4F0, CvrSceneUpdateGeneralDetour as *const (), addr_of_mut!(CvrSceneUpdateGeneralOriginal).cast(), scene);
    detour("[single-pass] scene-update pre command worker", 0x34C_E3A0, CvrSceneUpdatePreDetour as *const (), addr_of_mut!(CvrSceneUpdatePreOriginal).cast(), scene);
    detour("[single-pass] scene-update membership worker", 0x34C_E430, CvrSceneUpdateMembershipDetour as *const (), addr_of_mut!(CvrSceneUpdateMembershipOriginal).cast(), scene);
    detour("[single-pass] scene-update post command worker", 0x34C_E320, CvrSceneUpdatePostDetour as *const (), addr_of_mut!(CvrSceneUpdatePostOriginal).cast(), scene);
    detour("[single-pass] scene-update ordinary virtual input inventory", 0x67_A92C, CvrSceneUpdateGeneralRunnerDetour as *const (), addr_of_mut!(CvrSceneUpdateGeneralRunnerOriginal).cast(), scene);
    detour("[single-pass] scene-update lane virtual input inventory", 0x34A_E250, CvrSceneUpdateLaneRunnerDetour as *const (), addr_of_mut!(CvrSceneUpdateLaneRunnerOriginal).cast(), scene);
    detour("[single-pass] scene candidate bounds writes", 0x396_8D50, CvrBoundsDetour as *const (), addr_of_mut!(CvrBoundsOriginal).cast(), Some(bounds_compatible));
    detour("[single-pass] particle instance preparation", 0x35C_EE40, CvrParticleDetour as *const (), addr_of_mut!(CvrParticleOriginal).cast(), Some(particle_compatible));
    detour("[single-pass] scoped native draw origin", 0x33_5900, CvrNativeDrawDetour as *const (), addr_of_mut!(CvrNativeDrawOriginal).cast(), Some(draw_origin_compatible));
    detour("[render-parity] GraphCacheLookup", 0x354_CDE0, CvrRenderGraphCacheDetour as *const (), addr_of_mut!(CvrRenderGraphCacheOriginal).cast(), Some(graph_cache_site_matches));
    detour(
        "[render-parity] reproject MAIN fog history",
        0x38F_5A30,
        crate::render_parity::cvr_rp_fog_history_hook as *const (),
        crate::render_parity::cvr_rp_fog_srv_original.as_ptr().cast(),
        Some(second_view_wanted),
    );
    use crate::collector_probe as probe;
    let collector = &probe::cvr_ccp_originals;
    detour("[single-pass] owned CPU collector lifecycle", 0x353_9A10, probe::cvr_ccp_collector_hook as *const (), collector[0].as_ptr().cast(), Some(collector_wanted));
    detour("[single-pass] owned CPU query tasks", 0x353_9EE0, probe::cvr_ccp_query_hook as *const (), collector[1].as_ptr().cast(), Some(query_wanted));
}
