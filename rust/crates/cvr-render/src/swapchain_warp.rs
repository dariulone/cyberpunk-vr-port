//! Real D3D12 + DXGI WARP regression tests for issue #560 (swapchain lifecycle, per-backbuffer queues,
//! `ResizeBuffers`/`ResizeBuffers1`, foreign/dummy filtering, COM identity, multi-vtable factory hooks,
//! desktop mirror cross-queue submission, and cross-queue capture/submit fence ordering).
//!
//! Runs against the Microsoft Basic Render Driver (WARP) with real Win32 windows and real DXGI flip-model
//! swapchains — verifying `GetDeviceRemovedReason() == S_OK` (zero `0x887A002B` removals) on Windows 11.
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::Arc;

use cvr_gpu::desktop_mirror::{self, MirrorPresentCtx};
use cvr_gpu::gpu_diag;
use crate::swapchain_state::{
    CandidateInfo, PresentDecision, SwapchainRegistry, DXGI_PRESENT_TEST,
};
use windows::core::{Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_UNSPECIFIED, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIAdapter, IDXGIFactory4, IDXGISwapChain, IDXGISwapChain3,
    DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WS_EX_NOACTIVATE, WS_POPUP,
    WS_VISIBLE, WNDCLASSW,
};

fn com_id<T: Interface>(obj: &T) -> usize {
    obj.cast::<windows::core::IUnknown>()
        .map_or_else(|_| obj.as_raw() as usize, |u| u.as_raw() as usize)
}

unsafe extern "system" fn test_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct TestWindow(HWND);
impl TestWindow {
    fn new(width: i32, height: i32, visible: bool) -> Self {
        static CLASS_REG: std::sync::Once = std::sync::Once::new();
        let class_name: Vec<u16> = "CvrWarpTestWindow\0".encode_utf16().collect();
        unsafe {
            let hinst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            CLASS_REG.call_once(|| {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(test_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
            });
            let style = if visible { WS_POPUP | WS_VISIBLE } else { WS_POPUP };
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(class_name.as_ptr()),
                style,
                -4000,
                -4000,
                width,
                height,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .expect("CreateWindowExW");
            Self(hwnd)
        }
    }
}
impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

struct WarpEnv {
    factory: IDXGIFactory4,
    device: ID3D12Device,
    queue_a: ID3D12CommandQueue,
    queue_b: ID3D12CommandQueue,
    fence: ID3D12Fence,
    event: HANDLE,
    fence_val: u64,
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl WarpEnv {
    fn new() -> Self {
        let guard = cvr_gpu::bench::WARP_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        unsafe {
            let factory: IDXGIFactory4 =
                CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("CreateDXGIFactory2");
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().expect("EnumWarpAdapter");
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)
                .expect("D3D12CreateDevice(WARP)");
            let device = device.unwrap();
            let qdesc = D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            };
            let queue_a: ID3D12CommandQueue = device.CreateCommandQueue(&qdesc).expect("queue A");
            let queue_b: ID3D12CommandQueue = device.CreateCommandQueue(&qdesc).expect("queue B");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            Self {
                factory,
                device,
                queue_a,
                queue_b,
                fence,
                event,
                fence_val: 0,
                _guard: guard,
            }
        }
    }

