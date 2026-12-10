//! The weapon in the hand as the game's rules see it, left-handed.
//!
//! Left-handed the weapon is really in AttachmentSlots.WeaponLeft (left_handed.rs) and the right hand is empty. The
//! game's rules know one weapon hand, WeaponRight: the perks' "weapon held" checks (ItemInSlotPrereq, the stat groups
//! of ApplyStatGroupEffector), the block and deflect of DamageSystem / DamageManager, RPGManager, the player's own
//! held-weapon bookkeeping, the AI watching the player's weapon ... With nothing there all of them answered "no
//! weapon": perks and the blade's bullet deflect did not work in the left hand. Here, for the
//! player's lone weapon in the left hand, the rules' WeaponRight is that weapon -- by the two ways they learn it:
//!
//! - reads: TransactionSystem.GetItemInSlot(player, WeaponRight), called from script, empty -> the left hand's weapon.
//!   Not for the equipment machinery, which left_handed.rs drives with the real slots: a call made under the player
//!   state machine (a DefaultTransition) or the equipment system, a call from native code (the port's own calls run
//!   in a root frame of "$CyberpunkVRPort", CET's in "$Lua"), a function that names WeaponLeft itself (it handles
//!   both hands: the "held items" helpers would get the left weapon twice), or the player's own bookkeeping of its
//!   hands (a PlayerPuppet method: its m_equippedRightHandWeapon / m_equippedLeftHandWeapon are what the port's rig
//!   reads to know which hand holds the weapon -- player_camera_state.rs).
//! - events: an attachment slot listener asking for WeaponRight (the engine passes it only that slot's events, native
//!   filter of AttachmentSlotsScriptListener) is given the left hand's equip / unequip events of the player's weapon
//!   as WeaponRight's. Not the state machine's listener (DefaultTransitionAttachmentSlotsCallback) nor the player's
//!   own (PlayerPuppetAttachmentSlotsCallback, the rig's source above).
//!
//! Live only while the controls are left-handed and the player's right weapon slot is empty (a frame's snapshot).
use super::lobby_rtti::{self as rt, A};
use core::ffi::c_void;
use red4ext_abi::function::{function_flags, BaseFunction};
use red4ext_abi::handle::Handle;
use red4ext_abi::rtti::{object_class, Class, IType};
use red4ext_abi::stack::{StackFrame, StackType};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

type Item = [u64; 2];
/// A TweakDBID's identity: the name's hash and length (the offset above is a lookup cache).
const TDB_KEY: u64 = 0xFF_FFFF_FFFF;

/// Left-handed, the player's right weapon slot empty: this frame's answer.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The development switch ("held 0" / "held 1"): the view off keeps the real slots everywhere.
static ENABLED: AtomicBool = AtomicBool::new(true);
pub(super) fn set_enabled(on: bool) {
    ENABLED.store(on, Relaxed);
}
/// The player's instance.
static PLAYER: AtomicUsize = AtomicUsize::new(0);
/// The player's weapons: the equipment's weapon slots and the left hand's.
static ITEMS: Mutex<Vec<Item>> = Mutex::new(Vec::new());

