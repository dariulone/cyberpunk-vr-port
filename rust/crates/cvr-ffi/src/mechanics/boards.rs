//! The blackboards the Stereo mod's modules read (GetAllBlackboardDefs, Game.GetBlackboardSystem()): a definition's
//! field ids, the system's and an entity's boards, and the UIInteractions hub (FromVariant's InteractionChoiceHubData).
use crate::script_call::{call_global_handle, call_handle, method, method_owned, property_of_kind, Value};
use core::ffi::c_void;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use red4ext_abi::rtti::{Class, IType, RttiKind};
use std::sync::Mutex;

/// GetAllBlackboardDefs().
pub(super) fn defs() -> Result<Handle, String> {
    // SAFETY: a global script function without parameters, on the main thread.
    unsafe { call_global_handle(core::ptr::null_mut(), "GetAllBlackboardDefs", &[]) }
        .filter(|h| !h.is_null())
        .ok_or_else(|| "GetAllBlackboardDefs failed".into())
}

/// `defs.<name>`: a blackboard definition, held by the definitions.
pub(super) fn definition<'a>(defs: &'a Handle, name: &str) -> Result<&'a Handle, String> {
    // SAFETY: the definitions' handle property, alive while they are.
    let def = unsafe { property_of_kind(defs.instance, name, RttiKind::Handle as u8).map(|p| &*(p as *const Handle)) };
    def.filter(|h| !h.is_null()).ok_or_else(|| format!("no {name} definition"))
}

/// `def.<name>`: a field's id (a BlackboardID_* value), in place in the definition.
pub(super) fn field(def: &Handle, name: &str) -> Result<*mut c_void, String> {
    // SAFETY: the definition's struct property.
    unsafe { property_of_kind(def.instance, name, RttiKind::Class as u8) }.ok_or_else(|| format!("no {name} field"))
}

/// Game.GetBlackboardSystem():Get(def): null without the system or the board.
pub(super) fn system_board(def: &Handle) -> Result<Handle, String> {
    let system_held = super::game_system("GetBlackboardSystem");
    let system = system_held.instance;
    if system.is_null() {
        return Ok(Handle::null());
    }
    // SAFETY: the blackboard system; the definition held by the caller.
    unsafe { call_handle(system, "Get", &[Value::Handle(def)]) }.ok_or_else(|| "the blackboard system's Get failed".into())
}

/// Game.GetBlackboardSystem():GetLocalInstanced(entity, def): null without the system or the board.
pub(super) fn local_board(entity: u64, def: &Handle) -> Result<Handle, String> {
    let system_held = super::game_system("GetBlackboardSystem");
    let system = system_held.instance;
    if system.is_null() {
        return Ok(Handle::null());
    }
    // SAFETY: as above; the EntityID by value.
    unsafe { call_handle(system, "GetLocalInstanced", &[Value::U64(entity), Value::Handle(def)]) }
        .ok_or_else(|| "GetLocalInstanced failed".into())
}

