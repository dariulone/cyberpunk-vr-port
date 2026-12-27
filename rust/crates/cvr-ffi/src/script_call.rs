//! Calling the game's script functions from Rust as a CET mod's Lua called them (`obj:Method(...)`): the member function
//! found by its short name on the object's class (the parents' included), its parameters filled from typed values in
//! order, the call made as CET makes it (RTTIHelper::ExecuteFunction: bytecode, InternalExecute) under SEH, the result
//! -- when the function has one -- read as the type asked for.
use core::cell::RefCell;
use core::ffi::c_void;
use cvr_host::fast::{fast_map, FastMap};
use red4ext_abi::cname::CName;
use red4ext_abi::function::{property_flags, BaseFunction};
use red4ext_abi::handle::Handle;
use red4ext_abi::rtti::{object_class, RttiSystem};
use red4ext_abi::stack::StackType;

/// One argument, as the script function's parameter takes it.
#[derive(Clone, Copy, Debug)]
pub enum Value {
    Bool(bool),
    Int32(i32),
    Float(f32),
    /// An 8-byte value: a CName, a TweakDBID, an EntityID.
    U64(u64),
    /// A handle (`ref<T>`), read by the parameter's type from where it lives.
    Handle(*const Handle),
    /// Any other value in place (a struct such as a BlackboardID_Bool, the game instance).
    Ptr(*const c_void),
    /// A value handed by reference to a `script_ref<T>` parameter (`const menuID: script_ref<String>`): the call wraps
    /// it as RED4ext's ScriptRef -- 0x10 bytes, the inner type, the pointer to the value, a CName -- which is what the
    /// engine reads there.
    Ref(*const c_void),
    /// An `out` parameter's storage (a TraceResult, a Transform): the function writes its value there, as CET hands an
    /// out parameter a placeholder and reads it back after the call.
    Out(*mut c_void),
}
impl Value {
    /// Where the parameter reads the value: in place for a pointer, else from `slot`, which takes a scalar's bytes (the
    /// parameter's type reads its own width from the start).
    fn place(self, slot: &mut u64) -> *mut c_void {
        *slot = match self {
            Value::Bool(b) => b as u64,
            Value::Int32(i) => i as u32 as u64,
            Value::Float(f) => f.to_bits() as u64,
            Value::U64(v) => v,
            Value::Handle(h) => return h as *mut c_void,
            Value::Ptr(p) | Value::Ref(p) => return p as *mut c_void,
            Value::Out(p) => return p,
        };
        slot as *mut u64 as *mut c_void
    }
}

/// Cached immutable metadata of a registered RTTI `IType` descriptor, avoiding repeated virtual calls and
/// `CNamePool::Get` lookups on hot GameThread script calls.
#[derive(Clone, Copy)]
pub(crate) struct TypeInfo {
    pub(crate) kind: u8,
    pub(crate) size: u32,
    pub(crate) name: CName,
}

#[inline]
pub(crate) fn type_info(t: &red4ext_abi::rtti::IType) -> TypeInfo {
    thread_local! {
        static CACHE: RefCell<FastMap<usize, TypeInfo>> = const { RefCell::new(fast_map()) };
    }
    let key = t as *const red4ext_abi::rtti::IType as usize;
    if let Some(info) = CACHE.with(|c| c.borrow().get(&key).copied()) {
        return info;
    }
    let info = TypeInfo { kind: t.kind(), size: t.size(), name: t.name() };
    CACHE.with(|c| {
        c.borrow_mut().insert(key, info);
    });
    info
}

/// The type a `script_ref<T>` parameter refers to (by its name "script_ref:T"), fast-gated by `RttiKind` and cached.
pub(crate) fn script_ref_inner(t: &red4ext_abi::rtti::IType) -> Option<*const red4ext_abi::rtti::IType> {
    if type_info(t).kind != red4ext_abi::rtti::RttiKind::ScriptReference as u8 {
        return None;
    }
    thread_local! {
        static CACHE: RefCell<FastMap<usize, usize>> = const { RefCell::new(fast_map()) };
    }
    let key = t as *const red4ext_abi::rtti::IType as usize;
    if let Some(hit) = CACHE.with(|c| c.borrow().get(&key).copied()) {
        return (hit != 0).then_some(hit as *const red4ext_abi::rtti::IType);
    }
    let name = type_info(t).name;
    let inner = name.text().strip_prefix("script_ref:")?;
    let found = RttiSystem::get()?.get_type(CName::hashed(inner)).map(|t| t as *const red4ext_abi::rtti::IType);
    if rtti_complete() {
        CACHE.with(|c| {
            c.borrow_mut().insert(key, found.map_or(0, |p| p as usize));
        });
    }
    found
}
/// Where a parameter reads a value: `Value::place`, except for a `script_ref<T>` parameter, which the engine reads as a
/// ScriptRef (the value's pointer at +0x18): a value by reference, a handle or a scalar is wrapped as one (kept in
/// `refs` until the call is over); a value in place goes as it is only when it is a ScriptRef already (the menus' and
/// the hooks' own), else the call is refused (None) -- a String in place there crashed the engine in
/// ComputerInkGameController.GoToMenu (a computer's Messages tab touched).
fn bind(value: Value, ty: *mut red4ext_abi::rtti::IType, slot: &mut u64, refs: &mut Vec<Box<[usize; 5]>>) -> Option<*mut c_void> {
    use red4ext_abi::rtti::RttiKind;
    // SAFETY: the parameter's own type (types live as long as the game).
    let Some(t) = (unsafe { ty.as_ref() }).filter(|t| type_info(t).kind == RttiKind::ScriptReference as u8) else {
        return Some(value.place(slot));
    };
    let Some(inner) = script_ref_inner(t) else { return Some(value.place(slot)) };
    let at = match value {
        Value::Ptr(p) => {
            // a ScriptRef already: its inner type at +0x10 (a guarded read: a value in place may be smaller)
            return (!p.is_null() && cvr_engine::code::read::<usize>(p as usize + 0x10) == Some(inner as usize)).then_some(p as *mut c_void);
        }
        Value::Out(p) => return Some(p),
        other => other.place(slot),
    };
    refs.push(Box::new([0, 0, inner as usize, at as usize, 0]));
    refs.last().map(|r| r.as_ptr() as *mut c_void)
}

/// ScriptGameInstance: the game instance as scripts pass it (`unk8` 1, `unk10` 0, as its constructor sets them).
#[repr(C)]
pub struct GameInstance {
    instance: *mut c_void,
    unk8: i8,
    unk10: i64,
}
/// The running game's instance, for the functions that take a GameInstance.
pub fn game_instance() -> GameInstance {
    GameInstance { instance: red4ext_abi::engine::game_instance(), unk8: 1, unk10: 0 }
}

/// How a call's values fill its function's parameters.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mapping {
    /// Every parameter in order, the values first, an optional tail left out (a Rust call that passes its own out
    /// storage and game instance).
    Explicit,
    /// As CET maps a Lua call's arguments (RTTIHelper::ExecuteFunction): out parameters and the game instance are not
    /// given -- an out parameter gets a default value of its type, read back after the call (CET's extra returns),
    /// the game instance is filled in -- and the values fill the other parameters in order, an optional tail left out.
    Cet,
}
type Params = [*mut red4ext_abi::function::Property];
fn param(p: *mut red4ext_abi::function::Property) -> Option<&'static red4ext_abi::function::Property> {
    // SAFETY: a function's parameter properties are registered properties or null.
    unsafe { p.as_ref() }
}
fn is_optional(p: &red4ext_abi::function::Property) -> bool {
    p.flags & property_flags::IS_OPTIONAL != 0
}
fn is_out(p: &red4ext_abi::function::Property) -> bool {
    p.flags & property_flags::IS_OUT != 0
}
fn is_game_instance(p: &red4ext_abi::function::Property) -> bool {
    // SAFETY: the property's own type.
    unsafe { p.ty.as_ref() }.is_some_and(|t| type_info(t).name == CName::hashed("ScriptGameInstance"))
}
/// The parameters the values fill under `mapping`, in order: every one (null entries aside) for Explicit, those a CET
/// call gives values to (neither out nor the game instance) for Cet. An iterator, not a list: every script call asked
/// this two to four times (values_fit, mapping_of, execute_outs) and each time collected a Vec on the heap -- with
/// the unread result's storage and the call's own buffers, 2-5 allocations a call over the few hundred calls the
/// mechanics make a frame (20-80 us a frame by the review's reading of the code, not measured). Lazy, it also stops
/// at the last value: the parameters past them are not asked their type's name (a virtual call each).
fn filled_params(params: &Params, mapping: Mapping) -> impl Iterator<Item = &'static red4ext_abi::function::Property> + '_ {
    params.iter().filter_map(|&p| param(p)).filter(move |p| mapping == Mapping::Explicit || (!is_out(p) && !is_game_instance(p)))
}
fn mapping_of(params: &Params, count: usize) -> Option<Mapping> {
    if params.len() >= count && params[count..].iter().all(|&p| param(p).is_some_and(is_optional)) {
        return Some(Mapping::Explicit);
    }
    // CET's: fewer given parameters than parameters (an out or the game instance among them), at least `count` of
    // them, and the given ones past the values all optional -- counted in one pass, without collecting them (a
    // required one past the values is no CET mapping whatever follows, so the walk stops there)
    let mut given = 0usize;
    for p in filled_params(params, Mapping::Cet) {
        if given >= count && !is_optional(p) {
            return None;
        }
        given += 1;
    }
    (given < params.len() && given >= count).then_some(Mapping::Cet)
}
/// Whether the parameters the values fill under `mapping` lead with the named types.
fn leading_types(params: &Params, mapping: Mapping, types: &[&str]) -> bool {
    let mut filled = filled_params(params, mapping);
    // SAFETY: the parameters' own types.
    types.iter().all(|t| filled.next().is_some_and(|p| unsafe { p.ty.as_ref() }.is_some_and(|ty| type_named(ty.name(), t))))
}
/// Whether the type named `actual` is the one written `wanted`: the same name, or a handle of the same class by its
/// other name -- "whandle:GameObject" (the scripts' name) for the RTTI's "whandle:gameObject" (the native one): the
/// RTTI names a handle by the native class, and VendorDataManager.Initialize(wref<GameObject>, EntityID) asked for by
/// the script name was never found (the trade page's vendor not set: no stock, every price 0).
fn type_named(actual: CName, wanted: &str) -> bool {
    if actual == CName::hashed(wanted) {
        return true;
    }
    let Some((head, class)) = wanted.split_once(':') else { return false };
    if head != "handle" && head != "whandle" {
        return false;
    }
    let Some(rtti) = RttiSystem::get() else { return false };
    let c = CName::hashed(class);
    let Some(found) = rtti.get_class(c).or_else(|| rtti.get_class_by_script_name(c)) else { return false };
    let native = found.class_name();
    [native, rtti.native_to_script_name(native)]
        .iter()
        .any(|n| n.0 != 0 && actual == CName::hashed(&format!("{head}:{}", n.text())))
}