struct Ids {
    left: u64,
    right: u64,
    machinery: [usize; 3],
    /// Aiming & zoom state-machine classes that never touch WeaponLeft directly: allow them to read the left-hand
    /// weapon as WeaponRight so Focus (Cool_Left_Milestone_2), PlayerAiming, and ZoomTransition work left-handed (#356).
    aiming_allow: [usize; 5],
    machine_listeners: [usize; 2],
    default_cb: usize,
    player: usize,
    weapon: usize,
}
fn ids() -> &'static Ids {
    static IDS: OnceLock<Ids> = OnceLock::new();
    IDS.get_or_init(|| {
        let class = |n: &str| crate::script_call::class_any(n).map_or(0, |c| c as *const Class as usize);
        Ids {
            left: red4ext_abi::tweakdbid::from_name("AttachmentSlots.WeaponLeft"),
            right: red4ext_abi::tweakdbid::from_name("AttachmentSlots.WeaponRight"),
            machinery: [class("DefaultTransition"), class("EquipmentSystemPlayerData"), class("EquipmentSystem")],
            aiming_allow: [
                class("AimingStateEvents"),
                class("AimingStateDecisions"),
                class("ZoomTransition"),
                class("ZoomLevelAimDecisions"),
                class("ZoomLevelAimEvents"),
            ],
            machine_listeners: [class("DefaultTransitionAttachmentSlotsCallback"), class("PlayerPuppetAttachmentSlotsCallback")],
            default_cb: class("DefaultTransitionAttachmentSlotsCallback"),
            player: class("PlayerPuppet"),
            weapon: class("WeaponObject"),
        }
    })
}
fn class_name(c: &Class) -> &'static str {
    // SAFETY: a class is an IType.
    unsafe { (*(c as *const Class as *const IType)).name().text() }
}
fn same_tdb(a: u64, b: u64) -> bool {
    a & TDB_KEY == b & TDB_KEY
}
fn same_item(a: &Item, b: &Item) -> bool {
    a[0] == b[0] && (a[1] & 0xFFFF_FFFF_FFFF) == (b[1] & 0xFFFF_FFFF_FFFF)
}
/// Whether the object's class is `class` or derives from it.
fn is_a(object: *const c_void, class: usize) -> bool {
    if object.is_null() || class == 0 {
        return false;
    }
    // SAFETY: a live engine object.
    let mut c = unsafe { object_class(object) };
    while let Some(k) = c {
        if k as *const Class as usize == class {
            return true;
        }
        c = k.parent();
    }
    false
}

// ---- the snapshot ----------------------------------------------------------------------------------------------------
/// Every frame: whether the view is live, and the player's weapons (the equipment's every half second).
pub(super) fn tick(dt: f64) {
    static CLOCK: Mutex<f64> = Mutex::new(1.0);
    let pl = super::belt::player();
    PLAYER.store(pl.instance as usize, Relaxed);
    if pl.is_null() || !ENABLED.load(Relaxed) || !super::left_handed::left_handed() {
        ACTIVE.store(false, Relaxed);
        return;
    }
    let ts = super::belt::transactions();
    let ids = ids();
    let in_slot = |slot: u64| rt::obj(&ts, "GetItemInSlot", &[A::H(&pl), A::Name(slot)]);
    let right = in_slot(ids.right);
    let right_empty = right.is_null() || !super::menu_rt::is_a(&right, "WeaponObject");
    let was = ACTIVE.swap(right_empty, Relaxed);
    if was != right_empty {
        cvr_host::log!("[held] the left hand's weapon is the rules' held weapon: {right_empty} (from Rust)\n");
    }
    let left = in_slot(ids.left);
    let left_id = if left.is_null() { None } else { rt::call(&left, "GetItemID", &[]).map(|o| unsafe { *(o.as_ptr() as *const Item) }) };
    let mut clock = CLOCK.lock().unwrap_or_else(|p| p.into_inner());
    *clock += dt;
    let refresh = *clock >= 0.5;
    if refresh {
        *clock = 0.0;
    }
    drop(clock);
    let mut items = ITEMS.lock().unwrap_or_else(|p| p.into_inner());
    if refresh {
        items.clear();
        let data = rt::static_obj("EquipmentSystem", "GetData", &[A::H(&pl)]);
        let area = crate::script_call::enum_value("gamedataEquipmentArea", "Weapon").unwrap_or(0) as u64;
        for slot in 0..4 {
            if let Some(id) = super::holster::equip_slot_item(&data, area, slot).filter(|i| i[0] != 0) {
                items.push(id);
            }
        }
    }
    if let Some(id) = left_id.filter(|i| i[0] != 0) {
        if !items.iter().any(|i| same_item(i, &id)) {
            items.push(id);
        }
    }
}
fn player_weapon(item: &Item) -> bool {
    item[0] != 0 && ITEMS.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|i| same_item(i, item))
}

// ---- reads -----------------------------------------------------------------------------------------------------------
/// The replaced GetItemInSlot's original and its parameter / result types.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static TYPES: OnceLock<[usize; 3]> = OnceLock::new();