    fn create_swapchain(
        &self,
        queue: &ID3D12CommandQueue,
        hwnd: HWND,
        width: u32,
        height: u32,
        buffers: u32,
    ) -> IDXGISwapChain3 {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: buffers,
            Scaling: windows::Win32::Graphics::Dxgi::DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_UNSPECIFIED,
            Flags: 0,
        };
        unsafe {
            self.factory
                .CreateSwapChainForHwnd(queue, hwnd, &desc, None, None)
                .expect("CreateSwapChainForHwnd")
                .cast::<IDXGISwapChain3>()
                .expect("QI IDXGISwapChain3")
        }
    }

    fn drain(&mut self, queue: &ID3D12CommandQueue) {
        self.fence_val += 1;
        let v = self.fence_val;
        unsafe {
            queue.Signal(&self.fence, v).expect("Signal");
            if self.fence.GetCompletedValue() < v {
                self.fence.SetEventOnCompletion(v, self.event).expect("SetEventOnCompletion");
                WaitForSingleObject(self.event, INFINITE);
            }
        }
    }

    fn drain_both(&mut self) {
        let qa = self.queue_a.clone();
        let qb = self.queue_b.clone();
        self.drain(&qa);
        self.drain(&qb);
    }

    /// Record and execute a real write transition (`PRESENT -> RENDER_TARGET -> PRESENT`) on `backbuffer`
    /// using `queue` — the exact operation that triggers `0x887A002B` when buffer or queue is wrong.
    fn write_transition_backbuffer(
        &mut self,
        queue: &ID3D12CommandQueue,
        backbuffer: &ID3D12Resource,
    ) {
        unsafe {
            let alloc: ID3D12CommandAllocator = self
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("alloc");
            let list: ID3D12GraphicsCommandList = self
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .expect("list");
            let mk = |before, after| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: core::mem::transmute_copy(backbuffer),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: before,
                        StateAfter: after,
                    }),
                },
            };
            list.ResourceBarrier(&[mk(
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            list.ResourceBarrier(&[mk(
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_PRESENT,
            )]);
            list.Close().expect("list.Close");
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            self.drain(queue);
            assert!(
                self.device.GetDeviceRemovedReason().is_ok(),
                "D3D12 device removed: {:?}",
                self.device.GetDeviceRemovedReason()
            );
        }
    }
}

impl Drop for WarpEnv {
    fn drop(&mut self) {
        self.drain_both();
        desktop_mirror::invalidate();
        desktop_mirror::set_device_and_queue(None, None);
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

/// Minimal test destruction sentinel matching `swapchain.rs`'s `SetPrivateDataInterface` pattern.
const TEST_SENTINEL_GUID: GUID = GUID::from_u128(0xAA11_BB22_CC33_DD44_EE55_FF66_7788_0560);

#[repr(C)]
struct TestSentinelVtbl {
    qi: unsafe extern "system" fn(*mut TestSentinel, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut TestSentinel) -> u32,
    release: unsafe extern "system" fn(*mut TestSentinel) -> u32,
}

#[repr(C)]
struct TestSentinel {
    vtbl: *const TestSentinelVtbl,
    refs: AtomicU32,
    flag: Arc<AtomicBool>,
}

static TEST_SENTINEL_VTBL: TestSentinelVtbl = TestSentinelVtbl {
    qi: test_sentinel_qi,
    add_ref: test_sentinel_add_ref,
    release: test_sentinel_release,
};

unsafe extern "system" fn test_sentinel_qi(
    this: *mut TestSentinel,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        if !riid.is_null() && *riid == windows::core::IUnknown::IID {
            (*this).refs.fetch_add(1, Relaxed);
            *out = this.cast();
            HRESULT(0)
        } else {
            *out = core::ptr::null_mut();
            HRESULT(0x8000_4002_u32 as i32)
        }
    }
}
unsafe extern "system" fn test_sentinel_add_ref(this: *mut TestSentinel) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Relaxed) + 1 }
}
unsafe extern "system" fn test_sentinel_release(this: *mut TestSentinel) -> u32 {
    unsafe {
        let prev = (*this).refs.fetch_sub(1, AcqRel);
        if prev == 1 {
            let b = Box::from_raw(this);
            b.flag.store(true, Release);
            0
        } else {
            prev - 1
        }
    }
}