/// `object`'s class's function `name` (its parents' included, the class's own first) that takes `count` values -- its
/// parameters past them optional, or (when no function takes them so) as CET maps them, its out parameters and game
/// instance filled in -- and, with `types`, whose leading parameters' types are named so: the overload a script call
/// with those arguments resolves to (SetSize(Vector2) or SetSize(Float, Float); SetTintColor(HDRColor) or
/// SetTintColor(Color)).
///
/// # Safety
/// `object` is a live scriptable object.
unsafe fn find_overload(object: *mut c_void, name: &str, count: usize, types: Option<&[&str]>) -> Option<&'static BaseFunction> {
    // WHAT A CALL RESOLVES TO IS KEPT once the registry is complete: (the object's class, the name's hash, the value
    // count, the leading types' hash or 0) -> the function or 0 for none. Thread-local FastMap avoids RwLock + SipHash
    // on GameThread steady state while keeping RESOLVED shared across threads.
    type Resolved = std::collections::HashMap<(usize, u64, usize, u64), usize>;
    static RESOLVED: std::sync::LazyLock<std::sync::RwLock<Resolved>> = std::sync::LazyLock::new(Default::default);
    thread_local! {
        static TLS_OVERLOAD: RefCell<FastMap<(usize, u64, usize, u64), usize>> = const { RefCell::new(fast_map()) };
    }
    // SAFETY: the caller's live object.
    let first = unsafe { object_class(object) }?;
    let types_key = types.map_or(0, |t| t.iter().fold(FNV_OFFSET, |h, ty| fnv_extend(fnv_extend(h, ty), ";")) | 1);
    let key = (first as *const red4ext_abi::rtti::Class as usize, CName::hashed(name).0, count, types_key);
    if let Some(f) = TLS_OVERLOAD.with(|c| c.borrow().get(&key).copied()) {
        // SAFETY: a registered function, alive for the process (0: none).
        return unsafe { (f as *const BaseFunction).as_ref() };
    }
    if let Some(&f) = RESOLVED.read().unwrap_or_else(|p| p.into_inner()).get(&key) {
        TLS_OVERLOAD.with(|c| {
            c.borrow_mut().insert(key, f);
        });
        // SAFETY: a registered function, alive for the process (0: none).
        return unsafe { (f as *const BaseFunction).as_ref() };
    }
    // SAFETY: the caller's.
    let found = unsafe { walk_overloads(object, name, count, types) };
    if let (None, Some(types)) = (found, types) {
        // a typed call whose name and count the class has, but no overload's leading types: a type written wrong
        // SAFETY: as above.
        if let Some(other) = unsafe { walk_overloads(object, name, count, None) } {
            let params: Vec<String> = other
                .params
                .as_slice()
                .iter()
                // SAFETY: the function's own parameters and their types.
                .filter_map(|&p| param(p).and_then(|p| unsafe { p.ty.as_ref() }).map(|t| t.name().text().to_string()))
                .collect();
            let class = first.class_name().text().to_string();
            crate::audit::once(crate::audit::key(&[0x5459_50, CName::hashed(&class).0, CName::hashed(name).0, types_key]), || {
                format!(
                    "typed call {class}.{name}({}): no overload takes these types; one takes ({}) (from {})",
                    types.join(", "),
                    params.join(", "),
                    crate::audit::callers()
                )
            });
        }
    }
    if rtti_complete() {
        let ptr = found.map_or(0, |f| f as *const BaseFunction as usize);
        RESOLVED.write().unwrap_or_else(|p| p.into_inner()).insert(key, ptr);
        TLS_OVERLOAD.with(|c| {
            c.borrow_mut().insert(key, ptr);
        });
    }
    found
}
/// find_overload's walk of the class chain: the Explicit mapping first over the whole chain, then CET's.
///
/// # Safety
/// `object` is a live scriptable object.
unsafe fn walk_overloads(object: *mut c_void, name: &str, count: usize, types: Option<&[&str]>) -> Option<&'static BaseFunction> {
    let short = CName::hashed(name);
    for wanted in [Mapping::Explicit, Mapping::Cet] {
        // SAFETY: the caller's live object.
        let mut class = unsafe { object_class(object) };
        while let Some(c) = class {
            for &f in c.static_funcs().iter().chain(c.funcs().iter()) {
                // SAFETY: the class's function pointers are registered functions or null.
                let Some(f) = (unsafe { f.as_ref() }) else { continue };
                if f.short_name != short {
                    continue;
                }
                let params = f.params.as_slice();
                if mapping_of(params, count) == Some(wanted) && types.is_none_or(|types| leading_types(params, wanted, types)) {
                    return Some(f);
                }
            }
            class = c.parent();
        }
    }
    None
}
/// `object`'s function `name` for `count` values whose leading parameters have the named types (an overload).
///
/// # Safety
/// `object` is a live scriptable.
pub unsafe fn find_function_typed(object: *mut c_void, name: &str, count: usize, types: &[&str]) -> Option<&'static BaseFunction> {
    // SAFETY: the caller's.
    unsafe { find_overload(object, name, count, Some(types)) }
}
/// `object`'s function `name` for a call with `count` values.
///
/// # Safety
/// As [`find_overload`].
unsafe fn find(object: *mut c_void, name: &str, count: usize) -> Option<&'static BaseFunction> {
    // SAFETY: the caller's.
    unsafe { find_overload(object, name, count, None) }
}