/// The definitions' fields found once for the process: GetAllBlackboardDefs' object held strongly (so the definitions
/// in it, and the BlackboardID_* structs in those, stay where they are), the definitions cloned out of it and the field
/// ids as their addresses. The per-frame readers (reach's blocked_now, the swimming and ladder bridges, force_fpp's
/// scene tier and phone) each did GetAllBlackboardDefs (a global lookup and a VM call) plus a definition and one to
/// three field lookups by name every frame: about 3 VM calls and 8-11 RTTI lookups a frame that answer the same every
/// time. no_anims keeps the PlayerStateMachine definition and its ids the same way, for the whole process, since 0.2.5.
/// Only successes are kept: a failing step returns the same error as the uncached path and is tried again next call.
struct Fields {
    defs: Handle,
    definitions: Vec<(&'static str, Handle)>,
    ids: Vec<(&'static str, &'static str, usize)>,
}
// SAFETY: made, read and dropped on the game's main thread, where the mechanics tick.
unsafe impl Send for Fields {}
static FIELDS: Mutex<Option<Fields>> = Mutex::new(None);

/// `defs.<name>` from the process cache (a clone, held by the caller for the calls after it).
pub(super) fn cached_definition(name: &'static str) -> Result<Handle, String> {
    {
        let g = FIELDS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(f) = g.as_ref() {
            if let Some((_, d)) = f.definitions.iter().find(|(n, _)| *n == name) {
                return Ok(d.clone());
            }
        }
    }
    // GetAllBlackboardDefs outside the lock (a hook on the call must not find the cache taken)
    let held = FIELDS.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|f| f.defs.clone());
    let all = match held {
        Some(all) => all,
        None => defs()?,
    };
    let mut g = FIELDS.lock().unwrap_or_else(|p| p.into_inner());
    let f = g.get_or_insert_with(|| Fields {
        defs: all,
        definitions: Vec::new(),
        ids: Vec::new(),
    });
    let def = definition(&f.defs, name)?.clone();
    f.definitions.push((name, def.clone()));
    Ok(def)
}

/// `defs.<def>.<field>`'s id from the process cache: in place in the cached definition, which the cache holds.
pub(super) fn cached_field(def: &'static str, name: &'static str) -> Result<*mut c_void, String> {
    {
        let g = FIELDS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(f) = g.as_ref() {
            if let Some(&(_, _, id)) = f.ids.iter().find(|(d, n, _)| *d == def && *n == name) {
                return Ok(id as *mut c_void);
            }
        }
    }
    let d = cached_definition(def)?;
    let id = field(&d, name)?;
    if let Some(f) = FIELDS.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        f.ids.push((def, name, id as usize));
    }
    Ok(id)
}

/// The player's boards, kept while the player is the same instance: its PlayerStateMachine board
/// (GetPlayerStateMachineBlackboard) and the system's UI_ComDevice board. Keyed on the player's instance and checked
/// through a weak reference to it, so a new player at a freed player's address is a new key -- never on its EntityID,
/// which is the same in every save, so a load would keep reading the last session's boards. A null board is not kept
/// (the next call asks again), and a null or different player drops both.
struct Boards {
    player: WeakHandle,
    psm: Handle,
    com_device: Handle,
    ui_system: Handle,
    ui_interactions: Handle,
}
// SAFETY: as Fields.
unsafe impl Send for Boards {}
static BOARDS: Mutex<Option<Boards>> = Mutex::new(None);
/// PlayerPuppet.OnDetach: drop cached session blackboards before the old world tears down.
pub(in crate::mechanics) fn detach() {
    super::vrik::clear_remote_vehicle_control();
    let old = BOARDS.lock().unwrap_or_else(|p| p.into_inner()).take();
    drop(old);
}

/// The cached boards when `player` is the one they were read for; else the cache emptied and keyed on `player` (or
/// dropped, for a null one).
///
/// The replaced boards are dropped after the lock is released: their last release (and the old player's weak
/// reference's) may run engine destructors, which must not run with the cache taken.
fn boards_for<T>(player: &Handle, read: impl FnOnce(&mut Boards) -> T) -> Option<T> {
    let old;
    let out = {
        let mut g = BOARDS.lock().unwrap_or_else(|p| p.into_inner());
        if player.is_null() {
            old = g.take();
            None
        } else {
            let same = g.as_ref().is_some_and(|b| b.player.alive_instance() == player.instance);
            old = if same {
                None
            } else {
                g.replace(Boards {
                    player: WeakHandle::from_handle(player),
                    psm: Handle::null(),
                    com_device: Handle::null(),
                    ui_system: Handle::null(),
                    ui_interactions: Handle::null(),
                })
            };
            g.as_mut().map(read)
        }
    };
    drop(old);
    out
}

