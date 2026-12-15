//! World UI resolution on 2.51. Scale the shared texture and the rectangles
//! inserted into it together. The game still chooses between the same logical
//! tiers and the separate full-size target, using its original coverage rules.
use core::cell::Cell;
use cvr_engine::code::read;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

type Size = [f32; 2];
const STOCK: u32 = 2048;
const DEFAULT: u32 = 4096;

const SIZES: [u32; 4] = [STOCK, DEFAULT, 6144, 8192];

// A missing key includes older vrport.ini files. An explicit but invalid
// size opts out. Never use an arbitrary value as a texture dimension.
fn parse(text: &str) -> u32 {
    let entry = text
        .trim_start_matches('\u{feff}')
        .lines()
        .rev()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "xr_world_ui_atlas");
    let Some((_, value)) = entry else {
        return DEFAULT;
    };
    value
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| SIZES.contains(n))
        .unwrap_or(STOCK)
}

// The game constructs the atlas at startup. Menu edits and file reloads
// only change the next launch, even if the builder runs again this session.
pub(super) struct Setting {
    pub(super) startup: u32,
    requested: AtomicU32,
}

impl Setting {
    fn new(startup: u32) -> Self {
        Self {
            startup,
            requested: AtomicU32::new(startup),
        }
    }

    pub(super) fn pixels(&self) -> u32 {
        self.requested.load(Relaxed)
    }

    pub(super) fn index(&self) -> i32 {
        (self.pixels() / STOCK) as i32 - 1
    }

    pub(super) fn select(&self, index: i32) {
        if let Some(&size) = SIZES.get(index as usize) {
            self.requested.store(size, Relaxed);
        }
    }
}

// One mip, RGBA8 sRGB, four bytes per texel.
pub(super) fn mib(pixels: u32) -> i32 {
    (u64::from(pixels).pow(2) * 4 / (1024 * 1024)) as i32
}

// The atlas functions are generic. Restrict scaling to this thread, exact
// object and synchronous builder invocation. Do not retain game pointers.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Scope {
    Outside,
    Creating(usize),
    Packing(usize, u32),
}

thread_local! {
    static SCOPE: Cell<Scope> = const { Cell::new(Scope::Outside) };
}

fn building<T>(atlas: Option<usize>, run: impl FnOnce() -> T) -> T {
    let outer = SCOPE.replace(atlas.map_or(Scope::Outside, Scope::Creating));
    let result = run();
    SCOPE.set(outer);
    result
}

// Check the logical 1, 2, ... 64 slot table before changing either input.
// The first tier owns a dedicated 2048 texture and bypasses this packer.
fn shared_atlas(manager: usize) -> Option<usize> {
    if manager == 0
        || read::<u32>(manager + 0x0C)? != 7
        || read::<u32>(manager + 0x1C)? != 0
        || read::<Size>(manager + 0x4C)? != [1920., 1080.]
    {
        return None;
    }
    let tiers = read::<usize>(manager)?;
    if tiers == 0 {
        return None;
    }
    for i in 0..7 {
        let entry = tiers + i * 24;
        if read::<u32>(entry)? != 1 << i || read::<Size>(entry + 4)? != [(STOCK >> i) as f32; 2] {
            return None;
        }
    }
    read::<usize>(manager + 0x20).filter(|&p| p != 0)
}

// Only accept the first matching creation. Keep the scope inactive inside
// the initializer, so any calls it makes see the original arguments.
fn initialize(
    atlas: usize,
    size: *const Size,
    texture: u8,
    padding: f32,
    pixels: u32,
    run: impl FnOnce(*const Size),
) -> bool {
    let scope = SCOPE.get();
    if matches!(scope, Scope::Creating(a) | Scope::Packing(a, _) if a == atlas) {
        SCOPE.set(Scope::Outside);
        if scope == Scope::Creating(atlas)
            && texture == 1
            && padding == 0.
            && read::<Size>(size as usize) == Some([STOCK as f32; 2])
        {
            run(&[pixels as f32; 2]);
            SCOPE.set(Scope::Packing(atlas, pixels / STOCK));
            return true;
        }
    }
    run(size);
    false
}

fn packed_size(atlas: usize, size: *const Size) -> Option<Size> {
    let Scope::Packing(active, scale) = SCOPE.get() else {
        return None;
    };
    if active != atlas {
        return None;
    }
    Some(read::<Size>(size as usize)?.map(|v| v * scale as f32))
}

#[cfg(feature = "rust-build")]
pub(super) use hooks::{enabled, install, reload, setting};

#[cfg(feature = "rust-build")]
mod hooks {
    use super::*;
    use core::ffi::c_void;
    use cvr_engine::code::image_base;
    use cvr_engine::hooks::{install_chain, Detour};
    use cvr_host::{log, paths};
    use std::io::ErrorKind;
    use std::sync::OnceLock;