/// CET's call of a static from an instance (src/Lua/cet/reverse/RTTIHelper.cpp: with no member of the name, the other
/// scope): `object:name(values...)` as `Class.name(object, values...)` -- a static of the object's class chain, native
/// or scripted (a global function "Class::name;..."; by the class's script name, then its native one), taking the
/// object first.
pub(crate) unsafe fn static_for(object: *mut c_void, name: &str, count: usize) -> Option<&'static BaseFunction> {
    // (class, name, count) found to have none: not looked for again (a scripted static's lookup walks every global
    // function, and a mechanic may ask for a missing method every frame)
    static MISSES: std::sync::Mutex<Option<std::collections::HashSet<(usize, u64, usize)>>> = std::sync::Mutex::new(None);
    let rtti = RttiSystem::get()?;
    // SAFETY: the caller's live object.
    let first = unsafe { object_class(object) }?;
    let key = (first as *const red4ext_abi::rtti::Class as usize, CName::hashed(name).0, count);
    if MISSES.lock().unwrap_or_else(|p| p.into_inner()).as_ref().is_some_and(|m| m.contains(&key)) {
        return None;
    }
    let found = (|| {
    let mut class = Some(first);
    while let Some(c) = class {
        let native = c.class_name();
        let script = rtti.native_to_script_name(native);
        for n in [script, native] {
            if n.0 == 0 {
                continue;
            }
            // every overload of the name, not the first: the one taking the object first (GetAmmoType(wref<WeaponObject>)
            // beside GetAmmoType(ItemID))
            let list = if by_kind() { static_overloads(&n.text(), name) } else { static_function(&n.text(), name).into_iter().collect() };
            for f in list {
                if f.flags & red4ext_abi::function::function_flags::IS_STATIC == 0 && !f.full_name.text().contains("::") {
                    continue;
                }
                let params = f.params.as_slice();
                // SAFETY: the function's own parameters and their types.
                let first_is_object = params.first().and_then(|p| unsafe { p.as_ref() }).and_then(|p| unsafe { p.ty.as_ref() }).is_some_and(|ty| {
                    let k = ty.kind();
                    k == red4ext_abi::rtti::RttiKind::Handle as u8 || k == red4ext_abi::rtti::RttiKind::WeakHandle as u8
                });
                if first_is_object && mapping_of(params, count + 1).is_some() {
                    return Some(f);
                }
            }
        }
        class = c.parent();
    }
    None
    })();
    if found.is_none() {
        MISSES.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(Default::default).insert(key);
    }
    found
}
/// What `object:name(...)` runs: its member, else the static taking it first (static_for).
#[derive(Clone, Copy)]
enum Target {
    Member(&'static BaseFunction),
    Static(&'static BaseFunction),
}
unsafe fn resolve(object: *mut c_void, name: &str, count: usize) -> Option<Target> {
    // SAFETY: the caller's live object.
    let found = unsafe { find(object, name, count).map(Target::Member).or_else(|| static_for(object, name, count).map(Target::Static)) };
    if found.is_none() {
        // SAFETY: as above.
        unsafe { audit_missing(object, name, count) };
    }
    found
}
/// As `resolve`, for `values`: a member they do not fit by kind gives way to another overload of the name they fit
/// (CET picks the overload whose parameters the arguments fit; the first by name is the script bundle's order).
///
/// # Safety
/// `object` is a live scriptable object.
unsafe fn resolve_for(object: *mut c_void, name: &str, values: &[Value]) -> Option<Target> {
    thread_local! {
        static TLS_RESOLVE_FOR: RefCell<FastMap<(usize, u64, u64), Option<Target>>> = const { RefCell::new(fast_map()) };
    }
    // SAFETY: the caller's live object.
    let first = unsafe { object_class(object) }?;
    let short = CName::hashed(name);
    let kinds = kinds_of(values);
    let tls_key = (first as *const red4ext_abi::rtti::Class as usize, short.0, kinds);
    if let Some(hit) = TLS_RESOLVE_FOR.with(|c| c.borrow().get(&tls_key).copied()) {
        return hit;
    }
    // SAFETY: the caller's.
    let answer = (|| {
        let t = unsafe { resolve(object, name, values.len()) }?;
        let Target::Member(f) = t else { return Some(t) };
        if !by_kind() || values_fit(f, values) {
            return Some(t);
        }
        // (the object's class, the name, the values' kinds) -> the fitting overload, or 0 for none
        type Fitted = std::collections::HashMap<(usize, u64, u64), usize>;
        static FITTED: std::sync::LazyLock<std::sync::Mutex<Fitted>> = std::sync::LazyLock::new(Default::default);
        let known = FITTED.lock().unwrap_or_else(|p| p.into_inner()).get(&tls_key).copied();
        let fitted = match known {
            // SAFETY: a registered function, alive for the process (0: none).
            Some(g) => unsafe { (g as *const BaseFunction).as_ref() },
            None => {
                let mut class = Some(first);
                let mut found = None;
                'walk: while let Some(c) = class {
                    for &g in c.funcs().iter().chain(c.static_funcs().iter()) {
                        // SAFETY: the class's function pointers are registered functions or null.
                        let Some(g) = (unsafe { g.as_ref() }) else { continue };
                        if g.short_name == short && values_fit(g, values) {
                            found = Some(g);
                            break 'walk;
                        }
                    }
                    class = c.parent();
                }
                let class_name = first.class_name().text().to_string();
                if found.is_none() {
                    crate::audit::once(crate::audit::key(&[0x5346_49, CName::hashed(&class_name).0, short.0, kinds]), || {
                        format!("script call {class_name}.{name}: the values fit none of its overloads ({})", crate::audit::callers())
                    });
                } else if let Some(g) = found.filter(|_| cvr_host::log::verbose()) {
                    switched(&class_name, name, f, g, kinds);
                }
                if rtti_complete() {
                    FITTED.lock().unwrap_or_else(|p| p.into_inner()).insert(tls_key, found.map_or(0, |g| g as *const BaseFunction as usize));
                }
                found
            }
        };
        Some(fitted.map_or(t, Target::Member))
    })();
    if rtti_complete() {
        TLS_RESOLVE_FOR.with(|c| {
            c.borrow_mut().insert(tls_key, answer);
        });
    }
    answer
}
/// The values' kinds as one hash (a letter each, folded by FNV-1a): all an overload's choice by kind reads of them, the
/// count included (one letter a value).
fn kinds_of(values: &[Value]) -> u64 {
    values.iter().fold(FNV_OFFSET, |h, v| {
        let k = match v {
            Value::Bool(_) => "b",
            Value::Int32(_) => "i",
            Value::Float(_) => "f",
            Value::U64(_) => "u",
            Value::Handle(_) => "h",
            Value::Ptr(_) => "p",
            Value::Ref(_) => "r",
            Value::Out(_) => "o",
        };
        fnv_extend(h, k)
    })
}
/// A call that found no function to run, said once per class, name and count (CET says so in its log; the call did
/// nothing either way).
///
/// # Safety
/// `object` is a live scriptable object or null.
unsafe fn audit_missing(object: *mut c_void, name: &str, count: usize) {
    // SAFETY: the caller's.
    let class = if object.is_null() { None } else { unsafe { object_class(object) } };
    let class_name = class.map_or_else(|| "?".to_string(), |c| c.class_name().text().to_string());
    crate::audit::once(crate::audit::key(&[0x5343, CName::hashed(&class_name).0, CName::hashed(name).0, count as u64]), || {
        format!("script call {class_name}.{name} with {count} value(s): no such function ({})", crate::audit::callers())
    });
}
/// A call whose function did not run, said once per function and reason.
fn audit_failed(f: &BaseFunction, why: &'static str) {
    crate::audit::once(crate::audit::key(&[0x5346, f.full_name.0, CName::hashed(why).0]), || {
        format!("script call {}: {why} ({})", f.full_name.text(), crate::audit::callers())
    });
}
/// A static's values: a handle on the object first (held while the call runs), then the caller's.
fn with_object(object: *mut c_void, values: &[Value]) -> (Handle, Vec<Value>) {
    // SAFETY: the caller's live object, held by a new handle.
    let h = unsafe { Handle::from_instance(object) };
    let mut v = Vec::with_capacity(values.len() + 1);
    v.push(Value::Ptr(core::ptr::null()));
    v.extend_from_slice(values);
    (h, v)
}
/// Runs the target: a member in the object, a static with the object first in no context.
unsafe fn run_target(object: *mut c_void, t: Target, values: &[Value], result: Option<*mut c_void>) -> bool {
    // SAFETY: the caller's.
    unsafe { run_target_outs(object, t, values, result, None) }
}
/// As `run_target`, the out parameters CET's mapping filled in handed back (CET's extra returns).
unsafe fn run_target_outs(object: *mut c_void, t: Target, values: &[Value], result: Option<*mut c_void>, outs: Option<&mut Vec<Owned>>) -> bool {
    match t {
        // SAFETY: the caller's.
        Target::Member(f) => unsafe { execute_outs(object, f, values, result, outs) },
        Target::Static(f) => {
            let (h, mut v) = with_object(object, values);
            v[0] = Value::Handle(&h);
            // SAFETY: a static, its values its own.
            unsafe { execute_outs(core::ptr::null_mut(), f, &v, result, outs) }
        }
    }
}

/// Executes `f` on `object` with `values` (as many as its parameters) and, when `result` is given, the function's
/// result written there (the function must have one then, and must not when it is not given). True when it ran.
///
/// # Safety
/// `object` is a live instance of the function's class; `result` has room for the function's result type.
unsafe fn execute(object: *mut c_void, f: &BaseFunction, values: &[Value], result: Option<*mut c_void>) -> bool {
    // SAFETY: the caller's.
    unsafe { execute_in(object, f, values, result) }
}
/// As `execute`, with any context (a global function's: the instance of the system it runs in, or null).
unsafe fn execute_in(context: *mut c_void, f: &BaseFunction, values: &[Value], result: Option<*mut c_void>) -> bool {
    // SAFETY: the caller's.
    unsafe { execute_outs(context, f, values, result, None) }
}
/// As `execute_in`, the out parameters CET's mapping filled in handed back in `outs`.
unsafe fn execute_outs(context: *mut c_void, f: &BaseFunction, values: &[Value], result: Option<*mut c_void>, outs: Option<&mut Vec<Owned>>) -> bool {
    let Some(rtti) = RttiSystem::get() else { return false };
    // No function runs without a context: a static or global one gets a dummy entity, as CET's ExecuteFunction gives
    // it. A native reads its own (inkMenuScenario's statics); a scripted one hands it on to every global native it
    // calls (IsValid, GetGameInstance: the engine's executor takes the calling frame's context for them, and a null one
    // there is a read through the function's missing class -- CodexUtils.GetCodexDataArray crashed so).
    let object = if context.is_null() { dummy_context(rtti) } else { context };
    if object.is_null() {
        return false;
    }
    // SAFETY: the function's own return property.
    let return_type = unsafe { f.return_type.as_ref() }.map_or(core::ptr::null_mut(), |r| r.ty);
    if return_type.is_null() && result.is_some() {
        audit_failed(f, "a result asked of a function without one");
        return false;
    }
    let params = f.params.as_slice();
    // The parameters past the values given must be optional; they are left out of the call (CET: a Nop), so the
    // function keeps its own default for them -- inkWidget.Reparent's `opt index` is "after the last child", where an
    // explicit 0 put every widget before its siblings and drew the holo rows' glass over their labels.
    let Some(mapping) = mapping_of(params, values.len()) else {
        audit_failed(f, "more values than parameters, or a required parameter left out");
        return false;
    };
    let game = game_instance();
    let mut filled: Vec<Owned> = Vec::new();
    // The scalars' slots and the call's arguments on the stack when they fit in INLINE (nearly every call), else on
    // the heap as before: two allocations a call fewer. Both have their final length from the start and are never
    // resized, so a slot's address `bind` hands out stays put until the call is over. Not a fixed array for every
    // call: an optional parameter left out is a 1-byte Nop in execute_function's code, so a call can have ~23
    // arguments, and a function any number of parameters.
    const INLINE: usize = 8;
    let mut slots_inline = [0u64; INLINE];
    let mut slots_heap: Vec<u64>;
    let slots: &mut [u64] = if values.len() <= INLINE {
        &mut slots_inline[..values.len()]
    } else {
        slots_heap = vec![0; values.len()];
        &mut slots_heap
    };
    // each entry boxed: `bind` hands out its address, which a growing list must not move
    let mut refs: Vec<Box<[usize; 5]>> = Vec::new();
    let none = StackType { ty: core::ptr::null(), value: core::ptr::null_mut() };
    let mut args_inline = [none; INLINE];
    let mut args_heap: Vec<StackType>;
    let args: &mut [StackType] = if params.len() <= INLINE {
        &mut args_inline[..params.len()]
    } else {
        args_heap = vec![none; params.len()];
        &mut args_heap
    };
    let mut next = 0usize;
    for (i, &p) in params.iter().enumerate() {
        let prop = param(p);
        let ty = prop.map_or(core::ptr::null_mut(), |p| p.ty);
        let value = match (mapping, prop) {
            (Mapping::Explicit, _) => match values.get(i) {
                Some(&value) => match bind(value, ty, &mut slots[i], &mut refs) {
                    Some(at) => at,
                    None => {
                        audit_failed(f, "a value in place for a script_ref parameter (Value::Ref wraps it)");
                        return false;
                    }
                },
                None => core::ptr::null_mut(),
            },
            (Mapping::Cet, Some(p)) if is_game_instance(p) => {
                if game.instance.is_null() {
                    audit_failed(f, "the game instance is not ready");
                    return false;
                }
                (&game as *const GameInstance).cast_mut().cast()
            }
            (Mapping::Cet, Some(p)) if is_out(p) => {
                // SAFETY: the parameter's own type (types live as long as the game).
                let Some(mut o) = (unsafe { ty.as_ref() }).and_then(Owned::of_type) else {
                    audit_failed(f, "no storage for an out parameter");
                    return false;
                };
                let at = o.as_mut_ptr().cast();
                filled.push(o);
                at
            }
            (Mapping::Cet, _) => {
                let v = match values.get(next) {
                    Some(&value) => match bind(value, ty, &mut slots[next], &mut refs) {
                        Some(at) => at,
                        None => {
                            audit_failed(f, "a value in place for a script_ref parameter (Value::Ref wraps it)");
                            return false;
                        }
                    },
                    None => core::ptr::null_mut(),
                };
                next += 1;
                v
            }
        };
        args[i] = StackType { ty, value };
    }
    // A result nobody reads still has its storage, constructed by its type before the call and destroyed after it, as
    // CET gives every call one (a function with a result was not called at all without it). One of up to 64 bytes
    // (a Bool, a handle, a Vector4, a Matrix: nearly all) is constructed in place in a buffer on this stack, which is
    // never moved while the value lives, and destroyed by its type when `_unread_stack` drops -- the heap's Owned
    // for a larger one, as before: one allocation fewer for every call whose result is not read.
    let mut unread_buf = [0u128; 4];
    let mut _unread_stack: Option<InPlace> = None;
    let mut unread_heap: Owned;
    let mut out = result.unwrap_or(core::ptr::null_mut());
    if result.is_none() && !return_type.is_null() {
        // SAFETY: the function's own return type (types live as long as the game).
        let ty: &'static red4ext_abi::rtti::IType = unsafe { &*return_type };
        if ty.alignment() <= 16 && ty.size() as usize <= core::mem::size_of_val(&unread_buf) {
            let at = unread_buf.as_mut_ptr().cast::<u8>();
            // SAFETY: zeroed storage of at least the type's size and alignment, not moved until the guard destroys
            // the value (it drops before the buffer, declared after it).
            unsafe { ty.construct(at.cast()) };
            _unread_stack = Some(InPlace { ty, at });
            out = at.cast();
        } else {
            match Owned::of_type(ty) {
                Some(o) => unread_heap = o,
                None => {
                    audit_failed(f, "no storage for its result");
                    return false;
                }
            }
            out = unread_heap.as_mut_ptr().cast();
        }
    }
    // SAFETY: the caller's context and values; the result storage made above or the caller's.
    let ran = unsafe { execute_function(f, object, args, out, return_type) };
    if !ran {
        audit_failed(f, "did not run (InternalExecute false or a fault)");
    }
    if let Some(outs) = outs {
        outs.extend(filled);
    }
    ran
}

/// The caller frame's function of every call made here (CET's "$Lua"): some functions expect a non-empty call stack.
fn caller_function() -> *mut c_void {
    /// Skips the ParamEnd of its own (empty) parameter list, as CET's LuaDummyFunction does.
    unsafe extern "C" fn skip_param_end(_: *mut c_void, frame: *mut red4ext_abi::stack::StackFrame, _: *mut c_void, _: i64) {
        // SAFETY: the VM's frame of this function.
        unsafe { (*frame).code = (*frame).code.add(1) };
    }
    static CALLER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let made = CALLER.load(std::sync::atomic::Ordering::Acquire);
    if made != 0 {
        return made as *mut c_void;
    }
    let Some(f) = red4ext_abi::function::GlobalFunction::create(c"$CyberpunkVRPort", c"$CyberpunkVRPort", skip_param_end) else {
        return core::ptr::null_mut();
    };
    let f = f as *mut red4ext_abi::function::GlobalFunction as usize;
    match CALLER.compare_exchange(0, f, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Acquire) {
        Ok(_) => f as *mut c_void,
        Err(first) => first as *mut c_void,
    }
}

/// CET's RTTIHelper::ExecuteFunction (src/Lua/cet/reverse/RTTIHelper.cpp), the way every call of a CET mod ran: the
/// arguments written as the call's bytecode -- Param, type and value for each; a Nop for an optional one without a
/// value, which the function then reads as its own default; ParamEnd -- in a root frame whose function is the caller
/// above, run by CBaseFunction::InternalExecute (a fault caught).
///
/// # Safety
/// `context` is the instance the function runs in; every argument with a value is a live value of its type and only an
/// optional parameter's has none; `result` is constructed storage of `result_type`, or null with no result type.
unsafe fn execute_function(f: &BaseFunction, context: *mut c_void, args: &[StackType], result: *mut c_void, result_type: *mut red4ext_abi::rtti::IType) -> bool {
    const OP_NOP: u8 = 0;
    const OP_PARAM: u8 = 27;
    const OP_PARAM_END: u8 = 38;
    const CODE_SIZE: usize = 264;
    static INTERNAL_EXECUTE: red4ext_abi::reloc::Reloc = red4ext_abi::reloc::Reloc::new(red4ext_abi::hashes::CBaseFunction_InternalExecute);
    let Some(execute) = INTERNAL_EXECUTE.get() else { return false };
    let caller = caller_function();
    if caller.is_null() {
        return false;
    }
    let mut code = [0u8; CODE_SIZE];
    let mut at = 0usize;
    for a in args {
        let size = if a.value.is_null() { 1 } else { 17 };
        if at + size >= CODE_SIZE {
            return false;
        }
        if a.value.is_null() {
            code[at] = OP_NOP;
        } else {
            code[at] = OP_PARAM;
            code[at + 1..at + 9].copy_from_slice(&(a.ty as usize).to_le_bytes());
            code[at + 9..at + 17].copy_from_slice(&(a.value as usize).to_le_bytes());
        }
        at += size;
    }
    code[at] = OP_PARAM_END;
    let mut frame = core::mem::MaybeUninit::<red4ext_abi::stack::StackFrame>::uninit();
    let fp = frame.as_mut_ptr();
    // SAFETY: the frame built in place here and not moved until it is released below; the code outlives it.
    unsafe {
        if !red4ext_abi::stack::StackFrame::init_root(fp, core::ptr::null_mut(), code.as_mut_ptr()) {
            return false;
        }
        (*fp).func = caller;
    }
    // SAFETY: CBaseFunction::InternalExecute(function, context, frame, result, result type), as CET calls it.
    let ran = unsafe {
        cvr_engine::code::guarded_call6(
            execute,
            [f as *const BaseFunction as *mut c_void, context, fp.cast(), result, result_type.cast(), core::ptr::null_mut()],
        )
    }
    .is_some_and(|r| r as usize as u8 != 0);
    // SAFETY: the frame made above, still in place.
    unsafe { red4ext_abi::stack::StackFrame::release_root(fp) };
    ran
}

/// Executes `f` for its handle result, read by the result type's RTTI kind: a `ref<>` as it is; a `wref<>` (a weak
/// reference -- dropping it as a strong one broke the counts and took the game down) locked into a strong handle,
/// the weak one released. None when the result is no handle or the call did not run.
///
/// # Safety
/// As `execute_in`.
unsafe fn execute_ref(context: *mut c_void, f: &BaseFunction, values: &[Value]) -> Option<Handle> {
    // SAFETY: the function's own return property and type.
    let kind = type_info(unsafe { f.return_type.as_ref().and_then(|r| r.ty.as_ref()) }?).kind;
    if kind == red4ext_abi::rtti::RttiKind::WeakHandle as u8 {
        let mut weak = red4ext_abi::handle::WeakHandle::null();
        // SAFETY: a null weak handle for the result, assigned by the engine.
        if !unsafe { execute_in(context, f, values, Some((&mut weak as *mut red4ext_abi::handle::WeakHandle).cast())) } {
            return None;
        }
        return Some(weak.lock());
    }
    if kind != red4ext_abi::rtti::RttiKind::Handle as u8 {
        return None;
    }
    let mut out = Handle::null();
    // SAFETY: a null handle for the result, assigned by the engine.
    unsafe { execute_in(context, f, values, Some((&mut out as *mut Handle).cast())) }.then_some(out)
}

/// The dummy context for calls without one: an entEntity instance made once and kept (CET's s_dummyContext).
fn dummy_context(rtti: &RttiSystem) -> *mut c_void {
    static DUMMY: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *DUMMY.get_or_init(|| rtti.get_class(CName::hashed("entEntity")).map_or(0, |class| class.create_instance() as usize)) as *mut c_void
}

/// `object:name(values...)` for a function without a result; false when there is no such function, it takes other
/// arguments or has a result, or the call faulted.
///
/// # Safety
/// `object` is a live scriptable object.
pub unsafe fn call(object: *mut c_void, name: &str, values: &[Value]) -> bool {
    // SAFETY: the caller's live object.
    unsafe { resolve_for(object, name, values).is_some_and(|t| run_target(object, t, values, None)) }
}

/// `object:name(values...)` for a function returning a ref<> (a strong handle): the handle, which may be null; None
/// when the call did not run.
///
/// # Safety
/// As [`call`]; the function's result is a handle.
pub unsafe fn call_handle(object: *mut c_void, name: &str, values: &[Value]) -> Option<Handle> {
    // SAFETY: the caller's live object.
    match unsafe { resolve_for(object, name, values) }? {
        // SAFETY: the caller's context; the result read by its own kind.
        Target::Member(f) => unsafe { execute_ref(object, f, values) },
        Target::Static(f) => {
            let (h, mut v) = with_object(object, values);
            v[0] = Value::Handle(&h);
            // SAFETY: a static in no context.
            unsafe { execute_ref(core::ptr::null_mut(), f, &v) }
        }
    }
}

fn global_function_cached(full_name: &str) -> Option<&'static BaseFunction> {
    thread_local! {
        static TLS_GLOBAL_FN: RefCell<FastMap<u64, usize>> = const { RefCell::new(fast_map()) };
    }
    let cname = CName::hashed(full_name);
    if let Some(f) = TLS_GLOBAL_FN.with(|c| c.borrow().get(&cname.0).copied()) {
        // SAFETY: a registered global function, alive for the process (only hits are kept).
        return unsafe { (f as *const BaseFunction).as_ref() };
    }
    let complete = rtti_complete();
    let found = &RttiSystem::get()?.get_function(cname)?.base;
    if complete {
        TLS_GLOBAL_FN.with(|c| {
            c.borrow_mut().insert(cname.0, found as *const BaseFunction as usize);
        });
    }
    Some(found)
}

