//! The camera pose sites (include/Hooks/CameraPoseSites.hpp, the same table): CP2077 2.5, SHA256
//! d36e74c47592e9c656ae250078cb40b2be63c782af5bfbeff2280d43e653fab4, call sites re-found by hand (2.31 values in git
//! history). Each is an RVA and the bytes the port was written against; a hook checks them before it patches.
use cvr_engine::code::read_bytes;

pub struct Site {
    pub rva: usize,
    pub bytes: &'static str,
}

pub const SERIALIZE: Site = Site { rva: 0x187D290, bytes: "48895c2408488974" };
pub const GENERIC_SERIALIZE: Site = Site { rva: 0x26577B0, bytes: "48895c24084889742410574883ec40" };
pub const RTT_DESCRIPTOR_CALL: Site = Site { rva: 0x179C98E, bytes: "488d55b0f30f1145f8488d8d60080000e8ad5fe4fe" };
pub const BLEND: Site = Site { rva: 0x23E8CF0, bytes: "488bc4554155488da838ffff" };
/// 2.51 inlined BlendFinalize into Blend (sub_1423E8CF0); exe+0x23E9688 is `mov rbx, [rsp+1D8h]` right before `test ecx, ecx`.
pub const BLEND_FINALIZE_INLINE: Site = Site { rva: 0x23E9688, bytes: "488b9c24d801000085c97436" };
pub const WORLD_BLEND_SOURCE_READ: Site = Site { rva: 0x1E66FBC, bytes: "498b8ec0000000" };
pub const WORLD_BLEND_STORE: Site = Site { rva: 0x1E67586, bytes: "f2410f1007498d9ee0feffff" };
pub const WORLD_BLEND_NOTIFY_CALL: Site = Site { rva: 0x1E675BD, bytes: "ff9040020000" };
pub const SETUP_COPY: Site = Site { rva: 0x187C260, bytes: "f20f1002f20f1101" };
pub const MAIN_READ: Site = Site { rva: 0x23E8640, bytes: "488bc44889580848" };
pub const RTT_BUILD: Site = Site { rva: 0x179C720, bytes: "4c8bdc5557415449" };
pub const RTT_REFRESH: Site = Site { rva: 0x179ED60, bytes: "4889742410574883ec40488b415048" };
pub const PANZER_AIM_UPDATE: Site = Site { rva: 0x2709E80, bytes: "40534883ec504c8b81e00000000f57c0" };
pub const PANZER_AIM_CALL: Site = Site { rva: 0x2708EB4, bytes: "e8c70f0000" };
pub const PANZER_WEAPON_AIM: Site = Site { rva: 0x2631920, bytes: "488bc448895810488970184889782055" };
pub const VEHICLE_CAMERA_POSITION: Site = Site { rva: 0x26A40B0, bytes: "40534883ec404c8bc1488bda8b89a000" };
pub const PANZER_WEAPON_POSITION_CALL: Site = Site { rva: 0x2631BC5, bytes: "e8e6240700" };
/// 2.51 inlined VehicleCameraRotation inside PanzerWeaponAim (sub_142631920): call sub_140288DE0 right after GetWorldOrientation writes [rsp+30h].
pub const PANZER_WEAPON_ROTATION_INLINE_CALL: Site = Site { rva: 0x2631C2F, bytes: "e8ac71c5fd" };
pub const VEHICLE_WEAPON_LAUNCH: Site = Site { rva: 0x2632C10, bytes: "48895c2408488974241048897c24184c" };
pub const VEHICLE_WEAPON_TARGETED_LAUNCH_CALL: Site = Site { rva: 0x2632861, bytes: "e8aa030000" };
pub const DESCRIPTOR_BUILD: Site = Site { rva: 0x5E2950, bytes: "48895c2408574883" };
pub const CAMERA_CLONE: Site = Site { rva: 0x5E2FE0, bytes: "48895c2408488974" };
pub const RENDER_BUILD: Site = Site { rva: 0x5E2CD0, bytes: "48895c2408574883" };
pub const CAMERA_COPY: Site = Site { rva: 0x5E3530, bytes: "48895c2408488974" };
pub const RENDER_CALL: Site = Site { rva: 0x3464CEE, bytes: "4c8d87d02e0000488d55c0488d4d60e8cedf17fd" };

/// The site's bytes in the image at `exe` are the ones the port was written against.
pub fn site_matches(exe: usize, site: &Site) -> bool {
    let hex = site.bytes.as_bytes();
    let mut expected = Vec::with_capacity(hex.len() / 2);
    for pair in hex.chunks(2) {
        let Some(b) = core::str::from_utf8(pair).ok().and_then(|s| u8::from_str_radix(s, 16).ok()) else { return false };
        expected.push(b);
    }
    let mut actual = vec![0u8; expected.len()];
    read_bytes(exe + site.rva, &mut actual) && actual == expected
}