/// TransactionSystem.GetItemInSlot(obj, slotID) -> ref<ItemObject>, as the script VM calls it.
unsafe extern "C" fn get_item_in_slot(context: *mut c_void, frame: *mut StackFrame, out: *mut c_void, _a4: i64) {
    // SAFETY: the VM's frame of this call.
    let Some(frame) = (unsafe { frame.as_mut() }) else { return };
    let mut owner = Handle::null();
    let mut slot = 0u64;
    // SAFETY: the two parameters, evaluated once into constructed storage of their types.
    unsafe {
        frame.get_parameter_with((&raw mut owner).cast(), core::ptr::null_mut());
        frame.get_parameter_with((&raw mut slot).cast(), core::ptr::null_mut());
    }
    frame.finish_params();
    let ctx = if context.is_null() { frame.context } else { context };
    let mut local = Handle::null();
    let dest: *mut Handle = if out.is_null() { &raw mut local } else { out.cast() };
    // SAFETY: the original with the call's own values; the result is the caller's handle storage (or ours).
    unsafe { run(ctx, &owner, slot, dest) };
    let ids = ids();
    // SAFETY: the result just written.
    if !unsafe { (*dest).instance.is_null() } || !same_tdb(slot, ids.right) || !ACTIVE.load(Relaxed) || owner.instance as usize != PLAYER.load(Relaxed) || PLAYER.load(Relaxed) == 0 {
        return;
    }
    if !rules_caller(frame) {
        return;
    }
    let mut left = Handle::null();
    // SAFETY: as above, for the left hand's slot.
    unsafe { run(ctx, &owner, ids.left, &raw mut left) };
    if is_a(left.instance, ids.weapon) {
        said_read(frame);
        // SAFETY: the caller's result storage, a handle.
        unsafe { *dest = left };
    }
}
unsafe fn run(ctx: *mut c_void, owner: &Handle, slot: u64, dest: *mut Handle) {
    let Some([p0, p1, ret]) = TYPES.get().copied() else { return };
    let mut s = slot;
    let mut args = [
        StackType { ty: p0 as *mut IType, value: (owner as *const Handle).cast_mut().cast() },
        StackType { ty: p1 as *mut IType, value: (&raw mut s).cast() },
    ];
    let mut result = StackType { ty: ret as *mut IType, value: dest.cast() };
    // SAFETY: the replaced original with live values of its parameter types; the result a handle.
    unsafe { crate::script_hooks::run_replaced(ORIGINAL.load(Relaxed), ctx, &mut args, &mut result) };
}

/// A frame's function: native (our "$CyberpunkVRPort" root, CET's "$Lua", the engine's) or none.
fn native_origin(func: *const BaseFunction) -> bool {
    // SAFETY: the frame's function object.
    let Some(f) = (unsafe { func.as_ref() }) else { return true };
    f.flags & function_flags::IS_NATIVE != 0 || f.full_name.text().starts_with('$')
}
/// The call is the rules': made from script, under neither the state machine nor the equipment system, by a function
/// that does not name the left hand itself.
fn rules_caller(frame: &StackFrame) -> bool {
    let ids = ids();
    if native_origin(frame.func.cast()) || is_a(frame.context, ids.player) || names_left_hand(frame.func.cast(), frame.code) {
        return false;
    }
    let mut f: *const StackFrame = frame;
    for _ in 0..64 {
        // SAFETY: the VM's chain of live frames.
        let Some(fr) = (unsafe { f.as_ref() }) else { return true };
        if native_origin(fr.func.cast()) {
            return false;
        }
        if ids.machinery.iter().any(|&c| is_a(fr.context, c)) && !ids.aiming_allow.iter().any(|&c| is_a(fr.context, c)) {
            return false;
        }
        f = fr.parent;
    }
    true
}
/// Whether the function's bytecode holds WeaponLeft's TweakDBID (a constant): it tells the hands apart itself.
/// Cached by function; the bytecode is found as the buffer holding the frame's position in it.
fn names_left_hand(func: *const BaseFunction, code: *const u8) -> bool {
    static SEEN: Mutex<Option<HashMap<usize, bool>>> = Mutex::new(None);
    let key = func as usize;
    if let Some(&v) = SEEN.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(HashMap::new).get(&key) {
        return v;
    }
    let left = ids().left & TDB_KEY;
    // SAFETY: CBaseFunction's bytecode block (+0x78, 0x30 bytes: the buffer's pointer and size among its words).
    let words = unsafe { *((func as *const u8).add(0x78) as *const [u64; 6]) };
    let at = code as u64;
    let mut range = None;
    for i in 0..5 {
        let start = words[i];
        for size in [words[i + 1] & 0xFFFF_FFFF, words[i + 1] >> 32] {
            if start != 0 && size > 0 && size < 1 << 22 && at >= start && at < start + size {
                range = Some((start, size));
            }
        }
    }
    let named = match range {
        // SAFETY: the function's own bytecode buffer.
        Some((start, size)) => {
            let bytes = unsafe { core::slice::from_raw_parts(start as *const u8, size as usize) };
            bytes.windows(8).any(|w| u64::from_le_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]) & TDB_KEY == left)
        }
        None => {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| cvr_host::log!("[held] a caller's bytecode was not found in its function; its reads stay the real slots (from Rust)\n"));
            true
        }
    };
    SEEN.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(HashMap::new).insert(key, named);
    named
}
fn said_read(frame: &StackFrame) {
    static SAID: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|p| p.into_inner());
    let key = frame.func as usize;
    if said.len() < 40 && !said.contains(&key) {
        said.push(key);
        // SAFETY: the frame's function object.
        let name = unsafe { (frame.func as *const BaseFunction).as_ref() }.map_or("?", |f| f.full_name.text());
        cvr_host::log!("[held] {name}: WeaponRight read as the left hand's weapon (from Rust)\n");
    }
}