/// player:GetPlayerStateMachineBlackboard(), read once per player instance; Err as the call's failure, null (not kept)
/// when the player has none yet. A null player empties the cache and returns null.
pub(super) fn psm_board(player: &Handle) -> Result<Handle, String> {
    if let Some(board) = boards_for(player, |b| b.psm.clone()).filter(|b| !b.is_null()) {
        return Ok(board);
    }
    if player.is_null() {
        return Ok(Handle::null());
    }
    // SAFETY: the caller's player, held.
    let board = unsafe { call_handle(player.instance, "GetPlayerStateMachineBlackboard", &[]) }.ok_or("GetPlayerStateMachineBlackboard failed")?;
    if !board.is_null() {
        boards_for(player, |b| b.psm = board.clone());
    }
    Ok(board)
}

/// Game.GetBlackboardSystem():Get(defs.UI_ComDevice), read once per player instance (the system's boards live as long
/// as the session); null (not kept) without the system or the board. A null player empties the cache and reads it
/// uncached, as before.
///
/// The miss path asks GetAllBlackboardDefs for the definition afresh rather than taking the process cache's: nothing
/// shows that the definitions object is the same one after a load or a return to the main menu, and if Get keys on the
/// definition instance, an old session's definition would fetch (or make) a board the game never writes, then kept for
/// the whole player instance (ContactsActive false all session, the phone no longer a UI popup). Every other
/// system_board caller passes a fresh definition too. The miss runs once per player instance, so the process cache
/// saved nothing here; the ContactsActive field id stays cached, as no_anims keeps its PlayerStateMachine ids.
pub(super) fn com_device_board(player: &Handle) -> Result<Handle, String> {
    if player.is_null() {
        boards_for(player, |_| ());
        let defs = defs()?;
        return system_board(definition(&defs, "UI_ComDevice")?);
    }
    if let Some(board) = boards_for(player, |b| b.com_device.clone()).filter(|b| !b.is_null()) {
        return Ok(board);
    }
    let defs = defs()?;
    let board = system_board(definition(&defs, "UI_ComDevice")?)?;
    if !board.is_null() {
        boards_for(player, |b| b.com_device = board.clone());
    }
    Ok(board)
}

/// Game.GetBlackboardSystem():Get(defs.<name>) for UI_System or UIInteractions, kept per player instance as
/// com_device_board keeps UI_ComDevice (the definition asked afresh on a miss, for the same reason).
fn system_board_cached(player: &Handle, name: &'static str, slot: fn(&mut Boards) -> &mut Handle) -> Result<Handle, String> {
    if player.is_null() {
        boards_for(player, |_| ());
        let defs = defs()?;
        return system_board(definition(&defs, name)?);
    }
    if let Some(board) = boards_for(player, |b| slot(b).clone()).filter(|b| !b.is_null()) {
        return Ok(board);
    }
    let defs = defs()?;
    let board = system_board(definition(&defs, name)?)?;
    if !board.is_null() {
        boards_for(player, |b| *slot(b) = board.clone());
    }
    Ok(board)
}

/// UI_System.IsInMenu from the player's cached board and the cached field id: None when the board is not there.
pub(super) fn in_menu_cached(player: &Handle) -> Result<Option<bool>, String> {
    let board = system_board_cached(player, "UI_System", |b| &mut b.ui_system)?;
    if board.is_null() {
        return Ok(None);
    }
    get::<bool>(&board, "GetBool", cached_field("UI_System", "IsInMenu")?).map(Some)
}

/// The UIInteractions board's InteractionChoiceHub (FromVariant(ui:GetVariant(...))), from the player's cached board
/// and the cached field id: Err(()) without the board, else its choices (None: no hub in it).
pub(super) fn hub_choices_cached(player: &Handle) -> Result<Result<Option<u32>, ()>, String> {
    let board = system_board_cached(player, "UIInteractions", |b| &mut b.ui_interactions)?;
    if board.is_null() {
        return Ok(Err(()));
    }
    let hub = cached_field("UIInteractions", "InteractionChoiceHub")?;
    // SAFETY: the board, held; the Variant result owned until it is read.
    let variant = unsafe { method_owned(board.instance, "GetVariant", &[Value::Ptr(hub)]) }.ok_or("GetVariant failed")?;
    // SAFETY: the Variant just returned.
    Ok(Ok(unsafe { variant_choices(variant.as_ptr()) }))
}