#[test]
fn warp_resize_buffers1_alternating_queues_and_plain_resize_reset_and_mirror() {
    let mut env = WarpEnv::new();
    let win = TestWindow::new(320, 120, true); // different aspect than 320x240 backbuffer to trigger mirror crop blit
    let sc3 = env.create_swapchain(&env.queue_a, win.0, 320, 240, 2);
    let sc: IDXGISwapChain = sc3.cast().unwrap();
    let sc_id = com_id(&sc);
    let dev_id = com_id(&env.device);

    desktop_mirror::set_device_and_queue(Some(&env.device), Some(&env.queue_a));

    let mut reg = SwapchainRegistry::<ID3D12CommandQueue>::new();
    let out = reg.register_created(
        sc_id,
        win.0 .0 as usize,
        dev_id,
        env.queue_a.clone(),
        2,
        320,
        240,
        DXGI_FORMAT_R8G8B8A8_UNORM.0,
        true,
        true,
    );
    assert!(out.is_primary);

    // 1. Baseline presents on creation queue A.
    for frame in 1..=2u64 {
        let idx = unsafe { sc3.GetCurrentBackBufferIndex() };
        let PresentDecision::Primary { queue, generation, .. } = reg.resolve_present(sc_id, idx, 0) else {
            panic!("expected primary");
        };
        assert_eq!(com_id(&queue), com_id(&env.queue_a));
        let bb: ID3D12Resource = unsafe { sc.GetBuffer(idx).unwrap() };
        env.write_transition_backbuffer(&queue, &bb);
        let mctx = MirrorPresentCtx {
            swapchain_raw: sc.as_raw(),
            swapchain_id: sc_id,
            generation,
            hwnd: win.0,
            queue: &queue,
            creation_queue_raw: env.queue_a.as_raw(),
            back_buffer: &bb,
            frame_index: idx,
            buffer_count: 2,
            format: DXGI_FORMAT_R8G8B8A8_UNORM,
            frame_serial: frame,
        };
        desktop_mirror::packed_eye_with_context(&mctx, 0);
        desktop_mirror::render_with_context(&mctx);
        drop(bb);
        unsafe { sc.Present(0, DXGI_PRESENT(0)).ok().expect("Present A") };
    }

    // 2. ResizeBuffers1 with BufferCount=0 and alternating queues [A, B].
    env.drain_both();
    desktop_mirror::invalidate();
    let nodes = [0u32, 0u32];
    let queues: [Option<windows::core::IUnknown>; 2] = [
        Some(env.queue_a.cast().unwrap()),
        Some(env.queue_b.cast().unwrap()),
    ];
    unsafe {
        sc3.ResizeBuffers1(
            0, // preserve count = 2
            320,
            240,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_SWAP_CHAIN_FLAG(0),
            nodes.as_ptr(),
            queues.as_ptr(),
        )
        .expect("ResizeBuffers1([A, B])");
    }
    let gen_ab = reg
        .on_resize_buffers1(
            sc_id,
            0,
            2,
            320,
            240,
            DXGI_FORMAT_R8G8B8A8_UNORM.0,
            Some(&[env.queue_a.clone(), env.queue_b.clone()]),
        )
        .unwrap();

    // 6 frames alternating between buffer 0 (queue A) and buffer 1 (queue B), exercising both write barriers
    // and desktop_mirror across alternating queues without tearing down mirror resources.
    let mut saw_a = 0;
    let mut saw_b = 0;
    for frame in 3..=8u64 {
        let idx = unsafe { sc3.GetCurrentBackBufferIndex() };
        let PresentDecision::Primary { queue, generation, .. } = reg.resolve_present(sc_id, idx, 0) else {
            panic!("expected primary");
        };
        assert_eq!(generation, gen_ab);
        if idx == 0 {
            assert_eq!(com_id(&queue), com_id(&env.queue_a));
            saw_a += 1;
        } else {
            assert_eq!(com_id(&queue), com_id(&env.queue_b));
            saw_b += 1;
        }
        let bb: ID3D12Resource = unsafe { sc.GetBuffer(idx).unwrap() };
        env.write_transition_backbuffer(&queue, &bb);
        let mctx = MirrorPresentCtx {
            swapchain_raw: sc.as_raw(),
            swapchain_id: sc_id,
            generation,
            hwnd: win.0,
            queue: &queue,
            creation_queue_raw: env.queue_a.as_raw(),
            back_buffer: &bb,
            frame_index: idx,
            buffer_count: 2,
            format: DXGI_FORMAT_R8G8B8A8_UNORM,
            frame_serial: frame,
        };
        desktop_mirror::packed_eye_with_context(&mctx, 1);
        desktop_mirror::render_with_context(&mctx);
        drop(bb);
        unsafe { sc.Present(0, DXGI_PRESENT(0)).ok().expect("Present [A, B]") };
    }
    assert!(saw_a >= 2 && saw_b >= 2, "must exercise both queues A and B");

    // 3. ResizeBuffers1([B, B]), then a FAILED ResizeBuffers (while holding a backbuffer ref) must keep [B, B].
    env.drain_both();
    desktop_mirror::invalidate();
    let queues_bb: [Option<windows::core::IUnknown>; 2] = [
        Some(env.queue_b.cast().unwrap()),
        Some(env.queue_b.cast().unwrap()),
    ];
    unsafe {
        sc3.ResizeBuffers1(
            2,
            320,
            240,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_SWAP_CHAIN_FLAG(0),
            nodes.as_ptr(),
            queues_bb.as_ptr(),
        )
        .expect("ResizeBuffers1([B, B])");
    }
    let gen_bb = reg
        .on_resize_buffers1(
            sc_id,
            2,
            2,
            320,
            240,
            DXGI_FORMAT_R8G8B8A8_UNORM.0,
            Some(&[env.queue_b.clone(), env.queue_b.clone()]),
        )
        .unwrap();

    // Hold a backbuffer ref so plain ResizeBuffers fails; do NOT commit on failure.
    let held_bb: ID3D12Resource = unsafe { sc.GetBuffer(0).unwrap() };
    let fail_hr = unsafe {
        sc.ResizeBuffers(2, 320, 240, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))
    };
    assert!(fail_hr.is_err(), "ResizeBuffers must fail while backbuffer ref is held");
    drop(held_bb);

    // Registry still has [B, B] at `gen_bb`; presenting on queue B succeeds with S_OK.
    for _ in 0..2 {
        let idx = unsafe { sc3.GetCurrentBackBufferIndex() };
        let PresentDecision::Primary { queue, generation, .. } = reg.resolve_present(sc_id, idx, 0) else {
            panic!("expected primary");
        };
        assert_eq!(generation, gen_bb);
        assert_eq!(com_id(&queue), com_id(&env.queue_b));
        let bb: ID3D12Resource = unsafe { sc.GetBuffer(idx).unwrap() };
        env.write_transition_backbuffer(&queue, &bb);
        drop(bb);
        unsafe { sc.Present(0, DXGI_PRESENT(0)).ok().expect("Present [B, B] after failed resize") };
    }

    // 4. Plain ResizeBuffers(0, ...) after ResizeBuffers1([B, B]) resets backbuffers to creation_queue A!
    env.drain_both();
    desktop_mirror::invalidate();
    unsafe {
        sc.ResizeBuffers(0, 320, 240, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))
            .expect("plain ResizeBuffers after ResizeBuffers1([B, B])");
    }
    let gen_reset = reg
        .on_resize_buffers(sc_id, 0, 2, 320, 240, DXGI_FORMAT_R8G8B8A8_UNORM.0)
        .unwrap();
    assert!(gen_reset > gen_bb);
    for _ in 0..3 {
        let idx = unsafe { sc3.GetCurrentBackBufferIndex() };
        let PresentDecision::Primary { queue, generation, .. } = reg.resolve_present(sc_id, idx, 0) else {
            panic!("expected primary");
        };
        assert_eq!(generation, gen_reset);
        assert_eq!(com_id(&queue), com_id(&env.queue_a));
        let bb: ID3D12Resource = unsafe { sc.GetBuffer(idx).unwrap() };
        env.write_transition_backbuffer(&queue, &bb);
        drop(bb);
        unsafe { sc.Present(0, DXGI_PRESENT(0)).ok().expect("Present A after plain ResizeBuffers") };
    }
    assert!(unsafe { env.device.GetDeviceRemovedReason() }.is_ok());
}

