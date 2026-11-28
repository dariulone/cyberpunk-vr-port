//! The "screen" development command: the devices among the loaded world screens' owners (their ink game controllers),
//! nearest first, and the player put before one of them, facing its screen -- so a test walks up to a computer, a
//! terminal or a vending machine as a player would, then uses it with the pad.
//!
//!   screen <class> [n]     the n-th nearest (0 = nearest) owner that is a <class> (e.g. Computer, Terminal,
//!                          VendingMachine, Device); every one found is logged with its class and distance
use crate::script_call::{call_handle, method, Value};
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;

fn is_a(o: &Handle, class: &str) -> bool {
    // SAFETY: the caller's live object, held.
    unsafe { method::<bool>(o.instance, "IsA", &[Value::U64(CName::hashed(class).0)]) }.unwrap_or(false)
}
fn h(o: &Handle, name: &str) -> Handle {
    // SAFETY: as above.
    unsafe { call_handle(o.instance, name, &[]) }.unwrap_or_else(Handle::null)
}
fn v3(o: &Handle, name: &str) -> Option<[f64; 3]> {
    // SAFETY: as above.
    unsafe { method::<[f32; 4]>(o.instance, name, &[]) }.map(|v| [f64::from(v[0]), f64::from(v[1]), f64::from(v[2])])
}
fn class_text(o: &Handle) -> String {
    // SAFETY: as above.
    unsafe { red4ext_abi::rtti::object_class(o.instance) }.map(|c| c.class_name().text().to_string()).unwrap_or_default()
}
/// The centre of the owner's first world widget (its screen), else the owner's position.
fn screen_centre(owner: &Handle) -> Option<[f64; 3]> {
    for c in crate::engine_objects::entity_components_of(owner, CName::hashed("WorldWidgetComponent")) {
        // SAFETY: the component, held.
        if let Some(m) = unsafe { method::<[[f32; 4]; 4]>(c.instance, "GetLocalToWorld", &[]) } {
            return Some([f64::from(m[3][0]), f64::from(m[3][1]), f64::from(m[3][2])]);
        }
    }
    v3(owner, "GetWorldPosition")
}

/// The player's place and yaw (degrees, 0 = +Y, positive to the left) before the chosen screen, or why there is none.
pub(super) fn place(args: &str) -> Result<([f32; 3], f32), String> {
    let mut it = args.split_whitespace();
    let class = it.next().unwrap_or("Computer").to_string();
    let pick: usize = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let pl = super::belt::player();
    let me = v3(&pl, "GetWorldPosition").ok_or("no player")?;
    let mut found: Vec<(f64, Handle, String)> = Vec::new();
    let mut seen = Vec::new();
    for controller in crate::engine_objects::ink_world_controller_handles() {
        if controller.is_null() || !is_a(&controller, "DeviceInkGameControllerBase") {
            continue;
        }
        let owner = h(&controller, "GetOwnerEntity");
        if owner.is_null() || !is_a(&owner, &class) {
            continue;
        }
        // SAFETY: the owner, held.
        let id = unsafe { method::<u64>(owner.instance, "GetEntityID", &[]) }.unwrap_or(0);
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        let Some(p) = v3(&owner, "GetWorldPosition") else { continue };
        let d = ((p[0] - me[0]).powi(2) + (p[1] - me[1]).powi(2) + (p[2] - me[2]).powi(2)).sqrt();
        found.push((d, owner, class_text(&controller)));
    }
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (d, owner, controller) in found.iter().take(16) {
        let p = v3(owner, "GetWorldPosition").unwrap_or([0.0; 3]);
        cvr_host::log!("[dev] screen: {} ({controller}) {d:.1} m at ({:.2}, {:.2}, {:.2})\n", class_text(owner), p[0], p[1], p[2]);
    }
    let (_, owner, _) = found.get(pick).ok_or_else(|| format!("{} {class} screen(s) loaded, none at {pick}", found.len()))?;
    let base = v3(owner, "GetWorldPosition").ok_or("no owner position")?;
    let screen = screen_centre(owner).unwrap_or(base);
    let f = v3(owner, "GetWorldForward").unwrap_or([0.0, 1.0, 0.0]);
    let fl = (f[0] * f[0] + f[1] * f[1]).sqrt().max(1e-6);
    // 0.75 m out from the screen along the device's forward, on the device's floor; facing the screen
    let at = [screen[0] + f[0] / fl * 0.75, screen[1] + f[1] / fl * 0.75, base[2] + 0.05];
    let dir = [screen[0] - at[0], screen[1] - at[1]];
    let yaw = (-dir[0]).atan2(dir[1]).to_degrees();
    cvr_host::log!(
        "[dev] screen: before {} at ({:.2}, {:.2}, {:.2}), screen centre ({:.2}, {:.2}, {:.2}), yaw {yaw:.0}\n",
        class_text(owner),
        at[0],
        at[1],
        at[2],
        screen[0],
        screen[1],
        screen[2]
    );
    Ok(([at[0] as f32, at[1] as f32, at[2] as f32], yaw as f32))
}