/// `board:Get<kind>(id)` for a plain result (GetBool, GetInt, GetFloat, GetEntityID).
pub(super) fn get<R: crate::script_call::Ret>(board: &Handle, getter: &str, id: *mut c_void) -> Result<R, String> {
    // SAFETY: the caller's board, held; the id in place in its definition.
    unsafe { method::<R>(board.instance, getter, &[Value::Ptr(id)]) }.ok_or_else(|| format!("{getter} failed"))
}

/// `board:SetInt(id, value, force)` on a live blackboard.
pub(super) fn set_int(board: &Handle, id: *mut c_void, value: i32, force: bool) -> Result<(), String> {
    // SAFETY: the caller's board, held; the id in place in its definition.
    unsafe { method::<()>(board.instance, "SetInt", &[Value::Ptr(id), Value::Int32(value), Value::Bool(force)]) }
        .ok_or_else(|| "SetInt failed".into())
}

/// UI_System.IsInMenu, as the modules read it: None when the board is not there.
pub(super) fn in_menu(defs: &Handle) -> Result<Option<bool>, String> {
    let ui = definition(defs, "UI_System")?;
    let board = system_board(ui)?;
    if board.is_null() {
        return Ok(None);
    }
    get::<bool>(&board, "GetBool", field(ui, "IsInMenu")?).map(Some)
}

/// Variant: its type (the low bit: the value is inline) and the value, inline or allocated.
const VARIANT_INLINE: usize = 1;

/// The number of choices in a Variant holding an InteractionChoiceHubData (FromVariant's `hub.choices`); None when it
/// holds nothing or a value without choices.
///
/// # Safety
/// `variant` is a live Variant.
unsafe fn variant_choices(variant: *const u8) -> Option<u32> {
    // SAFETY: the caller's Variant: its type word, then the value inline or behind a pointer.
    unsafe {
        let word = *(variant as *const usize);
        let ty = ((word & !VARIANT_INLINE) as *const IType).as_ref()?;
        let data = if word & VARIANT_INLINE != 0 { variant.add(8) as *mut c_void } else { *(variant.add(8) as *const *mut c_void) };
        if data.is_null() || ty.kind() != RttiKind::Class as u8 {
            return None;
        }
        let class = &*(ty as *const IType as *const Class);
        let choices = class.property(CName::hashed("choices"))?;
        if choices.ty.as_ref()?.kind() != RttiKind::Array as u8 {
            return None;
        }
        // DynArray: entries, capacity, size.
        Some(*(choices.value_ptr::<u8>(data).add(0x0C) as *const u32))
    }
}

/// `board:GetVariant(id)`'s value read by `read` (the struct's data and class) when the variant holds a struct; None
/// when it holds nothing.
pub(super) fn variant_struct<T>(board: &Handle, id: *mut c_void, read: impl FnOnce(*mut c_void, &Class) -> Option<T>) -> Result<Option<T>, String> {
    // SAFETY: the board, held; the Variant result owned until it is read.
    let variant = unsafe { method_owned(board.instance, "GetVariant", &[Value::Ptr(id)]) }.ok_or("GetVariant failed")?;
    // SAFETY: the Variant just returned: its type word, then the value inline or behind a pointer.
    unsafe {
        let v = variant.as_ptr();
        let word = *(v as *const usize);
        let Some(ty) = ((word & !VARIANT_INLINE) as *const IType).as_ref() else { return Ok(None) };
        let data = if word & VARIANT_INLINE != 0 { v.add(8) as *mut c_void } else { *(v.add(8) as *const *mut c_void) };
        if data.is_null() || ty.kind() != RttiKind::Class as u8 {
            return Ok(None);
        }
        Ok(read(data, &*(ty as *const IType as *const Class)))
    }
}