/// The global function `full_name` (e.g. "GetAllBlackboardDefs", "GetPlayer;GameInstance") called in `context`, its
/// handle result; None when it is not there or did not run.
///
/// # Safety
/// `context` is null or the instance the function expects; the function's result is a handle.
pub unsafe fn call_global_handle(context: *mut c_void, full_name: &str, values: &[Value]) -> Option<Handle> {
    let f = global_function_cached(full_name)?;
    // SAFETY: the caller's context; the result read by its own kind.
    unsafe { execute_ref(context, f, values) }
}

/// The functions found by name for a class -- static_function's, static_function_for's, native_class_function's, each
/// its own table, as each answers its own question -- kept once found: (the class name's hash, the function name's
/// hash, the values' kinds or 0) -> the function. Nothing of these was kept: every ScriptedPuppet.GetActiveWeapon
/// (weapon, weapon_combat, reload, optics, hand_collision: every frame on foot), AnimationControllerComponent's
/// SetInputFloat (vrik, every frame) and every game_system(...) getter looked the class up in the RTTI twice, walked
/// its whole parent chain comparing every function, then looked in the global functions' index -- 0.05-0.3 ms a frame
/// by the review's reading of the code (not measured). Kept as find_overload's RESOLVED is: only once the registry is
/// complete (rtti_complete, checked before the lookup: an answer from a registry still filling is not kept), the
/// functions alive for the process (a script hook swaps a function's contents, not its address). Only a hit is kept:
/// a miss looks again every call and is still said once, so a function another mod registers late is found when it
/// comes. A hit's audit lines (an overload switched to, said once with the verbose diagnostics) are said by its first
/// lookup only, which is when they were said before too.
type Kept = std::collections::HashMap<(u64, u64, u64), usize>;
fn kept(tag: u8, table: &std::sync::RwLock<Kept>, key: (u64, u64, u64), find: impl FnOnce() -> Option<&'static BaseFunction>) -> Option<&'static BaseFunction> {
    thread_local! {
        static TLS_KEPT: RefCell<FastMap<(u8, u64, u64, u64), usize>> = const { RefCell::new(fast_map()) };
    }
    let tls_key = (tag, key.0, key.1, key.2);
    if let Some(f) = TLS_KEPT.with(|c| c.borrow().get(&tls_key).copied()) {
        // SAFETY: a registered function, alive for the process (only hits are kept: never 0).
        return unsafe { (f as *const BaseFunction).as_ref() };
    }
    if let Some(&f) = table.read().unwrap_or_else(|p| p.into_inner()).get(&key) {
        TLS_KEPT.with(|c| {
            c.borrow_mut().insert(tls_key, f);
        });
        // SAFETY: a registered function, alive for the process (only hits are kept: never 0).
        return unsafe { (f as *const BaseFunction).as_ref() };
    }
    let complete = rtti_complete();
    let found = find();
    if let Some(f) = found.filter(|_| complete) {
        let ptr = f as *const BaseFunction as usize;
        table.write().unwrap_or_else(|p| p.into_inner()).insert(key, ptr);
        TLS_KEPT.with(|c| {
            c.borrow_mut().insert(tls_key, ptr);
        });
    }
    found
}

/// The static function `name` of the script class `class` (e.g. StatusEffectSystem.ObjectHasStatusEffectWithTag).
pub fn static_function(class: &str, name: &str) -> Option<&'static BaseFunction> {
    static KEPT: std::sync::LazyLock<std::sync::RwLock<Kept>> = std::sync::LazyLock::new(Default::default);
    kept(0, &KEPT, (CName::hashed(class).0, CName::hashed(name).0, 0), || static_function_found(class, name))
}
/// static_function's lookup.
fn static_function_found(class: &str, name: &str) -> Option<&'static BaseFunction> {
    let rtti = RttiSystem::get()?;
    // Only a static, as CET's `Class.name(...)` takes: a member of the same name comes first in the class's lookup
    // (AnimationControllerComponent's private native SetInputFloat(name, value) before its static
    // SetInputFloat(obj, name, value)) and called without its object it never ran.
    let found = rtti
        .get_class_by_script_name(CName::hashed(class))
        .or_else(|| rtti.get_class(CName::hashed(class)));
    let own = found.and_then(|c| class_static(c, CName::hashed(name)));
    // A scripted class's static is a global function named "Class::name;Params" (ScriptedPuppet::GetActiveWeapon,
    // WidgetUtils::LocalToGlobal, StatusEffectHelper::ApplyStatusEffect): looked up once by that name and kept.
    // Last, a native function the engine registers in the class's plain list without the static flag (TDBID's,
    // TweakDBInterface's, the natives of static script classes): called with the dummy context, as before.
    let f = own.or_else(|| scripted_static(class, name)).or_else(|| found.and_then(|c| class_native(c, CName::hashed(name))));
    if f.is_none() {
        // a static that is not there is a feature that silently does nothing: said once
        crate::audit::once(crate::audit::key(&[0x5354, CName::hashed(class).0, CName::hashed(name).0]), || {
            format!("static {class}.{name}: no such static ({})", if found.is_some() { "the class is there" } else { "no such class" })
        });
    }
    f
}
/// Whether `values` go into `f`'s parameters by kind, as far as a value's kind tells (CET picks the overload whose
/// parameters the arguments fit): a handle only to a handle, weak handle or script reference parameter, and no plain
/// number or id to a handle; a value in place (Ptr, Out) to anything -- an enum or a struct id travels as an 8-byte
/// value, a handle's storage as a Ptr. GetAmmoType(wref<WeaponObject>) and GetAmmoType(ItemID) both take one value;
/// the first by name, which the script bundle's order decides, took the weapon's handle as an ItemID in the vanilla
/// game (the reload's reserve read 0, a new magazine came in empty).
fn values_fit(f: &BaseFunction, values: &[Value]) -> bool {
    use red4ext_abi::rtti::RttiKind;
    let params = f.params.as_slice();
    let Some(mapping) = mapping_of(params, values.len()) else { return false };
    values.iter().zip(filled_params(params, mapping)).all(|(v, p)| {
        // SAFETY: the parameter's own type (types live as long as the game).
        let Some(ty) = (unsafe { p.ty.as_ref() }) else { return true };
        let kind = ty.kind();
        let handle = kind == RttiKind::Handle as u8 || kind == RttiKind::WeakHandle as u8;
        let name = ty.name();
        let (float, boolean) = (name == CName::hashed("Float"), name == CName::hashed("Bool"));
        match v {
            Value::Handle(_) => handle || kind == RttiKind::ScriptReference as u8,
            Value::Out(_) => true,
            // a value in place: a struct, an id or a handle's storage -- never a Float, a Double or a Bool
            Value::Ptr(_) => !float && !boolean && name != CName::hashed("Double"),
            Value::Ref(_) => kind == RttiKind::ScriptReference as u8,
            Value::Float(_) => float,
            Value::Bool(_) => boolean,
            Value::Int32(_) => !handle && !float && !boolean && (kind == RttiKind::Fundamental as u8 || kind == RttiKind::Enum as u8),
            // a CName, a TweakDBID, an EntityID, a 64-bit number or an enum: never a 16-byte struct (ItemID)
            Value::U64(_) => !handle && !float && !boolean && ty.size() <= 8,
        }
    })
}
/// Whether a value in place (Ptr) would go to a handle or weak handle parameter of `f`: right for a handle's storage,
/// but a struct's bytes (an ItemID's) would be read as a handle.
fn ptr_to_handle(f: &BaseFunction, values: &[Value]) -> bool {
    use red4ext_abi::rtti::RttiKind;
    let params = f.params.as_slice();
    let Some(mapping) = mapping_of(params, values.len()) else { return false };
    values.iter().zip(filled_params(params, mapping)).any(|(v, p)| {
        // SAFETY: the parameter's own type (types live as long as the game).
        let kind = unsafe { p.ty.as_ref() }.map_or(0, |t| t.kind());
        matches!(v, Value::Ptr(_)) && (kind == RttiKind::Handle as u8 || kind == RttiKind::WeakHandle as u8)
    })
}
/// Every static of `class` named `name`, in the order static_function prefers them: the class chain's statics, the
/// scripted statics "Class::name;..." (by the script name, then the native one), the class chain's natives.
pub(crate) fn static_overloads(class: &str, name: &str) -> Vec<&'static BaseFunction> {
    use red4ext_abi::function::function_flags::{IS_NATIVE, IS_STATIC};
    let Some(rtti) = RttiSystem::get() else { return Vec::new() };
    let short = CName::hashed(name);
    let found = rtti.get_class_by_script_name(CName::hashed(class)).or_else(|| rtti.get_class(CName::hashed(class)));
    let mut out: Vec<&'static BaseFunction> = Vec::new();
    let mut at = found;
    while let Some(c) = at {
        // SAFETY: the class's function pointers are registered functions or null.
        out.extend(c.static_funcs().iter().filter_map(|&f| unsafe { f.as_ref() }).filter(|f| f.short_name == short));
        out.extend(c.funcs().iter().filter_map(|&f| unsafe { f.as_ref() }).filter(|f| f.short_name == short && f.flags & IS_STATIC != 0));
        at = c.parent();
    }
    out.extend(globals_by_head(&[class, "::", name]));
    if let Some(c) = found {
        out.extend(globals_by_head(&[c.class_name().text(), "::", name]));
    }
    let mut at = found;
    while let Some(c) = at {
        // SAFETY: as above.
        out.extend(c.funcs().iter().filter_map(|&f| unsafe { f.as_ref() }).filter(|f| f.short_name == short && f.flags & IS_NATIVE != 0));
        at = c.parent();
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|f| seen.insert(*f as *const BaseFunction as usize));
    out
}
/// The static `class.name` for a call with `values`: the overload they fit (static_function's first otherwise, said
/// once).
pub fn static_function_for(class: &str, name: &str, values: &[Value]) -> Option<&'static BaseFunction> {
    // kept by the values' kinds too (all the choice below reads of them, their count included): the same overload
    static KEPT: std::sync::LazyLock<std::sync::RwLock<Kept>> = std::sync::LazyLock::new(Default::default);
    kept(1, &KEPT, (CName::hashed(class).0, CName::hashed(name).0, kinds_of(values)), || static_function_for_found(class, name, values))
}
/// static_function_for's lookup.
fn static_function_for_found(class: &str, name: &str, values: &[Value]) -> Option<&'static BaseFunction> {
    let first = static_function(class, name)?;
    // An overload that takes every value in place (Ptr) in place comes before one that would read a value's bytes as a
    // handle: WeaponObject.IsMelee(ItemID) before IsMelee(ref<WeaponItem_Record>), whichever the script bundle's order
    // put first. With redscript compiling other mods' scripts the record overload came first, the ItemID's second word
    // was taken as the handle's reference count block, and every weapon draw crashed (issue #320).
    if by_kind() && values.iter().any(|v| matches!(v, Value::Ptr(_))) {
        if values_fit(first, values) && !ptr_to_handle(first, values) {
            return Some(first);
        }
        if let Some(g) = static_overloads(class, name).into_iter().find(|f| values_fit(f, values) && !ptr_to_handle(f, values)) {
            if cvr_host::log::verbose() {
                switched(class, name, first, g, values.len() as u64);
            }
            return Some(g);
        }
    }
    if !by_kind() || values_fit(first, values) {
        return Some(first);
    }
    let fitting = static_overloads(class, name).into_iter().find(|f| values_fit(f, values));
    match fitting {
        None => crate::audit::once(crate::audit::key(&[0x5354_46, CName::hashed(class).0, CName::hashed(name).0, values.len() as u64]), || {
            format!("static {class}.{name}: the values fit none of its overloads ({})", crate::audit::callers())
        }),
        Some(g) if cvr_host::log::verbose() => switched(class, name, first, g, values.len() as u64),
        Some(_) => {}
    }
    Some(fitting.unwrap_or(first))
}
/// The overload choice by the values' kinds (CVR_OVERLOAD_BY_KIND=0: the first by name and count, as 0.2.5 chose).
pub(crate) fn by_kind() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("CVR_OVERLOAD_BY_KIND").map_or(true, |v| v != "0"))
}
/// With the verbose diagnostics: a call the values' kinds moved off the first overload, said once -- both overloads'
/// parameter types, so a wrong move is read off the log.
fn switched(class: &str, name: &str, from: &BaseFunction, to: &BaseFunction, kinds: u64) {
    let types = |f: &BaseFunction| -> String {
        f.params
            .as_slice()
            .iter()
            // SAFETY: the function's own parameters and their types.
            .filter_map(|&p| param(p).and_then(|p| unsafe { p.ty.as_ref() }).map(|t| t.name().text().to_string()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    crate::audit::once(crate::audit::key(&[0x5357_43, CName::hashed(class).0, CName::hashed(name).0, kinds]), || {
        format!("overload {class}.{name}: ({}) taken, not ({}) (from {})", types(to), types(from), crate::audit::callers())
    });
}
/// A class's static by name, its parents' too: whatever is in its list of statics (a native static need not carry the
/// flag: TDBID.ToStringDEBUG), else a member flagged static -- never a plain member, which comes first in the class's
/// lookup by name (AnimationControllerComponent's private native SetInputFloat(name, value) before its static
/// SetInputFloat(obj, name, value)).
fn class_static(class: &'static red4ext_abi::rtti::Class, name: CName) -> Option<&'static BaseFunction> {
    use red4ext_abi::function::function_flags::IS_STATIC;
    // SAFETY: the class's function pointers are registered functions or null.
    let of = |list: &[*mut BaseFunction], flagged: bool| {
        list.iter().filter_map(|&f| unsafe { f.as_ref() }).find(|f| f.short_name == name && (!flagged || f.flags & IS_STATIC != 0))
    };
    let mut at = Some(class);
    while let Some(c) = at {
        if let Some(f) = of(c.static_funcs(), false).or_else(|| of(c.funcs(), true)) {
            return Some(f);
        }
        at = c.parent();
    }
    None
}
/// A native function of a class (its parents' too) by name, whatever its flags.
fn class_native(class: &'static red4ext_abi::rtti::Class, name: CName) -> Option<&'static BaseFunction> {
    let mut at = Some(class);
    while let Some(c) = at {
        // SAFETY: the class's function pointers are registered functions or null.
        let f = c.funcs().iter().filter_map(|&f| unsafe { f.as_ref() }).find(|f| f.short_name == name && f.flags & red4ext_abi::function::function_flags::IS_NATIVE != 0);
        if f.is_some() {
            return f;
        }
        at = c.parent();
    }
    None
}
// ---- the RTTI's functions, indexed -----------------------------------------------------------------------------------

/// Set as the game enters its Running state: the scripts are compiled and loaded and the port's natives registered by
/// then, so the RTTI's function registry is complete -- a lookup's answer, a miss included, stays the answer, and the
/// global functions' index is made once.
static RTTI_COMPLETE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub(crate) fn mark_rtti_complete() {
    if !RTTI_COMPLETE.load(core::sync::atomic::Ordering::Relaxed) {
        RTTI_COMPLETE.store(true, core::sync::atomic::Ordering::Release);
    }
}
pub(crate) fn rtti_complete() -> bool {
    RTTI_COMPLETE.load(core::sync::atomic::Ordering::Acquire)
}
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a continued over `s`.
fn fnv_extend(mut h: u64, s: &str) -> u64 {
    for &b in s.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}
/// FNV-1a over `parts` as one string ("Class", "::", "name" hash as "Class::name"), without making it.
fn fnv_parts(parts: &[&str]) -> u64 {
    parts.iter().fold(FNV_OFFSET, |h, p| fnv_extend(h, p))
}
/// A registry entry: its place in the registry's order and the function.
type Entry = (u32, usize);
fn entry_function(e: Entry) -> &'static BaseFunction {
    // SAFETY: a registered function, alive for the process (a script hook swaps its contents, not its address).
    unsafe { &*(e.1 as *const BaseFunction) }
}
/// Every global function by its short name, by its full name's head ("Class::name" of "Class::name;Params") and by that
/// head's member part, each list in the registry's order (the order the walks it replaces took). GetGlobalFunctions
/// copies the whole registry and every full name is a name-pool lookup: one walk was milliseconds of the game thread.
#[derive(Default)]
struct GlobalIndex {
    by_short: std::collections::HashMap<u64, Vec<Entry>>,
    by_head: std::collections::HashMap<u64, Vec<Entry>>,
    by_member: std::collections::HashMap<u64, Vec<Entry>>,
}
impl GlobalIndex {
    fn build() -> Option<GlobalIndex> {
        let all = RttiSystem::get()?.global_functions();
        let mut ix = GlobalIndex::default();
        for (i, f) in all.iter().enumerate() {
            let e = (i as u32, *f as *const BaseFunction as usize);
            ix.by_short.entry(f.short_name.0).or_default().push(e);
            let full = f.full_name.text();
            let head = full.split(';').next().unwrap_or("");
            ix.by_head.entry(fnv_parts(&[head])).or_default().push(e);
            if let Some((_, member)) = head.rsplit_once("::") {
                ix.by_member.entry(fnv_parts(&[member])).or_default().push(e);
            }
        }
        Some(ix)
    }
}
/// `f` with the index: the kept one once the registry is complete, else one made for this lookup alone (the first
/// frames, while the game still registers its script functions).
fn with_index<R>(f: impl FnOnce(&GlobalIndex) -> R) -> Option<R> {
    static INDEX: std::sync::OnceLock<GlobalIndex> = std::sync::OnceLock::new();
    if !rtti_complete() {
        return GlobalIndex::build().map(|ix| f(&ix));
    }
    if let Some(ix) = INDEX.get() {
        return Some(f(ix));
    }
    let ix = GlobalIndex::build()?;
    Some(f(INDEX.get_or_init(|| ix)))
}
/// The first global function, in the registry's order, whose full name's head is `parts` joined ("Class::name") and
/// which `keep` accepts.
pub(crate) fn global_by_head(parts: &[&str], keep: impl Fn(&'static BaseFunction) -> bool) -> Option<&'static BaseFunction> {
    let key = fnv_parts(parts);
    with_index(|ix| ix.by_head.get(&key).and_then(|v| v.iter().map(|&e| entry_function(e)).find(|&f| keep(f)))).flatten()
}
/// Every global function whose full name's head is `parts` joined ("Class::name"), in the registry's order.
fn globals_by_head(parts: &[&str]) -> Vec<&'static BaseFunction> {
    let key = fnv_parts(parts);
    with_index(|ix| ix.by_head.get(&key).map(|v| v.iter().map(|&e| entry_function(e)).collect())).flatten().unwrap_or_default()
}
/// The first global function, in the registry's order, whose short name is `name`.
pub(crate) fn global_by_short(name: &str) -> Option<&'static BaseFunction> {
    let key = CName::hashed(name).0;
    with_index(|ix| ix.by_short.get(&key).and_then(|v| v.first()).map(|&e| entry_function(e))).flatten()
}

/// The global function "class::name;..." (a scripted class's static): by the class as the scripts name it, else by its
/// native name (a script static added to a native class: entAnimationControllerComponent::ApplyFeatureToReplicate).
/// A miss costs a lookup in the index too: a walk of the registry for each (TDBID.ToStringDEBUG, which is not a
/// scripted static, asked for by the holsters' scan for every weapon and by the belt every frame) was 13-21 ms of the
/// game thread four times a second, the render workers idle behind it -- the world's microfreezes.
pub(crate) fn scripted_static(class: &str, name: &str) -> Option<&'static BaseFunction> {
    global_by_head(&[class, "::", name], |_| true)
        .or_else(|| class_any(class).and_then(|c| global_by_head(&[c.class_name().text(), "::", name], |_| true)))
}

/// The function `name` of the native class `class` (e.g. ScriptGameInstance.GetSystemRequestsHandler: CET's
/// `Game.X()` looks up the game instance's class this way when no global function has the short name); a name the
/// scripts use for a native class (inkWidgetRef for inkWidgetReference, TS_TargetPartInfo ...) is looked up too.
pub fn native_class_function(class: &str, name: &str) -> Option<&'static BaseFunction> {
    // kept once found (see `kept`): every game_system(...) getter came here, a scan of ScriptGameInstance's functions
    static KEPT: std::sync::LazyLock<std::sync::RwLock<Kept>> = std::sync::LazyLock::new(Default::default);
    kept(2, &KEPT, (CName::hashed(class).0, CName::hashed(name).0, 0), || class_any(class)?.function(CName::hashed(name)))
}
/// A class by its native name, else by the name the scripts know it by (CET resolves both).
pub fn class_any(name: &str) -> Option<&'static red4ext_abi::rtti::Class> {
    let rtti = RttiSystem::get()?;
    let found = rtti.get_class(CName::hashed(name)).or_else(|| rtti.get_class_by_script_name(CName::hashed(name)));
    // a class the game does not have (one another mod adds, or a name gone wrong), said once with the verbose
    // diagnostics: several lookups are optional on purpose (Codeware's, NightCoop's)
    if found.is_none() && cvr_host::log::verbose() {
        crate::audit::once(crate::audit::key(&[0x5343_4c, CName::hashed(name).0]), || {
            format!("class {name}: no such class (from {})", crate::audit::callers())
        });
    }
    found
}

/// The global function whose short name is `name` (CET's `Game.X()` first looks here: a GameInstance static such as
/// GetSystemRequestsHandler is a global function), else the first whose full name "Class::name;Params" has `name` for
/// its head or its member (a class static registered globally, as CET reads them); kept in `cache` once found.
pub fn global_by_short_name(name: &'static str, cache: &'static std::sync::OnceLock<usize>) -> Option<&'static BaseFunction> {
    if let Some(&found) = cache.get() {
        // SAFETY: a registered function, alive for the process.
        return unsafe { (found as *const BaseFunction).as_ref() };
    }
    let wanted = CName::hashed(name).0;
    let key = fnv_parts(&[name]);
    let found = with_index(|ix| {
        if let Some(&e) = ix.by_short.get(&wanted).and_then(|v| v.first()) {
            return Some(e);
        }
        let head = ix.by_head.get(&key).and_then(|v| v.first()).copied();
        let member = ix.by_member.get(&key).and_then(|v| v.first()).copied();
        // the earlier in the registry's order, as one walk testing both found it
        match (head, member) {
            (Some(h), Some(m)) => Some(if h.0 <= m.0 { h } else { m }),
            (h, m) => h.or(m),
        }
    })
    .flatten();
    let Some(found) = found else {
        if cvr_host::log::verbose() {
            crate::audit::once(crate::audit::key(&[0x4746_4e, wanted]), || {
                format!("global function {name}: no such function (from {})", crate::audit::callers())
            });
        }
        return None;
    };
    let _ = cache.set(found.1);
    Some(entry_function(found))
}