    const BUILD: usize = 0xD3D0F0;
    const CREATE: usize = 0x3929630;
    const PACK: usize = 0x39297C0;

    type Build = unsafe extern "C" fn(usize);
    type Create = unsafe extern "C" fn(usize, *const Size, u8, f32);
    type Pack = unsafe extern "C" fn(usize, u64, *const Size) -> *mut c_void;
    static mut ORIGINAL_BUILD: *mut c_void = core::ptr::null_mut();
    static mut ORIGINAL_CREATE: *mut c_void = core::ptr::null_mut();
    static mut ORIGINAL_PACK: *mut c_void = core::ptr::null_mut();

    fn read_config() -> u32 {
        let path = paths::file(paths::Folder::Config, "vrport.ini");
        match std::fs::read(path) {
            Ok(bytes) => parse(&String::from_utf8_lossy(&bytes)),
            Err(e) if e.kind() == ErrorKind::NotFound => DEFAULT,
            Err(_) => {
                log!("[world-ui] cannot read vrport.ini, keeping 2048\n");
                STOCK
            }
        }
    }

    pub(crate) fn setting() -> &'static Setting {
        static SETTING: OnceLock<Setting> = OnceLock::new();
        SETTING.get_or_init(|| Setting::new(read_config()))
    }

    pub(crate) fn reload() {
        setting().requested.store(read_config(), Relaxed);
    }

    pub(crate) extern "C" fn enabled() -> bool {
        setting().startup != STOCK
    }

    unsafe extern "C" fn build(manager: usize) {
        // SAFETY: the boot chain installs all three trampolines before enabling any.
        let original = unsafe { core::mem::transmute::<*mut c_void, Build>(ORIGINAL_BUILD) };
        let atlas = shared_atlas(manager);
        if atlas.is_none() {
            log!("[world-ui] unexpected manager layout, keeping the native atlas\n");
        }
        // SAFETY: forward the engine's manager unchanged.
        building(atlas, || unsafe { original(manager) });
    }

    unsafe extern "C" fn create(atlas: usize, size: *const Size, texture: u8, padding: f32) {
        // SAFETY: the guarded 2.51 texture packer initializer.
        let original = unsafe { core::mem::transmute::<*mut c_void, Create>(ORIGINAL_CREATE) };
        let pixels = setting().startup;
        let changed = initialize(atlas, size, texture, padding, pixels, |dimensions| {
            // SAFETY: the initializer copies the two dimensions during this call.
            unsafe { original(atlas, dimensions, texture, padding) }
        });
        if changed {
            log!(
                "[world-ui] shared atlas {} x {}, dedicated target unchanged\n",
                pixels,
                pixels
            );
        }
    }

    unsafe extern "C" fn pack(atlas: usize, id: u64, size: *const Size) -> *mut c_void {
        // SAFETY: the guarded 2.51 rectangle packer.
        let original = unsafe { core::mem::transmute::<*mut c_void, Pack>(ORIGINAL_PACK) };
        // The packer consumes a copy. The builder keeps the logical dimensions
        // for the coverage thresholds, even when the physical texture is larger.
        let physical = packed_size(atlas, size);
        let dimensions = physical.as_ref().map_or(size, core::ptr::from_ref);
        // SAFETY: both pairs remain live for the duration of this call.
        unsafe { original(atlas, id, dimensions) }
    }

    pub(crate) extern "C" fn install() -> bool {
        let base = image_base();
        // Verify both direct calls in the builder as well as the three entries.
        if base == 0
            || read::<[u8; 5]>(base + 0xD3D145) != Some([0xE8, 0xE6, 0xC4, 0xBE, 0x02])
            || read::<[u8; 5]>(base + 0xD3D3FE) != Some([0xE8, 0xBD, 0xC3, 0xBE, 0x02])
        {
            log!("[world-ui] unexpected atlas builder, leaving the game unchanged\n");
            return false;
        }
        let chain = [
            Detour {
                name: "WorldUiAtlasCreate",
                target: CREATE,
                absolute: false,
                detour: create as *const c_void,
                original: core::ptr::addr_of_mut!(ORIGINAL_CREATE),
                expect: Some("48 89 5C 24 08 48 89 74 24 10 48 89 7C 24 18 4C"),
            },
            Detour {
                name: "WorldUiAtlasPack",
                target: PACK,
                absolute: false,
                detour: pack as *const c_void,
                original: core::ptr::addr_of_mut!(ORIGINAL_PACK),
                expect: Some("48 89 5C 24 08 48 89 6C 24 10 48 89 74 24 18 48"),
            },
            Detour {
                name: "WorldUiAtlasBuild",
                target: BUILD,
                absolute: false,
                detour: build as *const c_void,
                original: core::ptr::addr_of_mut!(ORIGINAL_BUILD),
                expect: Some("48 8B C4 48 89 48 08 55 53 56 41 56 41 57 48 8D"),
            },
        ];
        // SAFETY: boot only, 2.51 build and entry guards, static trampoline slots.
        unsafe { install_chain("world-ui-atlas", &chain) }.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        assert_eq!(parse(""), 4096);
        assert_eq!(parse("xr_menu_fov=65\n# xr_world_ui_atlas=8192"), 4096);
        assert_eq!(parse("\u{feff}xr_world_ui_atlas = 6144\r\n"), 6144);
        assert_eq!(
            parse("xr_world_ui_atlas=8192\nxr_world_ui_atlas=2048"),
            STOCK
        );
        for bad in ["", "0", "8193", "-1", "2.5", "16384"] {
            assert_eq!(parse(&format!("xr_world_ui_atlas={bad}")), STOCK);
        }
    }

    #[test]
    fn menu_changes_only_the_next_launch() {
        let setting = Setting::new(DEFAULT);
        assert_eq!(setting.index(), 1);
        for (index, size, memory) in [(0, 2048, 16), (1, 4096, 64), (2, 6144, 144), (3, 8192, 256)]
        {
            setting.select(index);
            assert_eq!(setting.index(), index);
            assert_eq!(setting.pixels(), size);
            assert_eq!(mib(size), memory);
            assert_eq!(setting.startup, DEFAULT);
            assert_eq!(parse(&format!("xr_world_ui_atlas={size}\n")), size);
        }
        setting.select(4);
        setting.select(-1);
        assert_eq!(setting.pixels(), 8192);
    }

    #[test]
    fn manager_layout() {
        let tiers: [[u32; 6]; 7] = core::array::from_fn(|i| {
            let side = ((STOCK >> i) as f32).to_bits();
            [1 << i, side, side, 0, 0, 0]
        });
        let mut manager = [0u32; 0x90 / 4];
        let ptr = tiers.as_ptr() as usize;
        manager[0] = ptr as u32;
        manager[1] = (ptr >> 32) as u32;
        manager[3] = 7;
        manager[8] = 42;
        manager[19] = 1920f32.to_bits();
        manager[20] = 1080f32.to_bits();
        assert_eq!(shared_atlas(manager.as_ptr() as usize), Some(42));
        for (index, bad) in [(3, 6), (7, 1), (8, 0), (19, 0)] {
            let mut changed = manager;
            changed[index] = bad;
            assert_eq!(shared_atlas(changed.as_ptr() as usize), None);
        }
    }

    #[test]
    fn unexpected_initialization_disables_scaling() {
        for (size, texture, padding) in [
            ([2048., 1024.], 1, 0.),
            ([2048.; 2], 0, 0.),
            ([2048.; 2], 1, 1.),
        ] {
            building(Some(42), || {
                assert!(!initialize(42, &size, texture, padding, DEFAULT, |p| {
                    assert_eq!(p, &size as *const Size)
                }));
                assert_eq!(packed_size(42, &[32.; 2]), None);
                assert_eq!(SCOPE.get(), Scope::Outside);
            });
        }
    }

    #[test]
    fn preserves_every_shared_slot_and_ignores_other_builds() {
        for scale in [2, 3, 4] {
            building(Some(42), || {
                let size = [32.; 2];
                assert_eq!(packed_size(42, &size), None);
                let native = [STOCK as f32; 2];
                assert!(!initialize(
                    43,
                    &native,
                    1,
                    0.,
                    STOCK * scale,
                    |p| assert_eq!(p, &native as *const Size)
                ));
                assert!(initialize(42, &native, 1, 0., STOCK * scale, |p| {
                    assert_eq!(read::<Size>(p as usize), Some([(STOCK * scale) as f32; 2]));
                    assert_eq!(packed_size(42, &size), None);
                }));
                assert_eq!(packed_size(43, &size), None);
                building(None, || assert_eq!(packed_size(42, &size), None));
                std::thread::spawn(|| assert_eq!(packed_size(42, &[32.; 2]), None))
                    .join()
                    .unwrap();
                let mut count = 0;
                for tier in 1..=6 {
                    let logical = [(STOCK >> tier) as f32; 2];
                    for _ in 0..(1 << tier) {
                        let physical = packed_size(42, &logical).unwrap();
                        assert_eq!(physical, [(STOCK * scale >> tier) as f32; 2]);
                        assert_eq!(
                            physical[0] / (STOCK * scale) as f32,
                            logical[0] / STOCK as f32
                        );
                        count += 1;
                    }
                }
                assert_eq!(count, 126);
            });
            assert_eq!(SCOPE.get(), Scope::Outside);
        }
    }
}