#[test]
fn warp_dummy_before_primary_foreign_after_primary_recreation_and_sentinel() {
    let mut env = WarpEnv::new();
    let dummy_win = TestWindow::new(16, 16, false);
    let game_win = TestWindow::new(320, 240, false); // hidden real game window at startup
    let foreign_win = TestWindow::new(320, 240, true);

    let mut reg = SwapchainRegistry::<ID3D12CommandQueue>::new();
    let dev_id = com_id(&env.device);

    // 1. Dummy 16x16 swapchain created BEFORE game swapchain on queue B -> ineligible.
    let dummy_sc = env.create_swapchain(&env.queue_b, dummy_win.0, 16, 16, 2);
    let dummy_cand = CandidateInfo {
        hwnd: dummy_win.0 .0 as usize,
        is_our_window: false,
        is_direct_queue: true,
        desc_width: 16,
        desc_height: 16,
        window_width: 16,
        window_height: 16,
        is_visible: false,
        is_tool_window: false,
        buffer_count: 2,
    };
    assert!(!dummy_cand.is_eligible_primary());
    let dummy_out = reg.register_created(
        com_id(&dummy_sc),
        dummy_win.0 .0 as usize,
        dev_id,
        env.queue_b.clone(),
        2,
        16,
        16,
        DXGI_FORMAT_R8G8B8A8_UNORM.0,
        dummy_cand.is_eligible_primary(),
        true,
    );
    assert!(!dummy_out.is_primary);
    assert_eq!(reg.primary_id(), None);

    // 2. Real hidden game swapchain on queue A -> becomes primary, sentinel attached.
    let primary1 = env.create_swapchain(&env.queue_a, game_win.0, 320, 240, 2);
    let p1_id = com_id(&primary1);
    let destroyed_flag = Arc::new(AtomicBool::new(false));
    unsafe {
        let sentinel = Box::into_raw(Box::new(TestSentinel {
            vtbl: &TEST_SENTINEL_VTBL,
            refs: AtomicU32::new(1),
            flag: destroyed_flag.clone(),
        }));
        let unk = windows::core::IUnknown::from_raw(sentinel.cast());
        primary1
            .SetPrivateDataInterface(&TEST_SENTINEL_GUID, &unk)
            .expect("SetPrivateDataInterface on DXGI swapchain");
        drop(unk);
    }
    let p1_out = reg.register_created(
        p1_id,
        game_win.0 .0 as usize,
        dev_id,
        env.queue_a.clone(),
        2,
        320,
        240,
        DXGI_FORMAT_R8G8B8A8_UNORM.0,
        true,
        true,
    );
    assert!(p1_out.is_primary);

    // DXGI_PRESENT_TEST passes through cleanly without mutating present_count.
    assert_eq!(
        reg.resolve_present(p1_id, 0, DXGI_PRESENT_TEST),
        PresentDecision::PassThroughTest
    );
    assert_eq!(reg.primary().unwrap().present_count, 0);

    // Real Present on primary1 (queue A).
    let idx = unsafe { primary1.GetCurrentBackBufferIndex() };
    let PresentDecision::Primary { queue, .. } = reg.resolve_present(p1_id, idx, 0) else {
        panic!("expected primary1");
    };
    let bb: ID3D12Resource = unsafe { primary1.GetBuffer(idx).unwrap() };
    env.write_transition_backbuffer(&queue, &bb);
    drop(bb);
    unsafe { primary1.Present(0, DXGI_PRESENT(0)).ok().expect("primary1 Present") };

    // 3. Foreign swapchain created AFTER primary1 presents on queue B -> stays foreign.
    let foreign_sc = env.create_swapchain(&env.queue_b, foreign_win.0, 320, 240, 2);
    let f_out = reg.register_created(
        com_id(&foreign_sc),
        foreign_win.0 .0 as usize,
        dev_id,
        env.queue_b.clone(),
        2,
        320,
        240,
        DXGI_FORMAT_R8G8B8A8_UNORM.0,
        true,
        true,
    );
    assert!(!f_out.is_primary);
    assert_eq!(reg.resolve_present(com_id(&foreign_sc), 0, 0), PresentDecision::Foreign);
    assert_eq!(reg.resolve_present(com_id(&dummy_sc), 0, 0), PresentDecision::Foreign);

    // 4. Destroy primary1 -> sentinel fires -> recreate with IDENTICAL 320x240, 2 buffers, RGBA8 on queue B!
    env.drain_both();
    drop(primary1);
    assert!(destroyed_flag.load(Acquire), "destruction sentinel must fire on final Release");
    reg.on_destroyed(p1_id);
    assert_eq!(reg.primary_id(), None);

    let primary2 = env.create_swapchain(&env.queue_b, game_win.0, 320, 240, 2);
    let p2_id = com_id(&primary2);
    let p2_out = reg.register_created(
        p2_id,
        game_win.0 .0 as usize,
        dev_id,
        env.queue_b.clone(),
        2,
        320,
        240,
        DXGI_FORMAT_R8G8B8A8_UNORM.0,
        true,
        true,
    );
    assert!(p2_out.is_primary);
    assert!(p2_out.generation > p1_out.generation);

    // Presenting primary2 on its resolved queue B succeeds cleanly.
    for _ in 0..2 {
        let idx = unsafe { primary2.GetCurrentBackBufferIndex() };
        let PresentDecision::Primary { queue, generation, .. } = reg.resolve_present(p2_id, idx, 0) else {
            panic!("expected primary2");
        };
        assert_eq!(generation, p2_out.generation);
        assert_eq!(com_id(&queue), com_id(&env.queue_b));
        let bb: ID3D12Resource = unsafe { primary2.GetBuffer(idx).unwrap() };
        env.write_transition_backbuffer(&queue, &bb);
        drop(bb);
        unsafe { primary2.Present(0, DXGI_PRESENT(0)).ok().expect("primary2 Present") };
    }
    assert!(unsafe { env.device.GetDeviceRemovedReason() }.is_ok());
}