// ---- events ----------------------------------------------------------------------------------------------------------
/// AttachmentSlotsScriptListener's event methods (listener, &item, slot): each hands the script callback (+0x40) the
/// event through the callback's slot filter.
/// 2.5: thunk calling a shared helper (`sub rsp,38h; movups xmm0,[rdx]; mov rcx,[rcx+40h]; ...; call`).
const EVENT_THUNK_25: [u8; 29] = [
    0x48, 0x83, 0xEC, 0x38, 0x0F, 0x10, 0x02, 0x48, 0x8B, 0x49, 0x40, 0x49, 0x8B, 0xC0, 0x4C, 0x8D, 0x44, 0x24, 0x20, 0x48, 0x8B, 0xD0, 0xF3, 0x0F,
    0x7F, 0x44, 0x24, 0x20, 0xE8,
];
/// 2.51: PGO inlined the filter into all 13 event methods (`push rbx; sub rsp,40h; mov rbx,[rcx+40h]; movups xmm0,[rdx];
/// mov [rsp+58h],r8; mov ecx,[rbx+40h]; movaps [rsp+30h],xmm0; test ecx,ecx`).
const EVENT_THUNK_251: [u8; 28] = [
    0x40, 0x53, 0x48, 0x83, 0xEC, 0x40, 0x48, 0x8B, 0x59, 0x40, 0x0F, 0x10, 0x02, 0x4C, 0x89, 0x44, 0x24, 0x58, 0x8B, 0x4B, 0x40, 0x0F, 0x29, 0x44,
    0x24, 0x30, 0x85, 0xC9,
];
type EventFn = unsafe extern "C" fn(*mut u8, *const Item, u64);
static EVENT_ORIGINAL: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];