/// The value of `member` in the enum `name` (CRTTISystem::GetEnum, CEnum's hashList/valueList), as EnumInt reads it.
/// The CEnum named `name` (its native name, else the name the scripts know it by: TargetingSet for gameTargetingSet).
fn enum_ptr(name: &str) -> Option<*const u8> {
    let rtti = RttiSystem::get()?;
    type GetEnum = unsafe extern "C" fn(*const c_void, CName) -> *const u8;
    // SAFETY: CRTTISystem::GetEnum (vtable +0x18) and GetEnumByScriptName (+0x110).
    unsafe {
        let this = (rtti as *const RttiSystem).cast::<c_void>();
        let mut e = red4ext_abi::rtti::vfunc::<GetEnum>(this, 0x18)(this, CName::hashed(name));
        if e.is_null() {
            e = red4ext_abi::rtti::vfunc::<GetEnum>(this, 0x110)(this, CName::hashed(name));
        }
        (!e.is_null()).then_some(e)
    }
}
pub fn enum_value(name: &str, member: &str) -> Option<i64> {
    // Found values kept once the RTTI is complete (enums are not added or changed after it).
    static KEPT: std::sync::LazyLock<std::sync::RwLock<std::collections::HashMap<(u64, u64), i64>>> = std::sync::LazyLock::new(Default::default);
    thread_local! {
        static TLS_ENUM: RefCell<FastMap<(u64, u64), i64>> = const { RefCell::new(fast_map()) };
    }
    let (key, wanted) = ((CName::hashed(name).0, CName::hashed(member).0), CName::hashed(member));
    let complete = rtti_complete();
    if complete {
        if let Some(v) = TLS_ENUM.with(|c| c.borrow().get(&key).copied()) {
            return Some(v);
        }
        if let Some(&v) = KEPT.read().unwrap_or_else(|p| p.into_inner()).get(&key) {
            TLS_ENUM.with(|c| {
                c.borrow_mut().insert(key, v);
            });
            return Some(v);
        }
    }
    let e = enum_ptr(name)?;
    // SAFETY: CEnum's arrays (hashList +0x28, valueList +0x38).
    let v = unsafe {
        let names = &*(e.add(0x28) as *const red4ext_abi::dynarray::DynArray<CName>);
        let values = &*(e.add(0x38) as *const red4ext_abi::dynarray::DynArray<i64>);
        let i = names.as_slice().iter().position(|n| *n == wanted)?;
        values.as_slice().get(i).copied()
    }?;
    if complete {
        KEPT.write().unwrap_or_else(|p| p.into_inner()).insert(key, v);
        TLS_ENUM.with(|c| {
            c.borrow_mut().insert(key, v);
        });
    }
    Some(v)
}