#[test]
fn warp_cross_queue_capture_submit_sync_and_late_debug_layer_guard() {
    let mut env = WarpEnv::new();
    // P0 guard: after a D3D12 device exists, calling cvr_gpu_diag_before_device() MUST NOT remove it.
    gpu_diag::cvr_gpu_diag_note_device_created();
    unsafe { gpu_diag::cvr_gpu_diag_before_device() };
    assert!(unsafe { env.device.GetDeviceRemovedReason() }.is_ok());
    assert_eq!(gpu_diag::hr_name(0x887A_002B_u32 as i32), "DXGI_ERROR_ACCESS_DENIED");

    // Simulate capture on queue B (e.g. after ResizeBuffers1) and XR submit reading on queue A
    // (covers both `!has_own()` where SUBMIT.queue=A != capture queue B, and `has_own()` runtime queue).
    let win = TestWindow::new(256, 256, false);
    let sc3 = env.create_swapchain(&env.queue_b, win.0, 256, 256, 2);

    unsafe {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        let mut pool_tex: Option<ID3D12Resource> = None;
        let mut eye_tex: Option<ID3D12Resource> = None;
        env.device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &tex_desc,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                None,
                &mut pool_tex,
            )
            .expect("pool_tex");
        env.device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &tex_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut eye_tex,
            )
            .expect("eye_tex");
        let pool_tex = pool_tex.unwrap();
        let eye_tex = eye_tex.unwrap();

        let cap_fence: ID3D12Fence = env.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let sub_fence: ID3D12Fence = env.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let cap_alloc: ID3D12CommandAllocator = env
            .device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap();
        let sub_alloc: ID3D12CommandAllocator = env
            .device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap();
        let cap_list: ID3D12GraphicsCommandList = env
            .device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &cap_alloc, None)
            .unwrap();
        cap_list.Close().unwrap();
        let sub_list: ID3D12GraphicsCommandList = env
            .device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &sub_alloc, None)
            .unwrap();
        sub_list.Close().unwrap();

        let mk = |r: &ID3D12Resource, before, after| D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: core::mem::transmute_copy(r),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        };

        for step in 1..=4u64 {
            let idx = sc3.GetCurrentBackBufferIndex();
            let bb: ID3D12Resource = sc3.GetBuffer(idx).unwrap();

            // Capture on queue B: wait for previous submit read on queue A (`sub_fence`), copy bb -> pool_tex, signal `cap_fence`.
            if step > 1 && sub_fence.GetCompletedValue() < step - 1 {
                env.queue_b.Wait(&sub_fence, step - 1).expect("B waits submit_fence");
            }
            cap_alloc.Reset().unwrap();
            cap_list.Reset(&cap_alloc, None).unwrap();
            cap_list.ResourceBarrier(&[
                mk(&bb, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE),
                mk(&pool_tex, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            cap_list.CopyResource(&pool_tex, &bb);
            cap_list.ResourceBarrier(&[
                mk(&bb, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT),
                mk(&pool_tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);
            cap_list.Close().unwrap();
            env.queue_b
                .ExecuteCommandLists(&[Some(cap_list.cast::<ID3D12CommandList>().unwrap())]);
            env.queue_b.Signal(&cap_fence, step).expect("B signals cap_fence");

            // Submit on queue A (different from writer queue B): wait for `cap_fence`, copy pool_tex -> eye_tex, signal `sub_fence`.
            if cap_fence.GetCompletedValue() < step {
                env.queue_a.Wait(&cap_fence, step).expect("A waits cap_fence");
            }
            sub_alloc.Reset().unwrap();
            sub_list.Reset(&sub_alloc, None).unwrap();
            sub_list.CopyResource(&eye_tex, &pool_tex);
            sub_list.Close().unwrap();
            env.queue_a
                .ExecuteCommandLists(&[Some(sub_list.cast::<ID3D12CommandList>().unwrap())]);
            env.queue_a.Signal(&sub_fence, step).expect("A signals sub_fence");

            drop(bb);
            sc3.Present(0, DXGI_PRESENT(0)).ok().expect("Present B");
            env.drain_both();
            assert!(env.device.GetDeviceRemovedReason().is_ok());
        }
    }
}

#[test]
fn multi_vtable_factory_hooks_keep_distinct_originals() {
    extern "system" fn dxgi_csc() {}
    extern "system" fn dxgi_cscfh() {}
    extern "system" fn sl_csc() {}
    extern "system" fn sl_cscfh() {}
    extern "system" fn our_csc() {}
    extern "system" fn our_cscfh() {}

    let mut vt_dxgi = vec![core::ptr::null_mut::<c_void>(); 20];
    let mut vt_sl = vec![core::ptr::null_mut::<c_void>(); 20];
    vt_dxgi[10] = dxgi_csc as *mut c_void;
    vt_dxgi[15] = dxgi_cscfh as *mut c_void;
    vt_sl[10] = sl_csc as *mut c_void;
    vt_sl[15] = sl_cscfh as *mut c_void;

    unsafe {
        assert!(cvr_engine::vtable::patch(vt_dxgi.as_mut_ptr(), 10, our_csc as *mut c_void));
        assert!(cvr_engine::vtable::patch(vt_dxgi.as_mut_ptr(), 15, our_cscfh as *mut c_void));
        assert!(cvr_engine::vtable::patch(vt_sl.as_mut_ptr(), 10, our_csc as *mut c_void));
        assert!(cvr_engine::vtable::patch(vt_sl.as_mut_ptr(), 15, our_cscfh as *mut c_void));
    }

    assert_eq!(cvr_engine::vtable::original(vt_dxgi.as_mut_ptr(), 10), dxgi_csc as *mut c_void);
    assert_eq!(cvr_engine::vtable::original(vt_dxgi.as_mut_ptr(), 15), dxgi_cscfh as *mut c_void);
    assert_eq!(cvr_engine::vtable::original(vt_sl.as_mut_ptr(), 10), sl_csc as *mut c_void);
    assert_eq!(cvr_engine::vtable::original(vt_sl.as_mut_ptr(), 15), sl_cscfh as *mut c_void);
}