unsafe extern "C" fn event<const I: usize>(listener: *mut u8, item: *const Item, slot: u64) {
    // SAFETY: the engine's listener and event.
    let slot = unsafe { event_slot(listener, item, slot) };
    let f = EVENT_ORIGINAL[I].load(Relaxed);
    // SAFETY: the method this one stands for, with the event's arguments.
    unsafe { core::mem::transmute::<usize, EventFn>(f)(listener, item, slot) }
}
/// The slot the callback is told: the left hand's event of the player's weapon as WeaponRight's for a WeaponRight
/// listener of the rules; else the event's own.
unsafe fn event_slot(listener: *mut u8, item: *const Item, slot: u64) -> u64 {
    let ids = ids();
    if !ACTIVE.load(Relaxed) || !same_tdb(slot, ids.left) || listener.is_null() {
        return slot;
    }
    // SAFETY: the listener's script callback (AttachmentSlotsScriptCallback: slotID at +0x40).
    let cb = unsafe { *(listener.add(0x40) as *const *const u8) };
    if cb.is_null() {
        return slot;
    }
    let wants = unsafe { core::ptr::read_unaligned(cb.add(0x40) as *const u64) };
    if !same_tdb(wants, ids.right) {
        return slot;
    }
    if ids.machine_listeners.iter().any(|&c| is_a(cb.cast(), c)) {
        // Allow DefaultTransitionAttachmentSlotsCallback only when its m_transitionOwner is AimingState* (#356),
        // keeping m_hasRightHandItemEquipped / m_itemChanged / m_hasThrowableMeleeWeapon accurate left-handed.
        let mut allow_aim_cb = false;
        if is_a(cb.cast(), ids.default_cb) {
            if let Some(cls) = unsafe { object_class(cb.cast()) } {
                let prop = cls
                    .property(red4ext_abi::cname::CName::hashed("transitionOwner"))
                    .or_else(|| cls.property(red4ext_abi::cname::CName::hashed("m_transitionOwner")));
                if let Some(prop) = prop {
                    // WeakHandle<DefaultTransition>: instance pointer at +0 (may live in scriptable value holder).
                    let slot = unsafe { prop.value_ptr::<*const c_void>(cb.cast_mut().cast()) };
                    if !slot.is_null() {
                        let owner = unsafe { *slot };
                        if is_a(owner, ids.aiming_allow[0]) || is_a(owner, ids.aiming_allow[1]) {
                            allow_aim_cb = true;
                        }
                    }
                }
            }
        }
        if !allow_aim_cb {
            return slot;
        }
    }
    // SAFETY: the event's item.
    let Some(id) = (unsafe { item.as_ref() }) else { return slot };
    if !player_weapon(id) {
        // Avoid dropping equip events for newly looted/drawn weapons that fire before the 0.5 s ITEMS refresh (#356).
        let pl = super::belt::player();
        let mut live_ok = false;
        if !pl.is_null() {
            let ts = super::belt::transactions();
            let left_obj = rt::obj(&ts, "GetItemInSlot", &[A::H(&pl), A::Name(ids.left)]);
            if !left_obj.is_null() && is_a(left_obj.instance, ids.weapon) {
                if let Some(lid) = rt::call(&left_obj, "GetItemID", &[]).map(|o| unsafe { *(o.as_ptr() as *const Item) }) {
                    if same_item(&lid, id) {
                        live_ok = true;
                        let mut items = ITEMS.lock().unwrap_or_else(|p| p.into_inner());
                        if !items.iter().any(|i| same_item(i, id)) {
                            items.push(*id);
                        }
                    }
                }
            }
        }
        if !live_ok {
            return slot;
        }
    }
    static SAID: AtomicU32 = AtomicU32::new(0);
    if SAID.fetch_add(1, Relaxed) < 12 {
        // SAFETY: the callback, a live script object.
        let class = unsafe { object_class(cb.cast()) }.map_or("?", class_name);
        cvr_host::log!("[held] {class}: the left hand's slot event given as WeaponRight's (from Rust)\n");
    }
    wants
}