/// The name of `value` in the enum `name` (CET's Enum value name); None when the enum or the value is unknown.
pub fn enum_name(name: &str, value: i64) -> Option<String> {
    let e = enum_ptr(name)?;
    // SAFETY: CEnum's arrays (hashList +0x28, valueList +0x38).
    unsafe {
        let names = &*(e.add(0x28) as *const red4ext_abi::dynarray::DynArray<CName>);
        let values = &*(e.add(0x38) as *const red4ext_abi::dynarray::DynArray<i64>);
        let i = values.as_slice().iter().position(|v| *v == value)?;
        names.as_slice().get(i).map(|n| n.text().to_string())
    }
}

/// A result read back from a call: its storage, and what it is as a value.
pub trait Ret: Sized {
    /// Whether the result is read at all (`()` does not: the function is called whatever it returns, as CET calls it).
    const READS: bool = true;
    /// The script type a plain number of this kind is ("Float", "Int32", "Bool"): a function returning another number
    /// type has its result read by its own type and converted (CET hands Lua the number, whatever its type).
    const NUMBER: Option<CName> = None;
    /// Storage for the result, of at least the type's size (64 bytes: up to a Matrix).
    fn storage() -> [u64; 8] {
        [0; 8]
    }
    fn read(storage: &[u64; 8]) -> Self;
    /// This kind from a number of another script type (only the NUMBER kinds).
    fn from_number(_: Number) -> Option<Self> {
        None
    }
    /// Compile-time fast-path constructor for direct Rust `[f32; 4]` (Vector4 / Quaternion) native getters.
    #[inline(always)]
    fn from_vec4(_: [f32; 4]) -> Option<Self> {
        None
    }
    /// Compile-time fast-path constructor for direct Rust `bool` / `()` native helpers.
    #[inline(always)]
    fn from_bool_ret(_: bool) -> Option<Self> {
        None
    }
}
impl Ret for () {
    const READS: bool = false;
    fn read(_: &[u64; 8]) {}
    #[inline(always)]
    fn from_bool_ret(_: bool) -> Option<Self> {
        Some(())
    }
}
impl Ret for bool {
    const NUMBER: Option<CName> = Some(CName::hashed("Bool"));
    fn read(s: &[u64; 8]) -> bool {
        s[0] as u8 != 0
    }
    fn from_number(v: Number) -> Option<bool> {
        Some(match v {
            Number::Int(i) => i != 0,
            Number::Real(r) => r != 0.0,
        })
    }
    #[inline(always)]
    fn from_bool_ret(v: bool) -> Option<Self> {
        Some(v)
    }
}
impl Ret for i32 {
    const NUMBER: Option<CName> = Some(CName::hashed("Int32"));
    fn read(s: &[u64; 8]) -> i32 {
        s[0] as u32 as i32
    }
    fn from_number(v: Number) -> Option<i32> {
        // an integer as the low 32 bits (a Uint32 hash keeps its bits), a real truncated
        Some(match v {
            Number::Int(i) => i as i32,
            Number::Real(r) => r as i32,
        })
    }
}
impl Ret for u32 {
    const NUMBER: Option<CName> = Some(CName::hashed("Uint32"));
    fn read(s: &[u64; 8]) -> u32 {
        s[0] as u32
    }
    fn from_number(v: Number) -> Option<u32> {
        Some(match v {
            Number::Int(i) => i as u32,
            Number::Real(r) => r as u32,
        })
    }
}
impl Ret for f32 {
    const NUMBER: Option<CName> = Some(CName::hashed("Float"));
    fn read(s: &[u64; 8]) -> f32 {
        f32::from_bits(s[0] as u32)
    }
    fn from_number(v: Number) -> Option<f32> {
        Some(match v {
            Number::Int(i) => i as f32,
            Number::Real(r) => r as f32,
        })
    }
}
/// A plain number result as its own script type made it.
#[derive(Clone, Copy)]
pub enum Number {
    Int(i64),
    Real(f64),
}
/// A plain number result read by its own script type; None for a type that is no number.
fn number_of(ty: &str, s: &[u64; 8]) -> Option<Number> {
    let w = s[0];
    Some(match ty {
        "Bool" => Number::Int(i64::from(w as u8 != 0)),
        "Int8" => Number::Int(i64::from(w as u8 as i8)),
        "Uint8" => Number::Int(i64::from(w as u8)),
        "Int16" => Number::Int(i64::from(w as u16 as i16)),
        "Uint16" => Number::Int(i64::from(w as u16)),
        "Int32" => Number::Int(i64::from(w as u32 as i32)),
        "Uint32" => Number::Int(i64::from(w as u32)),
        "Int64" | "Uint64" => Number::Int(w as i64),
        "Float" => Number::Real(f64::from(f32::from_bits(w as u32))),
        "Double" => Number::Real(f64::from_bits(w)),
        _ => return None,
    })
}
impl Ret for u64 {
    fn read(s: &[u64; 8]) -> u64 {
        s[0]
    }
}
/// A 16-byte plain value (an ItemID).
impl Ret for [u64; 2] {
    fn read(s: &[u64; 8]) -> [u64; 2] {
        [s[0], s[1]]
    }
}
/// A Vector2 (x, y).
impl Ret for [f32; 2] {
    fn read(s: &[u64; 8]) -> [f32; 2] {
        [f32::from_bits(s[0] as u32), f32::from_bits((s[0] >> 32) as u32)]
    }
}
/// A Vector4 (x, y, z, w).
impl Ret for [f32; 4] {
    fn read(s: &[u64; 8]) -> [f32; 4] {
        let mut v = [0.0; 4];
        for (i, out) in v.iter_mut().enumerate() {
            *out = f32::from_bits((s[i / 2] >> ((i % 2) * 32)) as u32);
        }
        v
    }
    #[inline(always)]
    fn from_vec4(v: [f32; 4]) -> Option<Self> {
        Some(v)
    }
}
/// Three Int32 (a WorldPosition's fixed-point coordinates).
impl Ret for [i32; 3] {
    fn read(s: &[u64; 8]) -> [i32; 3] {
        [s[0] as u32 as i32, (s[0] >> 32) as u32 as i32, s[1] as u32 as i32]
    }
}
/// A Matrix: its rows X, Y, Z, W, each a Vector4.
impl Ret for [[f32; 4]; 4] {
    fn read(s: &[u64; 8]) -> [[f32; 4]; 4] {
        let mut m = [[0.0; 4]; 4];
        for (i, out) in m.iter_mut().flatten().enumerate() {
            *out = f32::from_bits((s[i / 2] >> ((i % 2) * 32)) as u32);
        }
        m
    }
}