/// The reads' handler and the listener's event methods in place; once, with the RTTI up.
pub(super) fn install() {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        let ids = ids();
        cvr_host::log!(
            "[held] classes: machinery {:?}, machine listeners {:?}, player {}, weapon {} (from Rust)\n",
            ids.machinery.map(|c| c != 0),
            ids.machine_listeners.map(|c| c != 0),
            ids.player != 0,
            ids.weapon != 0
        );
        install_reads();
        install_events();
    });
}
fn install_reads() {
    let Some(cls) = crate::script_call::class_any("gameTransactionSystem").or_else(|| crate::script_call::class_any("TransactionSystem")) else {
        cvr_host::log!("[held] no TransactionSystem class; reads not taken (from Rust)\n");
        return;
    };
    // the parameter and result types, from the function itself
    let Some(f) = find_member(cls, "GetItemInSlot") else {
        cvr_host::log!("[held] TransactionSystem.GetItemInSlot not found (from Rust)\n");
        return;
    };
    let params = f.params.as_slice();
    // SAFETY: the function's own parameter and return properties.
    let types = unsafe {
        match (params.first().and_then(|p| p.as_ref()), params.get(1).and_then(|p| p.as_ref()), f.return_type.as_ref()) {
            (Some(a), Some(b), Some(r)) if params.len() == 2 => Some([a.ty as usize, b.ty as usize, r.ty as usize]),
            _ => None,
        }
    };
    let Some(types) = types else {
        cvr_host::log!("[held] GetItemInSlot's signature is not (obj, slotID) -> handle; reads not taken (from Rust)\n");
        return;
    };
    let _ = TYPES.set(types);
    let name = class_name(cls);
    match crate::script_hooks::replace_native(name, "GetItemInSlot", get_item_in_slot) {
        Some(original) => {
            ORIGINAL.store(original, Relaxed);
            cvr_host::log!("[held] {name}.GetItemInSlot replaced (from Rust)\n");
        }
        None => cvr_host::log!("[held] {name}.GetItemInSlot could not be replaced (from Rust)\n"),
    }
}
fn find_member(class: &'static Class, name: &str) -> Option<&'static BaseFunction> {
    let short = red4ext_abi::cname::CName::hashed(name);
    let mut c = Some(class);
    while let Some(k) = c {
        for &f in k.funcs() {
            // SAFETY: the class's registered functions.
            if let Some(f) = unsafe { f.as_ref() } {
                if f.short_name == short {
                    return Some(f);
                }
            }
        }
        c = k.parent();
    }
    None
}
fn install_events() {
    use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_READWRITE};
    let Some(cls) = crate::script_call::class_any("AttachmentSlotsScriptListener") else {
        cvr_host::log!("[held] no AttachmentSlotsScriptListener class; events not taken (from Rust)\n");
        return;
    };
    let instance = cls.create_instance();
    if instance.is_null() {
        cvr_host::log!("[held] AttachmentSlotsScriptListener could not be made; events not taken (from Rust)\n");
        return;
    }
    // the vtable and its entries are taken only inside the game's image: the table ends where its entries stop
    // pointing there (data follows it); the one instance made to read it stays (its destructor is not ours to run)
    let base = cvr_engine::code::image_base();
    let end = base + cvr_engine::game_build::identity().size_of_image as usize;
    let inside = |p: usize| p >= base && p < end;
    let Some(vtable) = cvr_engine::code::peek::<usize>(instance as usize).filter(|&v| inside(v)) else {
        cvr_host::log!("[held] the listener's vtable is not in the game's image; events not taken (from Rust)\n");
        return;
    };
    let vtable = vtable as *mut usize;
    const WRAPPERS: [EventFn; 16] = [
        event::<0>, event::<1>, event::<2>, event::<3>, event::<4>, event::<5>, event::<6>, event::<7>,
        event::<8>, event::<9>, event::<10>, event::<11>, event::<12>, event::<13>, event::<14>, event::<15>,
    ];
    let mut n = 0;
    for i in 0..48 {
        let Some(target) = cvr_engine::code::peek::<usize>(vtable as usize + i * 8).filter(|&t| inside(t)) else { break };
        if cvr_engine::code::peek::<[u8; 28]>(target) != Some(EVENT_THUNK_251)
            && cvr_engine::code::peek::<[u8; 29]>(target) != Some(EVENT_THUNK_25)
        {
            continue;
        }
        if n == WRAPPERS.len() {
            cvr_host::log!("[held] more event methods than wrappers; the rest left as they are (from Rust)\n");
            break;
        }
        EVENT_ORIGINAL[n].store(target, Relaxed);
        let entry = unsafe { vtable.add(i) };
        let mut old = 0u32;
        // SAFETY: one vtable entry, its page made writable for the store and restored.
        unsafe {
            if VirtualProtect(entry.cast(), 8, PAGE_READWRITE, &mut old) == 0 {
                cvr_host::log!("[held] the listener's vtable could not be written (from Rust)\n");
                return;
            }
            core::ptr::write_volatile(entry, WRAPPERS[n] as usize);
            VirtualProtect(entry.cast(), 8, old, &mut old);
        }
        n += 1;
    }
    cvr_host::log!("[held] AttachmentSlotsScriptListener: {n} event methods taken (from Rust)\n");
}