/// `f` called in `context` (an object for a member function, null for a static one) with `values` -- the optional
/// parameters after them left at their defaults -- and its result, whatever it is, read as `R` (`()` drops it). Only
/// plain results: a function returning a handle, a string or an array is refused (it would leave a value to destroy).
///
/// # Safety
/// `context` is null or a live instance of the function's class.
pub unsafe fn invoke<R: Ret>(context: *mut c_void, f: &BaseFunction, values: &[Value]) -> Option<R> {
    let mut storage = R::storage();
    let mut ret_info: Option<TypeInfo> = None;
    // SAFETY: the function's own return property.
    let result = match unsafe { f.return_type.as_ref() } {
        None => None,
        // a result not read: execute_in gives it its own storage, constructed and destroyed by its type
        Some(_) if !R::READS => None,
        Some(r) => {
            // SAFETY: the return type's own descriptor.
            let info = type_info(unsafe { r.ty.as_ref() }?);
            // Name 0, Fundamental 1, Class 2 (a struct value), Simple 4, Enum 5, BitField 13: no destructor to run.
            if !matches!(info.kind, 0 | 1 | 2 | 4 | 5 | 13) {
                audit_failed(f, "its result read as a plain value");
                return None;
            }
            if info.size as usize > core::mem::size_of_val(&storage) {
                audit_failed(f, "its result larger than the plain storage");
                return None;
            }
            ret_info = Some(info);
            Some(storage.as_mut_ptr().cast::<c_void>())
        }
    };
    // SAFETY: the caller's context; the storage takes the result.
    if !unsafe { execute_in(context, f, values, result) } {
        return None;
    }
    // a number asked for as another number type (a ConfigVarInt's GetValue read as a Float was 100 as 1.4e-45: the
    // lobby's sounds played silent): compare CName hash first (zero CNamePool lookup on match)
    if let (Some(want), Some(info)) = (R::NUMBER, ret_info) {
        if info.name != want {
            if let Some(v) = number_of(info.name.text(), &storage) {
                audit_failed(f, "its number result read as another number type (converted)");
                return R::from_number(v);
            }
        }
    }
    Some(R::read(&storage))
}

/// `f` called in `context` with `values` for its handle result (a ref<>), which may be null; None when it did not run.
///
/// # Safety
/// As [`invoke`]; the function's result is a handle.
pub unsafe fn invoke_handle(context: *mut c_void, f: &BaseFunction, values: &[Value]) -> Option<Handle> {
    // SAFETY: the caller's context; the result read by its own kind.
    unsafe { execute_ref(context, f, values) }
}

/// A function's result of any type -- a Variant, a String, an array: what [`invoke`] refuses -- constructed before the
/// call (as CET constructs its result) and destroyed by its type when dropped.
pub struct Owned {
    ty: &'static red4ext_abi::rtti::IType,
    storage: Vec<u128>,
}
impl Owned {
    /// The value's type.
    pub fn ty(&self) -> &'static red4ext_abi::rtti::IType {
        self.ty
    }
    /// The value, as the result type lays it out.
    pub fn as_ptr(&self) -> *const u8 {
        self.storage.as_ptr().cast()
    }
    /// The value, writable (an out parameter's storage).
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.storage.as_mut_ptr().cast()
    }
    /// A default value of `ty` (its own construction), destroyed by it when dropped: a struct to fill, an array an
    /// out parameter writes.
    pub fn of_type(ty: &'static red4ext_abi::rtti::IType) -> Option<Owned> {
        if ty.alignment() > 16 {
            return None;
        }
        let mut owned = Owned { ty, storage: vec![0; (ty.size() as usize).div_ceil(16).max(1)] };
        // SAFETY: zeroed storage of the type's size and alignment.
        unsafe { ty.construct(owned.storage.as_mut_ptr().cast()) };
        Some(owned)
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the value constructed in this storage by its own type.
        unsafe { self.ty.destruct(self.storage.as_mut_ptr().cast()) }
    }
}
/// A value its type constructed in storage the caller keeps in place (execute_outs' unread result on its stack),
/// destroyed by that type when this drops -- as Owned, without the heap. Only the address is held: the value itself is
/// never moved (an engine value need not survive a byte copy).
struct InPlace {
    ty: &'static red4ext_abi::rtti::IType,
    at: *mut u8,
}
impl Drop for InPlace {
    fn drop(&mut self) {
        // SAFETY: the value constructed at `at` by its own type, its storage still there (declared before this guard).
        unsafe { self.ty.destruct(self.at.cast()) }
    }
}

/// The function `name` of `object`'s class chain taking `count` values (its optional tail aside).
///
/// # Safety
/// `object` is a live scriptable.
pub unsafe fn find_function(object: *mut c_void, name: &str, count: usize) -> Option<&'static BaseFunction> {
    // SAFETY: the caller's.
    unsafe { find(object, name, count) }
}
/// `f` called in `context` with its result -- a plain value of any size, such as a WorldTransform -- written to `result`.
///
/// # Safety
/// As [`invoke`]; `result` has room for the result type, aligned as it is.
pub unsafe fn invoke_into(context: *mut c_void, f: &BaseFunction, values: &[Value], result: *mut c_void) -> bool {
    // SAFETY: the caller's.
    unsafe { execute_in(context, f, values, Some(result)) }
}
/// `f` called in `context` (null for a static) for its result of any type, kept as [`Owned`] while it is read.
///
/// # Safety
/// As [`invoke`].
pub unsafe fn invoke_owned(context: *mut c_void, f: &'static BaseFunction, values: &[Value]) -> Option<Owned> {
    // SAFETY: the function's own return property and type (types live as long as the game).
    let ty: &'static red4ext_abi::rtti::IType = unsafe { &*f.return_type.as_ref()?.ty };
    if ty.alignment() > 16 {
        return None;
    }
    let mut owned = Owned { ty, storage: vec![0; (ty.size() as usize).div_ceil(16).max(1)] };
    // SAFETY: zeroed storage of the type's size and alignment.
    unsafe { ty.construct(owned.storage.as_mut_ptr().cast()) };
    // SAFETY: the caller's context; the constructed value takes the result.
    unsafe { execute_in(context, f, values, Some(owned.storage.as_mut_ptr().cast())) }.then_some(owned)
}

/// `f(values...)` for a function without a result (its result type null): true when it ran.
///
/// # Safety
/// As [`invoke`].
pub unsafe fn invoke_void(context: *mut c_void, f: &'static BaseFunction, values: &[Value]) -> bool {
    // SAFETY: the caller's context; no result.
    f.return_type.is_null() && unsafe { execute_in(context, f, values, None) }
}

/// `object:name(values...)` for its result of any type, kept as [`Owned`] while it is read.
///
/// # Safety
/// As [`call`].
pub unsafe fn method_owned(object: *mut c_void, name: &str, values: &[Value]) -> Option<Owned> {
    // SAFETY: the caller's live object.
    let t = unsafe { resolve_for(object, name, values) }?;
    let f = match t {
        Target::Member(f) | Target::Static(f) => f,
    };
    // A function without a result whose out parameter CET's mapping filled in answers that value (CET returns the
    // out parameters after the result: StatusEffectSystem.GetAppliedEffects(id, out effects) read as
    // `system:GetAppliedEffects(id)`).
    if f.return_type.is_null() {
        let mut outs = Vec::new();
        // SAFETY: the caller's object.
        let ran = unsafe { run_target_outs(object, t, values, None, Some(&mut outs)) };
        return if ran && !outs.is_empty() { Some(outs.remove(0)) } else { None };
    }
    // SAFETY: the function's own return property and type (types live as long as the game).
    let ty: &'static red4ext_abi::rtti::IType = unsafe { &*f.return_type.as_ref()?.ty };
    let mut owned = Owned::of_type(ty)?;
    // SAFETY: the caller's object; the constructed value takes the result.
    let ran = unsafe { run_target(object, t, values, Some(owned.as_mut_ptr().cast())) };
    if ran {
        Some(owned)
    } else {
        None
    }
}

/// `object:name(values...)` with any plain result (see [`invoke`]).
///
/// # Safety
/// As [`call`].
pub unsafe fn method<R: Ret>(object: *mut c_void, name: &str, values: &[Value]) -> Option<R> {
    // SAFETY: the caller's live object.
    match unsafe { resolve_for(object, name, values) }? {
        // SAFETY: as above.
        Target::Member(f) => unsafe { invoke(object, f, values) },
        Target::Static(f) => {
            let (h, mut v) = with_object(object, values);
            v[0] = Value::Handle(&h);
            // SAFETY: a static in no context.
            unsafe { invoke(core::ptr::null_mut(), f, &v) }
        }
    }
}

/// Direct zero-VM fast path for the port's own pure main-thread VRIK natives (identical behavior to invoking the
/// registered `extern "C" fn VR*` through RED4ext's script VM, eliminating ~50-100 VM stack frames per GameThread tick).
#[inline]
unsafe fn fast_vrik_native<R: Ret>(name: &str, values: &[Value]) -> Option<R> {
    if !name.starts_with("VR") {
        return None;
    }
    use cvr_rig::vrik::hand_body;
    // SAFETY: caller upholds main-thread invariant of `call_native`, pointers checked non-null before read_unaligned.
    unsafe {
        match name {
            "VRHandRawRot" => {
                let right = match values {
                    [Value::Int32(r)] => *r != 0,
                    [] => true,
                    _ => return None,
                };
                R::from_vec4(hand_body::hand_raw_rot(right))
            }
            "VRHandRawModel" => {
                let right = match values {
                    [Value::Int32(r)] => *r != 0,
                    [] => true,
                    _ => return None,
                };
                R::from_vec4(hand_body::hand_raw_model(right))
            }
            "VRHandRawWorld" => {
                let right = match values {
                    [Value::Int32(r)] => *r != 0,
                    [] => true,
                    _ => return None,
                };
                R::from_vec4(hand_body::hand_raw_world(right))
            }
            "VRBoneModelPos" => match values {
                [Value::Int32(idx)] => R::from_vec4(hand_body::bone_model_pos(*idx)),
                _ => None,
            },
            "VRBoneModelRot" => match values {
                [Value::Int32(idx)] => R::from_vec4(hand_body::bone_model_rot(*idx)),
                _ => None,
            },
            "VRPalmModelPos" => {
                let right = match values {
                    [Value::Int32(r)] => *r != 0,
                    [] => true,
                    _ => return None,
                };
                R::from_vec4(hand_body::palm_model_pos(right))
            }
            "VRPalmModelRot" => {
                let right = match values {
                    [Value::Int32(r)] => *r != 0,
                    [] => true,
                    _ => return None,
                };
                R::from_vec4(hand_body::palm_model_rot(right))
            }
            "VRPalmWorldPos" => {
                let right = match values {
                    [Value::Int32(r)] => *r != 0,
                    [] => true,
                    _ => return None,
                };
                R::from_vec4(hand_body::palm_world_pos(right))
            }
            "VRBodyBonePos" => match values {
                [Value::Int32(slot)] => R::from_vec4(hand_body::body_bone_pos(*slot)),
                _ => None,
            },
            "VRCamModelPos" if values.is_empty() => R::from_vec4(hand_body::cam_model_pos()),
            "VRViewWorldPos" if values.is_empty() => R::from_vec4(hand_body::view_world_pos()),
            "VRViewWorldRot" if values.is_empty() => R::from_vec4(hand_body::view_world_rot()),
            "VRWorldToModel" => match values {
                [Value::Ptr(p)] if !p.is_null() => {
                    let v = core::ptr::read_unaligned((*p) as *const [f32; 4]);
                    R::from_vec4(hand_body::world_to_model_v4(v))
                }
                _ => None,
            },
            "VRWorldDirToModel" => match values {
                [Value::Ptr(p)] if !p.is_null() => {
                    let v = core::ptr::read_unaligned((*p) as *const [f32; 4]);
                    R::from_vec4(hand_body::world_dir_to_model_v4(v))
                }
                _ => None,
            },
            "VRHandStopModel" => match values {
                [Value::Int32(right), Value::Bool(active), Value::Ptr(p)] if !p.is_null() => {
                    let v = core::ptr::read_unaligned((*p) as *const [f32; 4]);
                    R::from_bool_ret(hand_body::hand_stop_model(*right, *active, v))
                }
                _ => None,
            },
            "VRHandStopRot" => match values {
                [Value::Int32(side), Value::Int32(active), Value::Float(qi), Value::Float(qj), Value::Float(qk), Value::Float(qr)] => {
                    R::from_bool_ret(hand_body::hand_stop_rot(*side, *active, *qi, *qj, *qk, *qr))
                }
                _ => None,
            },
            _ => None,
        }
    }
}

/// A global function by its full name -- the plugin's own natives, whose full name is their short name -- called with
/// `values` as the script VM calls it (CET's `Name(...)`), its plain result read as `R`.
///
/// # Safety
/// On the game's main thread.
pub unsafe fn call_native<R: Ret>(name: &str, values: &[Value]) -> Option<R> {
    // SAFETY: main-thread invariant guaranteed by caller.
    if let Some(fast) = unsafe { fast_vrik_native::<R>(name, values) } {
        return Some(fast);
    }
    let Some(f) = global_function_cached(name) else {
        if cvr_host::log::verbose() {
            crate::audit::once(crate::audit::key(&[0x4e41_54, CName::hashed(name).0]), || {
                format!("native {name}: no such global function (from {})", crate::audit::callers())
            });
        }
        return None;
    };
    // SAFETY: a registered global function, no context.
    unsafe { invoke(core::ptr::null_mut(), f, values) }
}

/// `object:name(values...)` for the overload whose leading parameter types are `types` (SetTintColor(HDRColor) rather
/// than SetTintColor(Color)), with any plain result.
///
/// # Safety
/// As [`call`].
pub unsafe fn method_typed<R: Ret>(object: *mut c_void, name: &str, types: &[&str], values: &[Value]) -> Option<R> {
    // SAFETY: the caller's live object.
    let Some(f) = (unsafe { find_overload(object, name, values.len(), Some(types)) }) else {
        // SAFETY: as above.
        unsafe { audit_missing(object, name, values.len()) };
        return None;
    };
    // SAFETY: as above.
    unsafe { invoke(object, f, values) }
}

/// `object:name(values...)` for a function returning a Bool.
///
/// # Safety
/// As [`call`].
pub unsafe fn call_bool_with(object: *mut c_void, name: &str, values: &[Value]) -> Option<bool> {
    let mut value = 0u64;
    // SAFETY: an 8-byte slot for the Bool.
    unsafe { resolve_for(object, name, values) }
        .is_some_and(|t| unsafe { run_target(object, t, values, Some((&mut value as *mut u64).cast())) })
        .then_some(value as u8 != 0)
}

/// Where `object`'s property `name` lives (its class's or a parent's; a scripted class's in the value holder), or None.
///
/// # Safety
/// `object` is a live scriptable object.
pub unsafe fn property(object: *mut c_void, name: &str) -> Option<*mut c_void> {
    // SAFETY: the caller's live object.
    let p = class_property(unsafe { object_class(object) }?, name)?;
    // SAFETY: in the instance, or in its value holder for a scripted class's property (CProperty::GetValuePtr).
    Some(unsafe { p.value_ptr::<c_void>(object) })
}

/// Cached lookup of `class.property_named(name)` (hits only, once `rtti_complete()`).
pub(crate) fn class_property_cached(class: &'static red4ext_abi::rtti::Class, name: &str) -> Option<&'static red4ext_abi::function::Property> {
    thread_local! {
        static TLS_PROP: RefCell<FastMap<(usize, u64), usize>> = const { RefCell::new(fast_map()) };
    }
    let key = (class as *const red4ext_abi::rtti::Class as usize, CName::hashed(name).0);
    if let Some(p) = TLS_PROP.with(|c| c.borrow().get(&key).copied()) {
        // SAFETY: a registered property, alive for the process (only hits are kept).
        return unsafe { (p as *const red4ext_abi::function::Property).as_ref() };
    }
    let complete = rtti_complete();
    let p = class.property_named(name);
    if let Some(prop) = p.filter(|_| complete) {
        TLS_PROP.with(|c| {
            c.borrow_mut().insert(key, prop as *const red4ext_abi::function::Property as usize);
        });
    }
    p
}

/// A class's property by the name it is written with (Class::property_named: the m_ prefix the RTTI does not keep), a
/// miss said once per class and name -- looked up by the written name, breachCanvasWRef was missed without a word.
fn class_property(class: &'static red4ext_abi::rtti::Class, name: &str) -> Option<&'static red4ext_abi::function::Property> {
    let p = class_property_cached(class, name);
    if p.is_none() {
        crate::audit::once(crate::audit::key(&[0x5350, class.class_name().0, CName::hashed(name).0]), || {
            format!("property {}.{name}: no such property (from {})", class.class_name().text(), crate::audit::callers())
        });
    }
    p
}

/// As [`property`], only when the property's type is of RTTI kind `kind` (red4ext_abi::rtti::RttiKind as u8: a handle
/// 9, a struct or class value 2): what is read there is then what it is.
///
/// # Safety
/// As [`property`].
pub unsafe fn property_of_kind(object: *mut c_void, name: &str, kind: u8) -> Option<*mut c_void> {
    // SAFETY: the caller's live object.
    let p = class_property(unsafe { object_class(object) }?, name)?;
    // SAFETY: the property's own type.
    let ty = unsafe { p.ty.as_ref() }?;
    // SAFETY: as in `property`.
    (type_info(ty).kind == kind).then(|| unsafe { p.value_ptr::<c_void>(object) })
}

/// `object:name()` for a function returning a Bool.
///
/// # Safety
/// As [`call`].
pub unsafe fn call_bool(object: *mut c_void, name: &str) -> Option<bool> {
    let mut value = 0u64;
    // SAFETY: an 8-byte slot for the Bool.
    unsafe { resolve_for(object, name, &[]) }
        .is_some_and(|t| unsafe { run_target(object, t, &[], Some((&mut value as *mut u64).cast())) })
        .then_some(value as u8 != 0)
}

/// `object:name()` for a function returning a Float.
///
/// # Safety
/// As [`call`].
pub unsafe fn call_float(object: *mut c_void, name: &str) -> Option<f32> {
    let mut value = 0u64;
    // SAFETY: an 8-byte slot for the Float.
    unsafe { resolve_for(object, name, &[]) }
        .is_some_and(|t| unsafe { run_target(object, t, &[], Some((&mut value as *mut u64).cast())) })
        .then_some(f32::from_bits(value as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use red4ext_abi::function::Property;

    /// mapping_of as it was before it stopped collecting the given parameters: the oracle the one-pass count is held to.
    fn mapping_of_collected(params: &Params, count: usize) -> Option<Mapping> {
        if params.len() >= count && params[count..].iter().all(|&p| param(p).is_some_and(is_optional)) {
            return Some(Mapping::Explicit);
        }
        let given: Vec<&Property> = params.iter().filter_map(|&p| param(p)).filter(|p| !is_out(p) && !is_game_instance(p)).collect();
        (given.len() < params.len() && given.len() >= count && given[count..].iter().all(|p| is_optional(p))).then_some(Mapping::Cet)
    }

    /// A parameter of no type (is_game_instance reads none: no engine needed) with `flags`, kept for the test's life.
    fn prop(flags: u64) -> *mut Property {
        Box::leak(Box::new(Property {
            ty: core::ptr::null_mut(),
            name: CName(0),
            group: CName(0),
            parent: core::ptr::null_mut(),
            value_offset: 0,
            flags,
        }))
    }

    #[test]
    fn mapping_of_matches_the_collecting_one() {
        use red4ext_abi::function::property_flags::{IS_OPTIONAL, IS_OUT};
        // each parameter: a null entry, a plain one, optional, out, optional out
        let kinds: [Option<u64>; 5] = [None, Some(0), Some(IS_OPTIONAL), Some(IS_OUT), Some(IS_OUT | IS_OPTIONAL)];
        let mut checked = 0;
        for len in 0..=5usize {
            for mut code in 0..kinds.len().pow(len as u32) {
                let params: Vec<*mut Property> = (0..len)
                    .map(|_| {
                        let k = kinds[code % kinds.len()];
                        code /= kinds.len();
                        k.map_or(core::ptr::null_mut(), prop)
                    })
                    .collect();
                for count in 0..=len + 1 {
                    assert!(mapping_of(&params, count) == mapping_of_collected(&params, count), "len {len} count {count}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 10_000);
    }

    #[test]
    fn filled_params_are_the_given_ones_under_cet() {
        use red4ext_abi::function::property_flags::{IS_OPTIONAL, IS_OUT};
        let params = [prop(0), core::ptr::null_mut(), prop(IS_OUT), prop(IS_OPTIONAL)];
        assert_eq!(filled_params(&params, Mapping::Explicit).count(), 3);
        let cet: Vec<*const Property> = filled_params(&params, Mapping::Cet).map(|p| p as *const Property).collect();
        assert_eq!(cet, vec![params[0] as *const Property, params[3] as *const Property]);
    }
}
