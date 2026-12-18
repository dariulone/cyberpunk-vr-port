//! Native VR Mod Settings drawn directly in our full-window VR menu (`section == Some("mod_settings")`).
//!
//! Unified native VR support for all three Cyberpunk 2077 mod-settings ecosystems:
//! 1. **Mod Settings** (`red4ext/plugins/mod_settings`): queried and mutated directly through RED4ext RTTI
//!    (`ModSettings.GetMods/GetCategories/GetVars/AcceptChanges/RejectChanges/RestoreDefaults` + all 7 `ModConfigVar*`
//!    types, including `ModConfigVarString`, dynamic visibility dependencies, `user.ini` persistence, and live
//!    `ScriptableSystem` listener sync) — works even without Cyber Engine Tweaks installed.
//! 2. **MCM (Mod Configuration Menu)** (`ModConfigurationMenuAPI` v2, including direct MCM v2 providers, Native
//!    Settings bridge, and RCF bridge) — bridged in-memory via our global RTTI natives (`VRModSettingsPoll` /
//!    `VRModSettingsSubmit`) and a tiny self-contained CET Lua bridge (`CyberpunkVRPort_ModSettingsBridge/init.lua`).
//! 3. **Native Settings UI** (`nativeSettings`) — accessed via MCM or directly through the same CET Lua bridge
//!    (supporting sparse `options`/`keys`, all 7 option types, live `setOption` callbacks, button callbacks,
//!    `restoreDefaultsCallback`, and `closedCallback` persistence).
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, A};
use super::lobby_scroll::{Style, View};
use super::lobby_spawn::V3;
use super::menu_bits::ViewRef;
use super::menu_core::*;
use super::menu_data as d;
use super::menu_ink as k;
use super::menu_locale as loc;
use super::menu_rt::*;
use super::menu_settings as sd;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

// ---- Full-window canvas geometry (inside m.layer_panel, 3200 x 1600)
const WX: f64 = 64.0;
const WY: f64 = 20.0;
const WW: f64 = CW - 2.0 * WX; // 3072
const WH: f64 = CH - 2.0 * WY; // 1560

const TITLE_Y: f64 = 14.0;
const TITLE_H: f64 = 64.0;

const BODY_Y: f64 = 96.0;
const MOD_X: f64 = 24.0;
const MOD_W: f64 = 560.0;
const SET_X: f64 = MOD_X + MOD_W + 22.0; // 606
const SET_W: f64 = 1720.0;
const DESC_X: f64 = SET_X + SET_W + 22.0; // 2348
const DESC_W: f64 = WW - DESC_X - 24.0; // 700

const VIEW_H: f64 = 1220.0;
const ARROW_Y: f64 = BODY_Y + VIEW_H + 10.0;
const ARROW_H_MS: f64 = 52.0;
const DESC_H: f64 = VIEW_H + 10.0 + ARROW_H_MS; // 1282
const BAR_Y: f64 = ARROW_Y + ARROW_H_MS + 16.0; // 1394

const RH: f64 = 88.0;
const RH_SMALL: f64 = 74.0;
const RH_HEAD: f64 = 76.0;
const RH_MOD: f64 = 82.0;
const GAP: f64 = 8.0;
const FS_LABEL: f64 = 32.0;
const FS_VALUE: f64 = 30.0;
const FS_DESC: f64 = 27.0;
const SOFT: [f64; 3] = [1.0, 0.80, 0.75];
const ATLAS_HUD_HINTS: &str = "vrport\\ui\\vr_hud_hints.inkatlas";

const BTN_A: u16 = 0x1000;
const BTN_B: u16 = 0x2000;
const BTN_X: u16 = 0x4000;
const BTN_Y: u16 = 0x8000;
const BTN_LB: u16 = 0x0100;
const BTN_RB: u16 = 0x0200;

// ---- Self-contained CET Lua bridge (zero `require` calls -> immune to CET module-loader quirks)
const CET_BRIDGE_LUA: &str = r###"-- CyberpunkVRPort VR Mod Settings Bridge (auto-managed by CyberpunkVRPort)
-- Bridges Native Settings UI and MCM (ModConfigurationMenuAPI v2) to the native VR Menu
-- via global RTTI natives Game.VRModSettingsPoll() and Game.VRModSettingsSubmit(json).
-- Zero overhead when the VR Mod Settings page is closed.

local bridge = {
    version = 1,
    activeMcmMod = nil,
    activeNsuiTab = nil,
    nsuiRefs = {},
}

local function sortedNumericKeys(tbl)
    local keys = {}
    if type(tbl) ~= "table" then return keys end
    for k, v in pairs(tbl) do
        if type(k) == "number" and v ~= nil then
            keys[#keys + 1] = k
        end
    end
    table.sort(keys)
    return keys
end

local function orderedNsuiOptions(tbl)
    local out = {}
    for _, k in ipairs(sortedNumericKeys(tbl)) do
        local opt = tbl[k]
        if type(opt) == "table" then
            out[#out + 1] = { idx = k, opt = opt }
        end
    end
    return out
end

local function orderedNsuiSubcategories(tab)
    local out = {}
    local seen = {}
    if type(tab) ~= "table" or type(tab.subcategories) ~= "table" then return out end
    for _, k in ipairs(sortedNumericKeys(tab.keys)) do
        local subKey = tab.keys[k]
        if type(subKey) == "string" and not seen[subKey] and type(tab.subcategories[subKey]) == "table" then
            seen[subKey] = true
            out[#out + 1] = { key = subKey, sub = tab.subcategories[subKey] }
        end
    end
    local extra = {}
    for subKey, sub in pairs(tab.subcategories) do
        if type(subKey) == "string" and not seen[subKey] and type(sub) == "table" then
            extra[#extra + 1] = subKey
        end
    end
    table.sort(extra)
    for _, subKey in ipairs(extra) do
        out[#out + 1] = { key = subKey, sub = tab.subcategories[subKey] }
    end
    return out
end

local function getMcmApi()
    local ok, api = pcall(GetMod, "ModConfigurationMenuAPI")
    if ok and type(api) == "table" and type(api.listMods) == "function" then
        return api
    end
    return nil
end

local function getNsui()
    local ok, ns = pcall(GetMod, "nativeSettings")
    if ok and type(ns) == "table" and type(ns.data) == "table" then
        return ns
    end
    return nil
end

local function safeStr(v)
    if v == nil then return "" end
    if type(v) == "string" then return v end
    return tostring(v)
end

local function mapNsuiOption(tabPath, subKey, idx, opt)
    local oid = (subKey ~= "" and (tabPath .. "/" .. subKey .. "#" .. tostring(idx)) or (tabPath .. "#" .. tostring(idx)))
    bridge.nsuiRefs[oid] = { tabPath = tabPath, subKey = subKey, opt = opt }
    local t = safeStr(opt.type)
    local row = {
        id = oid,
        label = safeStr(opt.label),
        desc = safeStr(opt.desc),
        disabled = false,
        supported = true,
    }
    if t == "switch" then
        row.kind = "bool"
        row.bool_val = opt.state == true
        if opt.defaultValue ~= nil then row.default_bool = opt.defaultValue == true end
    elseif t == "rangeInt" then
        row.kind = "int"
        row.num_val = tonumber(opt.currentValue) or 0
        row.num_min = tonumber(opt.min) or 0
        row.num_max = tonumber(opt.max) or 100
        row.num_step = math.max(1, tonumber(opt.step) or 1)
        if opt.defaultValue ~= nil then row.default_num = tonumber(opt.defaultValue) end
    elseif t == "rangeFloat" then
        row.kind = "float"
        row.num_val = tonumber(opt.currentValue) or 0.0
        row.num_min = tonumber(opt.min) or 0.0
        row.num_max = tonumber(opt.max) or 1.0
        row.num_step = tonumber(opt.step) or 0.1
        row.format = safeStr(opt.format)
        if opt.defaultValue ~= nil then row.default_num = tonumber(opt.defaultValue) end
    elseif t == "selectorString" then
        row.kind = "list"
        local elems = {}
        if type(opt.elements) == "table" then
            for _, k in ipairs(sortedNumericKeys(opt.elements)) do
                elems[#elems + 1] = safeStr(opt.elements[k])
            end
        end
        row.elements = elems
        local cur = math.floor(tonumber(opt.selectedElementIndex) or 1)
        row.list_idx = math.max(0, cur - 1)
        if opt.defaultValue ~= nil then
            row.default_idx = math.max(0, math.floor(tonumber(opt.defaultValue) or 1) - 1)
        end
    elseif t == "keyBinding" then
        row.kind = "key"
        row.str_val = safeStr(opt.value)
        row.default_str = safeStr(opt.defaultValue)
        row.is_hold = opt.isHold == true
    elseif t == "button" then
        row.kind = "action"
        row.button_text = safeStr(opt.buttonText)
        if row.button_text == "" then row.button_text = "RUN" end
    else
        row.kind = "info"
        row.supported = false
        row.str_val = t ~= "" and t or "custom"
    end
    return row
end

local function buildNsuiSchema(ns, tabPath)
    bridge.nsuiRefs = {}
    local tab = ns and ns.data and ns.data[tabPath]
    if type(tab) ~= "table" then
        return nil, "tab not found: " .. safeStr(tabPath)
    end
    local cats = {}
    local direct = {}
    for _, item in ipairs(orderedNsuiOptions(tab.options)) do
        direct[#direct + 1] = mapNsuiOption(tabPath, "", item.idx, item.opt)
    end
    if #direct > 0 then
        cats[#cats + 1] = { id = "", label = "", settings = direct }
    end
    for _, entry in ipairs(orderedNsuiSubcategories(tab)) do
        local sub = entry.sub
        local rows = {}
        for _, item in ipairs(orderedNsuiOptions(sub.options)) do
            rows[#rows + 1] = mapNsuiOption(tabPath, entry.key, item.idx, item.opt)
        end
        if #rows > 0 then
            cats[#cats + 1] = {
                id = entry.key,
                label = safeStr(sub.label) ~= "" and safeStr(sub.label) or entry.key,
                settings = rows,
            }
        end
    end
    return {
        kind = "schema",
        source = "nsui",
        mod_key = tabPath,
        mod_name = safeStr(tab.label) ~= "" and safeStr(tab.label) or tabPath,
        has_drafts = false,
        can_defaults = true,
        categories = cats,
    }, nil
end

local function mapMcmSetting(api, st)
    local t = safeStr(st.type)
    local cur = st.value
    local okVal, draftVal = pcall(api.getValue, st.id)
    if okVal and draftVal ~= nil then cur = draftVal end
    local row = {
        id = safeStr(st.id),
        label = safeStr(st.label),
        desc = safeStr(st.description),
        disabled = st.disabled == true,
        supported = st.supported ~= false,
        unsupported_reason = safeStr(st.unsupportedReason),
    }
    if t == "bool" then
        row.kind = "bool"
        row.bool_val = cur == true
        if st.defaultValue ~= nil then row.default_bool = st.defaultValue == true end
    elseif t == "int" then
        row.kind = "int"
        row.num_val = tonumber(cur) or 0
        row.num_min = tonumber(st.min) or 0
        row.num_max = tonumber(st.max) or 100
        row.num_step = math.max(1, tonumber(st.step) or 1)
        if st.defaultValue ~= nil then row.default_num = tonumber(st.defaultValue) end
    elseif t == "float" then
        row.kind = "float"
        row.num_val = tonumber(cur) or 0.0
        row.num_min = tonumber(st.min) or 0.0
        row.num_max = tonumber(st.max) or 1.0
        row.num_step = tonumber(st.step) or 0.1
        row.format = safeStr(st.format)
        if st.defaultValue ~= nil then row.default_num = tonumber(st.defaultValue) end
    elseif t == "select" then
        row.kind = "list"
        local elems = {}
        if type(st.elements) == "table" then
            for _, k in ipairs(sortedNumericKeys(st.elements)) do
                elems[#elems + 1] = safeStr(st.elements[k])
            end
        end
        row.elements = elems
        local idx1 = math.floor(tonumber(cur) or 1)
        row.list_idx = math.max(0, idx1 - 1)
        if st.defaultValue ~= nil then
            row.default_idx = math.max(0, math.floor(tonumber(st.defaultValue) or 1) - 1)
        end
    elseif t == "key" then
        row.kind = "key"
        row.str_val = safeStr(cur)
        row.default_str = safeStr(st.defaultValue)
        row.is_hold = st.isHold == true
    elseif t == "action" then
        row.kind = "action"
        row.button_text = safeStr(st.buttonText)
        if row.button_text == "" then row.button_text = safeStr(st.label) end
    elseif t == "string" or t == "name" then
        row.kind = "string"
        row.str_val = safeStr(cur)
        row.default_str = safeStr(st.defaultValue)
    else
        row.kind = "info"
        row.str_val = safeStr(st.presentationKind ~= nil and st.presentationKind or cur)
    end
    return row
end

local function buildMcmSchema(api, modKey)
    local mod, err = api.openMod(modKey)
    if not mod then
        return nil, safeStr(err)
    end
    bridge.activeMcmMod = modKey
    local rawCats = api.listCategories(modKey) or {}
    local cats = {}
    for _, cat in ipairs(rawCats) do
        local rows = {}
        if type(cat.settings) == "table" then
            for _, st in ipairs(cat.settings) do
                rows[#rows + 1] = mapMcmSetting(api, st)
            end
        end
        if #rows > 0 then
            cats[#cats + 1] = {
                id = safeStr(cat.key or cat.id),
                label = safeStr(cat.name),
                settings = rows,
            }
        end
    end
    local hasDrafts = false
    local okD, dVal = pcall(api.hasDrafts, modKey)
    if okD and dVal == true then hasDrafts = true end
    return {
        kind = "schema",
        source = "mcm",
        provider = safeStr(mod.providerShortName or mod.provider),
        mod_key = modKey,
        mod_name = safeStr(mod.name),
        mod_desc = safeStr(mod.description),
        has_drafts = hasDrafts,
        can_defaults = true,
        categories = cats,
    }, nil
end

local function handleRefresh(req)
    local skipMs = req.skip_ms == true
    local api = getMcmApi()
    local ns = getNsui()
    local mods = {}
    local coveredNsui = {}
    local mcmProviders = {}

    if api then
        pcall(api.prepareProviders, "vr_menu")
        pcall(api.refreshIndex)
        local okP, provs = pcall(api.listProviders)
        if okP and type(provs) == "table" then
            for _, p in ipairs(provs) do
                mcmProviders[#mcmProviders + 1] = {
                    id = safeStr(p.id),
                    name = safeStr(p.shortName or p.name),
                    available = p.available == true,
                    mods = tonumber(p.mods) or 0,
                }
            end
        end
        local okM, list = pcall(api.listMods)
        if okM and type(list) == "table" then
            for _, m in ipairs(list) do
                local pid = safeStr(m.provider)
                if not (skipMs and pid == "ms") then
                    local badge = safeStr(m.providerShortName)
                    if badge == "" then badge = string.upper(pid) end
                    mods[#mods + 1] = {
                        source = "mcm",
                        key = safeStr(m.key),
                        name = safeStr(m.name),
                        desc = safeStr(m.description),
                        badge = badge,
                    }
                    if pid == "cet" and type(m.id) == "string" then
                        coveredNsui[m.id] = true
                    end
                end
            end
        end
    end

    if ns and type(ns.data) == "table" then
        local tabKeys = {}
        for k, v in pairs(ns.data) do
            if type(k) == "string" and k ~= "noMod" and type(v) == "table" and not coveredNsui[k] then
                tabKeys[#tabKeys + 1] = k
            end
        end
        table.sort(tabKeys)
        for _, tabPath in ipairs(tabKeys) do
            local tab = ns.data[tabPath]
            local lbl = safeStr(tab.label)
            if lbl == "" then lbl = tabPath end
            mods[#mods + 1] = {
                source = "nsui",
                key = tabPath,
                name = lbl,
                desc = "",
                badge = "NSUI",
            }
        end
    end

    return {
        kind = "index",
        has_mcm = api ~= nil,
        has_nsui = ns ~= nil,
        providers = mcmProviders,
        mods = mods,
    }
end

local function closeActiveNsui(ns)
    if bridge.activeNsuiTab and ns and ns.data then
        local tab = ns.data[bridge.activeNsuiTab]
        if type(tab) == "table" and type(tab.closedCallback) == "function" then
            pcall(tab.closedCallback)
        end
    end
    bridge.activeNsuiTab = nil
end

local function handleCommand(raw)
    local okDec, req = pcall(json.decode, raw)
    if not okDec or type(req) ~= "table" then
        return { kind = "error", error = "invalid json command" }
    end
    local op = req.op
    local api = getMcmApi()
    local ns = getNsui()

    if op == "refresh" then
        return handleRefresh(req)
    elseif op == "open" then
        closeActiveNsui(ns)
        if req.source == "mcm" and api then
            local schema, err = buildMcmSchema(api, req.key)
            if schema then return schema end
            return { kind = "error", error = safeStr(err) }
        elseif req.source == "nsui" and ns then
            bridge.activeNsuiTab = req.key
            local schema, err = buildNsuiSchema(ns, req.key)
            if schema then return schema end
            return { kind = "error", error = safeStr(err) }
        end
        return { kind = "error", error = "framework unavailable" }
    elseif op == "set" then
        if req.source == "mcm" and api then
            local val = req.value
            if req.value_kind == "list" then
                val = math.floor(tonumber(val) or 0) + 1
            end
            local okSet, errSet = api.setDraft(req.id, val)
            if not okSet then
                return { kind = "error", error = safeStr(errSet) }
            end
            if req.auto_apply == true then
                local okApp, errApp = api.apply(req.mod)
                if not okApp then
                    local schema = buildMcmSchema(api, req.mod)
                    if schema then
                        schema.error = safeStr(errApp)
                        return schema
                    end
                    return { kind = "error", error = safeStr(errApp) }
                end
            end
            local schema, err = buildMcmSchema(api, req.mod)
            if schema then return schema end
            return { kind = "error", error = safeStr(err) }
        elseif req.source == "nsui" and ns then
            local ref = bridge.nsuiRefs[req.id]
            if not ref or not ref.opt then
                local schema, err = buildNsuiSchema(ns, req.mod)
                if schema then
                    schema.error = "option expired; refreshed"
                    return schema
                end
                return { kind = "error", error = safeStr(err) }
            end
            local val = req.value
            if req.value_kind == "list" then
                val = math.floor(tonumber(val) or 0) + 1
            end
            local prevFrom = ns.fromMods
            local prevTab = ns.currentTabPath
            ns.fromMods = true
            ns.currentTabPath = req.mod
            local okSet, errSet = pcall(ns.setOption, ref.opt, val)
            ns.fromMods = prevFrom
            ns.currentTabPath = prevTab
            local schema, err = buildNsuiSchema(ns, req.mod)
            if schema then
                if not okSet then schema.error = safeStr(errSet) end
                return schema
            end
            return { kind = "error", error = safeStr(errSet or err) }
        end
        return { kind = "error", error = "framework unavailable" }
    elseif op == "action" then
        if req.source == "mcm" and api then
            local okAct, errAct = api.invokeAction(req.id)
            local schema, err = buildMcmSchema(api, req.mod)
            if schema then
                if not okAct then schema.error = safeStr(errAct) end
                return schema
            end
            return { kind = "error", error = safeStr(errAct or err) }
        elseif req.source == "nsui" and ns then
            local ref = bridge.nsuiRefs[req.id]
            if ref and ref.opt and type(ref.opt.callback) == "function" then
                local prevFrom = ns.fromMods
                local prevTab = ns.currentTabPath
                ns.fromMods = true
                ns.currentTabPath = req.mod
                local okCb, errCb = pcall(ref.opt.callback)
                ns.fromMods = prevFrom
                ns.currentTabPath = prevTab
                local schema, err = buildNsuiSchema(ns, req.mod)
                if schema then
                    if not okCb then schema.error = safeStr(errCb) end
                    return schema
                end
                return { kind = "error", error = safeStr(errCb or err) }
            end
            return { kind = "error", error = "action callback not found" }
        end
        return { kind = "error", error = "framework unavailable" }
    elseif op == "apply" then
        if req.source == "mcm" and api then
            local okApp, errApp = api.apply(req.mod)
            local schema, err = buildMcmSchema(api, req.mod)
            if schema then
                if not okApp then schema.error = safeStr(errApp) end
                return schema
            end
            return { kind = "error", error = safeStr(errApp or err) }
        end
        return { kind = "ok" }
    elseif op == "revert" then
        if req.source == "mcm" and api then
            pcall(api.revert, req.mod)
            local schema, err = buildMcmSchema(api, req.mod)
            if schema then return schema end
            return { kind = "error", error = safeStr(err) }
        end
        return { kind = "ok" }
    elseif op == "defaults" then
        if req.source == "mcm" and api then
            pcall(api.setModDraftsToDefaults, req.mod)
            local okApp, errApp = api.apply(req.mod)
            local schema, err = buildMcmSchema(api, req.mod)
            if schema then
                if not okApp then schema.error = safeStr(errApp) end
                return schema
            end
            return { kind = "error", error = safeStr(errApp or err) }
        elseif req.source == "nsui" and ns then
            local tab = ns.data[req.mod]
            if type(tab) == "table" then
                local prevFrom = ns.fromMods
                local prevTab = ns.currentTabPath
                ns.fromMods = true
                ns.currentTabPath = req.mod
                if type(tab.restoreDefaultsCallback) == "function" then
                    pcall(tab.restoreDefaultsCallback)
                end
                if tab.overrideNativeRestoreDefaults ~= true then
                    for _, item in ipairs(orderedNsuiOptions(tab.options)) do
                        if item.opt.defaultValue ~= nil then
                            pcall(ns.setOption, item.opt, item.opt.defaultValue)
                        end
                    end
                    for _, entry in ipairs(orderedNsuiSubcategories(tab)) do
                        for _, item in ipairs(orderedNsuiOptions(entry.sub.options)) do
                            if item.opt.defaultValue ~= nil then
                                pcall(ns.setOption, item.opt, item.opt.defaultValue)
                            end
                        end
                    end
                end
                ns.fromMods = prevFrom
                ns.currentTabPath = prevTab
            end
            local schema, err = buildNsuiSchema(ns, req.mod)
            if schema then return schema end
            return { kind = "error", error = safeStr(err) }
        end
        return { kind = "error", error = "framework unavailable" }
    elseif op == "close" then
        closeActiveNsui(ns)
        if bridge.activeMcmMod and api then
            pcall(api.closeMod)
            bridge.activeMcmMod = nil
        end
        return { kind = "closed" }
    end
    return { kind = "error", error = "unknown op: " .. safeStr(op) }
end

registerForEvent("onInit", function()
    print("[CyberpunkVRPort] VR Mod Settings CET bridge ready")
end)

registerForEvent("onUpdate", function()
    if type(Game) ~= "table" and type(Game) ~= "userdata" then return end
    local okPoll, raw = pcall(function() return Game.VRModSettingsPoll() end)
    if not okPoll or type(raw) ~= "string" or raw == "" then return end
    local okRun, resp = pcall(handleCommand, raw)
    if not okRun then
        resp = { kind = "error", error = safeStr(resp) }
    end
    local okEnc, encoded = pcall(json.encode, resp)
    if okEnc and type(encoded) == "string" then
        pcall(function() Game.VRModSettingsSubmit(encoded) end)
    end
end)

return bridge
"###;

/// Auto-deploy or update our self-contained CET Lua bridge when Cyber Engine Tweaks is installed.
pub(crate) fn ensure_cet_bridge() {
    let Some(root) = cvr_host::paths::game_root() else { return };
    let cet_mods = root.join("bin").join("x64").join("plugins").join("cyber_engine_tweaks").join("mods");
    if !cet_mods.is_dir() {
        return;
    }
    let dir = cet_mods.join("CyberpunkVRPort_ModSettingsBridge");
    let init = dir.join("init.lua");
    if std::fs::read_to_string(&init).ok().as_deref() == Some(CET_BRIDGE_LUA) {
        return;
    }
    if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&init, CET_BRIDGE_LUA).is_ok() {
        cvr_host::log!("[VRModSettings] synced CET bridge at {}\n", init.display());
    }
}

// ---- In-memory RTTI <-> CET Bridge queues (zero overhead when idle!)
static BRIDGE_HAS_CMD: AtomicBool = AtomicBool::new(false);
static BRIDGE_SEEN: AtomicBool = AtomicBool::new(false);

struct BridgeQueues {
    to_cet: VecDeque<String>,
    from_cet: VecDeque<String>,
}

static BRIDGE: Mutex<BridgeQueues> = Mutex::new(BridgeQueues {
    to_cet: VecDeque::new(),
    from_cet: VecDeque::new(),
});

fn bridge_lock() -> std::sync::MutexGuard<'static, BridgeQueues> {
    BRIDGE.lock().unwrap_or_else(|p| p.into_inner())
}

fn push_bridge_cmd(cmd: serde_json::Value) {
    if let Ok(s) = serde_json::to_string(&cmd) {
        let mut q = bridge_lock();
        if q.to_cet.len() > 64 {
            q.to_cet.pop_front();
        }
        q.to_cet.push_back(s);
        BRIDGE_HAS_CMD.store(true, Ordering::Release);
    }
}

/// Called by CET Lua bridge onUpdate via `Game.VRModSettingsPoll() -> String`.
pub(in crate::mechanics) fn bridge_poll() -> String {
    BRIDGE_SEEN.store(true, Ordering::Relaxed);
    if !BRIDGE_HAS_CMD.load(Ordering::Acquire) {
        return String::new();
    }
    let mut q = bridge_lock();
    let out = q.to_cet.pop_front().unwrap_or_default();
    if q.to_cet.is_empty() {
        BRIDGE_HAS_CMD.store(false, Ordering::Release);
    }
    out
}

/// Called by CET Lua bridge via `Game.VRModSettingsSubmit(payload: String) -> Bool`.
pub(in crate::mechanics) fn bridge_submit(payload: &str) -> bool {
    BRIDGE_SEEN.store(true, Ordering::Relaxed);
    if payload.is_empty() {
        return false;
    }
    let mut q = bridge_lock();
    if q.from_cet.len() > 64 {
        q.from_cet.pop_front();
    }
    q.from_cet.push_back(payload.to_string());
    true
}

// ---- Data model shared across Mod Settings (RTTI), MCM, and Native Settings UI
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModSource {
    ModSettings,
    Mcm,
    Nsui,
}

impl ModSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::ModSettings => "ms",
            Self::Mcm => "mcm",
            Self::Nsui => "nsui",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ModEntry {
    source: ModSource,
    /// For ModSettings: raw CName text; for MCM: "<provider>:<id>"; for NSUI: tabPath.
    key: String,
    /// CName hash for ModSettings RTTI calls (0 for CET sources).
    cname_hash: u64,
    name: String,
    desc: String,
    badge: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OptionKind {
    Bool,
    Int,
    Float,
    List,
    Action,
    KeyBinding,
    StringVal,
    Info,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Policy {
    Immediate,
    ConfirmationRequired,
    RestartRequired,
    LoadLastCheckpoint,
}

impl Policy {
    fn from_raw(v: f64) -> Self {
        let i = v.round() as i64;
        if i == ev("ConfigVarUpdatePolicy", "ConfirmationRequired").round() as i64 {
            Self::ConfirmationRequired
        } else if i == ev("ConfigVarUpdatePolicy", "RestartRequired").round() as i64 {
            Self::RestartRequired
        } else if i == ev("ConfigVarUpdatePolicy", "LoadLastCheckpointRequired").round() as i64 {
            Self::LoadLastCheckpoint
        } else {
            Self::Immediate
        }
    }
}

#[derive(Clone, Debug)]
struct SettingEntry {
    id: String,
    source: ModSource,
    mod_key: String,
    mod_hash: u64,
    cat_hash: u64,
    group_path: String,
    var_hash: u64,
    category_label: String,
    label: String,
    description: String,
    warning: String,
    kind: OptionKind,
    policy: Policy,
    disabled: bool,
    modified_sym: &'static str,
    bool_val: bool,
    num_val: f64,
    num_min: f64,
    num_max: f64,
    num_step: f64,
    format_hint: String,
    list_idx: usize,
    list_labels: Vec<String>,
    button_text: String,
    value_text: String,
    default_text: String,
}

#[derive(Clone, Debug)]
struct CategoryBlock {
    id: String,
    label: String,
    settings: Vec<SettingEntry>,
}

#[derive(Clone)]
enum ListRow {
    Category { id: String, label: String },
    Setting(SettingEntry),
}

#[derive(Clone, PartialEq, Eq)]
struct HoverInfo {
    mod_name: String,
    badge: String,
    category: String,
    label: String,
    value: String,
    default_val: String,
    description: String,
    warning: String,
    policy: Policy,
    disabled: bool,
    modified_sym: &'static str,
}

// ---- Cross-command shared state (dev_cmd -> live UI)
#[derive(Default)]
struct SharedModSettings {
    active: bool,
    time_paused: bool,
    has_ms_rtti: bool,
    has_cet_bridge: bool,
    has_mcm: bool,
    has_nsui: bool,
    mod_count: usize,
    active_mod_idx: usize,
    active_mod_name: String,
    row_count: usize,
    dirty: bool,
    last_error: String,
    pending_cmd: VecDeque<DevCmd>,
    last_dev_reply: String,
}

enum DevCmd {
    Refresh,
    SelectMod(String),
    Toggle(String),
    Set(String, String),
    Step(String, f64),
    Action(String),
    Apply,
    Reset,
    Defaults,
}

static MS_SHARED: Mutex<SharedModSettings> = Mutex::new(SharedModSettings {
    active: false,
    time_paused: false,
    has_ms_rtti: false,
    has_cet_bridge: false,
    has_mcm: false,
    has_nsui: false,
    mod_count: 0,
    active_mod_idx: 0,
    active_mod_name: String::new(),
    row_count: 0,
    dirty: false,
    last_error: String::new(),
    pending_cmd: VecDeque::new(),
    last_dev_reply: String::new(),
});

fn shared_lock() -> std::sync::MutexGuard<'static, SharedModSettings> {
    MS_SHARED.lock().unwrap_or_else(|p| p.into_inner())
}

// ---- Time freeze & localization helpers
fn pause_time(on: bool) {
    let ts = super::game_system("GetTimeSystem");
    let god = super::game_system("GetGodModeSystem");
    let pl = player();
    let eid = if !pl.is_null() { rt::call(&pl, "GetEntityID", &[]) } else { None };
    let invuln = ev("gameGodModeType", "Invulnerable");
    if on {
        if !ts.is_null() {
            rt::call(&ts, "SetTimeDilation", &[A::Name(cname("VRModSettings")), A::N(0.0)]);
        }
        if !god.is_null() {
            if let Some(id_val) = eid.as_ref() {
                rt::call(&god, "AddGodMode", &[A::P(id_val.as_ptr().cast()), A::N(invuln), A::Name(cname("VRModSettings"))]);
            }
        }
        shared_lock().time_paused = true;
    } else {
        if !ts.is_null() {
            rt::call(&ts, "UnsetTimeDilation", &[A::Name(cname("VRModSettings"))]);
        }
        if !god.is_null() {
            if let Some(id_val) = eid.as_ref() {
                rt::call(&god, "RemoveGodMode", &[A::P(id_val.as_ptr().cast()), A::N(invuln), A::Name(cname("VRModSettings"))]);
            }
        }
        shared_lock().time_paused = false;
    }
}

fn loc_cname(hash: u64) -> String {
    if hash == 0 || hash == cname("None") {
        return String::new();
    }
    let s = d::loc_name(hash);
    if !s.is_empty() {
        return s;
    }
    let raw = CName(hash).text();
    if raw.is_empty() || raw == "None" {
        return String::new();
    }
    let s2 = d::loc(raw);
    if !s2.is_empty() && s2 != raw {
        s2
    } else {
        raw.to_string()
    }
}

fn loc_key_or(key: &str, fallback: &str) -> String {
    let s = d::loc_key_text(key);
    if !s.is_empty() {
        return s;
    }
    let s2 = d::loc(key);
    if !s2.is_empty() && s2 != key {
        s2
    } else {
        fallback.to_string()
    }
}

fn loc_text_maybe(raw: &str) -> String {
    if raw.is_empty() || raw == "None" {
        return String::new();
    }
    if let Some(stripped) = raw.strip_prefix("LocKey#") {
        let s = d::loc(raw);
        if !s.is_empty() && s != raw {
            return s;
        }
        let s2 = d::loc_key_text(stripped);
        if !s2.is_empty() {
            return s2;
        }
    }
    let s = d::loc_key_text(raw);
    if !s.is_empty() {
        return s;
    }
    let s2 = d::loc(raw);
    if !s2.is_empty() && s2 != raw {
        return s2;
    }
    raw.to_string()
}

fn substitute_percent(template: &str, parts: &[String]) -> String {
    let mut text = template.to_string();
    for part in parts {
        if let Some(pos) = text.find('%') {
            text.replace_range(pos..pos + 1, part);
        }
    }
    text
}

fn format_float(v: f64, step: f64, fmt_hint: &str) -> String {
    // Honor printf-style precision hints like "%.2f" or "%.3f" from Native Settings UI / MCM.
    if let Some(dot) = fmt_hint.find('.') {
        let digits: String = fmt_hint[dot + 1..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(p) = digits.parse::<usize>() {
            let p = p.min(5);
            return format!("{v:.p$}");
        }
    }
    let s = step.abs();
    let has_frac = |mult: f64| ((s * mult) - (s * mult).round()).abs() > 1e-3;
    let p = if s < 0.0001 {
        5
    } else if s < 0.001 || has_frac(1000.0) {
        4
    } else if s < 0.01 || has_frac(100.0) {
        3
    } else if s < 0.1 || has_frac(10.0) {
        2
    } else if s < 0.999 || has_frac(1.0) {
        1
    } else {
        0
    };
    format!("{v:.p$}")
}

fn snap_value(raw: f64, lo: f64, hi: f64, step: f64, is_int: bool) -> f64 {
    let clamped = raw.clamp(lo, hi);
    if step <= 0.0 {
        return if is_int { clamped.round() } else { clamped };
    }
    let steps = ((clamped - lo) / step).round();
    let snapped = (lo + steps * step).clamp(lo, hi);
    if is_int {
        snapped.round()
    } else {
        (snapped * 100000.0).round() / 100000.0
    }
}

fn format_key(raw: &str) -> String {
    if raw.is_empty() || raw == "None" || raw == "IK_None" {
        return "—".to_string();
    }
    raw.strip_prefix("IK_").unwrap_or(raw).replace('_', " ")
}

// ---- Native RTTI backend for Mod Settings (`mod_settings.dll`)
fn has_mod_settings_rtti() -> bool {
    red4ext_abi::rtti::RttiSystem::get()
        .and_then(|r| r.get_class(CName::hashed("ModSettings")))
        .is_some()
}

fn static_cnames(class: &str, func: &str, args: &[A]) -> Vec<u64> {
    let Some(owned) = rt::static_call(class, func, args) else {
        return Vec::new();
    };
    // SAFETY: ModSettings.GetMods / GetCategories return array<CName> (DynArray<u64>).
    unsafe {
        let arr = &*(owned.as_ptr() as *const red4ext_abi::dynarray::DynArray<u64>);
        arr.as_slice().to_vec()
    }
}

fn static_handles(class: &str, func: &str, args: &[A]) -> Vec<Handle> {
    let Some(owned) = rt::static_call(class, func, args) else {
        return Vec::new();
    };
    // SAFETY: ModSettings.GetVars returns array<ref<ConfigVar>> (DynArray<Handle>).
    unsafe {
        let arr = &*(owned.as_ptr() as *const red4ext_abi::dynarray::DynArray<[usize; 2]>);
        arr.as_slice()
            .iter()
            .map(|e| (*(e as *const [usize; 2] as *const Handle)).clone())
            .filter(|h| !h.is_null())
            .collect()
    }
}

fn ms_changes_requested() -> bool {
    if !has_mod_settings_rtti() {
        return false;
    }
    let inst = so("ModSettings", "GetInstance", &[]);
    if inst.is_null() {
        return false;
    }
    rt::field(&inst, "changesRequested").is_some_and(|v| v.bool())
}

/// Ensure a live `ScriptableSystem` owning `group_path` (`/mods/<Mod>/<ClassName>`) is registered as a
/// Mod Settings class listener so field edits immediately reflect in the running singleton.
fn ms_ensure_live_owner(group_path: &str) {
    let Some(class_name) = group_path.rsplit('/').next().filter(|s| !s.is_empty()) else {
        return;
    };
    let container = super::game_system("GetScriptableSystemsContainer");
    if container.is_null() {
        return;
    }
    let sys = o(&container, "Get", &[A::Name(cname(class_name))]);
    if sys.is_null() {
        return;
    }
    let _ = rt::static_call("ModSettings", "UnregisterListenerToClass", &[A::H(&sys)]);
    let _ = rt::static_call("ModSettings", "RegisterListenerToClass", &[A::H(&sys)]);
}

fn ms_var_display_name(var: &Handle) -> String {
    let key_size = (n(var, "GetDisplayNameKeysSize", &[]) as i32).max(0) as usize;
    let disp_hash = id(var, "GetDisplayName", &[]);
    let text = if key_size > 0 {
        let mut tmpl = loc_cname(disp_hash);
        if tmpl.is_empty() {
            tmpl = CName(disp_hash).text().to_string();
        }
        let mut parts = Vec::with_capacity(key_size);
        for i in 0..key_size {
            let kh = id(var, "GetDisplayNameKey", &[A::N(i as f64)]);
            let lp = loc_cname(kh);
            parts.push(if !lp.is_empty() { lp } else { CName(kh).text().to_string() });
        }
        substitute_percent(&tmpl, &parts)
    } else {
        loc_cname(disp_hash)
    };
    if !text.is_empty() {
        return text;
    }
    let vn = id(var, "GetName", &[]);
    CName(vn).text().to_string()
}

fn ms_read_enum_labels(var: &Handle) -> (Vec<String>, usize, usize) {
    let has_disp = b(var, "ListHasDisplayValues", &[]);
    let vals: Vec<i32> = rt::call(var, "GetValues", &[])
        .map(|o| {
            // SAFETY: ModConfigVarEnum.GetValues() returns array<Int32>.
            unsafe { (&*(o.as_ptr() as *const red4ext_abi::dynarray::DynArray<i32>)).as_slice().to_vec() }
        })
        .unwrap_or_default();
    let mut labels = Vec::with_capacity(vals.len());
    for (i, raw_v) in vals.iter().enumerate() {
        let mut lbl = String::new();
        if has_disp {
            let dh = id(var, "GetDisplayValue", &[A::N(i as f64)]);
            lbl = loc_cname(dh);
        }
        if lbl.is_empty() {
            lbl = raw_v.to_string();
        }
        labels.push(lbl);
    }
    let idx = (n(var, "GetIndex", &[]) as i32).max(0) as usize;
    let def_idx = (n(var, "GetDefaultIndex", &[]) as i32).max(0) as usize;
    let clamped = if labels.is_empty() { 0 } else { idx.min(labels.len() - 1) };
    let def_clamped = if labels.is_empty() { 0 } else { def_idx.min(labels.len() - 1) };
    (labels, clamped, def_clamped)
}

fn ms_read_var(var: &Handle, mod_key: &str, mod_hash: u64, cat_hash: u64, cat_label: &str) -> Option<SettingEntry> {
    if var.is_null() || !b(var, "IsVisible", &[]) {
        return None;
    }
    // Check concrete ModConfigVar* RTTI classes BEFORE GetType() because ModConfigVarString reports ConfigVarType::Name!
    let kind = if is_a(var, "ModConfigVarBool") {
        OptionKind::Bool
    } else if is_a(var, "ModConfigVarInt32") {
        OptionKind::Int
    } else if is_a(var, "ModConfigVarFloat") {
        OptionKind::Float
    } else if is_a(var, "ModConfigVarEnum") {
        OptionKind::List
    } else if is_a(var, "ModConfigVarString") {
        OptionKind::StringVal
    } else if is_a(var, "ModConfigVarKeyBinding") {
        OptionKind::KeyBinding
    } else if is_a(var, "ModConfigVarName") {
        OptionKind::StringVal
    } else {
        let raw_type = n(var, "GetType", &[]).round() as i64;
        if raw_type == ev("ConfigVarType", "Bool").round() as i64 {
            OptionKind::Bool
        } else if raw_type == ev("ConfigVarType", "Int").round() as i64 {
            OptionKind::Int
        } else if raw_type == ev("ConfigVarType", "Float").round() as i64 {
            OptionKind::Float
        } else if raw_type == ev("ConfigVarType", "IntList").round() as i64 {
            OptionKind::List
        } else {
            OptionKind::KeyBinding
        }
    };

    let group_hash = id(var, "GetGroupPath", &[]);
    let var_hash = id(var, "GetName", &[]);
    let group_path = CName(group_hash).text().to_string();
    let var_name = CName(var_hash).text().to_string();
    let label = ms_var_display_name(var);
    let desc_hash = id(var, "GetDescription", &[]);
    let description = if desc_hash == 0 || desc_hash == cname("None") {
        String::new()
    } else {
        loc_cname(desc_hash)
    };
    let policy = Policy::from_raw(n(var, "GetUpdatePolicy", &[]));
    let disabled = b(var, "IsDisabled", &[]);
    let has_req = b(var, "HasRequestedValue", &[]);
    let mod_since = b(var, "WasModifiedSinceLastSave", &[]);
    let modified_sym = match policy {
        Policy::ConfirmationRequired if has_req => "*",
        Policy::RestartRequired | Policy::LoadLastCheckpoint if has_req || mod_since => "!",
        _ => "",
    };

    let mut bool_val = false;
    let mut num_val = 0.0;
    let mut num_min = 0.0;
    let mut num_max = 1.0;
    let mut num_step = 1.0;
    let mut list_idx = 0usize;
    let mut list_labels = Vec::new();
    let value_text: String;
    let default_text: String;

    match kind {
        OptionKind::Bool => {
            bool_val = b(var, "GetValue", &[]);
            let def = b(var, "GetDefaultValue", &[]);
            let on_s = loc_key_or("UI-Settings-On", &loc::tr("ВКЛ", "ON"));
            let off_s = loc_key_or("UI-Settings-Off", &loc::tr("ВЫКЛ", "OFF"));
            value_text = if bool_val { on_s.clone() } else { off_s.clone() };
            default_text = if def { on_s } else { off_s };
        }
        OptionKind::Int => {
            num_val = n(var, "GetValue", &[]).round();
            num_min = n(var, "GetMinValue", &[]).round();
            num_max = n(var, "GetMaxValue", &[]).round();
            num_step = n(var, "GetStepValue", &[]).abs().max(1.0).round();
            let def = n(var, "GetDefaultValue", &[]).round();
            value_text = format!("{}", num_val as i64);
            default_text = format!("{}", def as i64);
        }
        OptionKind::Float => {
            num_val = n(var, "GetValue", &[]);
            num_min = n(var, "GetMinValue", &[]);
            num_max = n(var, "GetMaxValue", &[]);
            num_step = n(var, "GetStepValue", &[]).abs().max(0.0001);
            let def = n(var, "GetDefaultValue", &[]);
            value_text = format_float(num_val, num_step, "");
            default_text = format_float(def, num_step, "");
        }
        OptionKind::List => {
            let (lbls, idx, def_idx) = ms_read_enum_labels(var);
            if lbls.is_empty() {
                return None;
            }
            value_text = lbls.get(idx).cloned().unwrap_or_default();
            default_text = lbls.get(def_idx).cloned().unwrap_or_default();
            list_idx = idx;
            list_labels = lbls;
        }
        OptionKind::KeyBinding => {
            let vh = id(var, "GetValueName", &[]);
            let dh = id(var, "GetDefaultValueName", &[]);
            value_text = format_key(CName(vh).text());
            default_text = format_key(CName(dh).text());
        }
        OptionKind::StringVal => {
            if is_a(var, "ModConfigVarString") {
                value_text = s(var, "GetValue", &[]);
                default_text = s(var, "GetDefaultValue", &[]);
            } else {
                let vh = id(var, "GetValue", &[]);
                let dh = id(var, "GetDefaultValue", &[]);
                value_text = CName(vh).text().to_string();
                default_text = CName(dh).text().to_string();
            }
        }
        OptionKind::Action | OptionKind::Info => {
            value_text = String::new();
            default_text = String::new();
        }
    }

    Some(SettingEntry {
        id: format!("{group_path}/{var_name}"),
        source: ModSource::ModSettings,
        mod_key: mod_key.to_string(),
        mod_hash,
        cat_hash,
        group_path,
        var_hash,
        category_label: cat_label.to_string(),
        label,
        description,
        warning: String::new(),
        kind,
        policy,
        disabled,
        modified_sym,
        bool_val,
        num_val,
        num_min,
        num_max,
        num_step,
        format_hint: String::new(),
        list_idx,
        list_labels,
        button_text: String::new(),
        value_text,
        default_text,
    })
}

fn scan_ms_mods() -> Vec<ModEntry> {
    if !has_mod_settings_rtti() {
        return Vec::new();
    }
    let mods = static_cnames("ModSettings", "GetMods", &[]);
    let mut out = Vec::with_capacity(mods.len());
    for mh in mods {
        if mh == 0 || mh == cname("None") {
            continue;
        }
        let raw = CName(mh).text().to_string();
        let name = loc_cname(mh);
        out.push(ModEntry {
            source: ModSource::ModSettings,
            key: raw.clone(),
            cname_hash: mh,
            name: if name.is_empty() { raw } else { name },
            desc: String::new(),
            badge: "MS".to_string(),
        });
    }
    out
}

fn scan_ms_schema(mod_entry: &ModEntry) -> Vec<CategoryBlock> {
    if !has_mod_settings_rtti() || mod_entry.cname_hash == 0 {
        return Vec::new();
    }
    let mut blocks = Vec::new();
    let none_h = cname("None");
    let top_vars = static_handles("ModSettings", "GetVars", &[A::Name(mod_entry.cname_hash), A::Name(none_h)]);
    let mut direct = Vec::new();
    for v in &top_vars {
        if let Some(se) = ms_read_var(v, &mod_entry.key, mod_entry.cname_hash, none_h, "") {
            direct.push(se);
        }
    }
    if !direct.is_empty() {
        blocks.push(CategoryBlock { id: String::new(), label: String::new(), settings: direct });
    }
    let cats = static_cnames("ModSettings", "GetCategories", &[A::Name(mod_entry.cname_hash)]);
    for ch in cats {
        if ch == 0 || ch == none_h {
            continue;
        }
        let cat_raw = CName(ch).text().to_string();
        let cat_lbl = loc_cname(ch);
        let cat_lbl = if cat_lbl.is_empty() { cat_raw.clone() } else { cat_lbl };
        let vars = static_handles("ModSettings", "GetVars", &[A::Name(mod_entry.cname_hash), A::Name(ch)]);
        let mut settings = Vec::new();
        for v in &vars {
            if let Some(se) = ms_read_var(v, &mod_entry.key, mod_entry.cname_hash, ch, &cat_lbl) {
                settings.push(se);
            }
        }
        if !settings.is_empty() {
            blocks.push(CategoryBlock { id: cat_raw, label: cat_lbl, settings });
        }
    }
    blocks
}

fn ms_find_var(mod_hash: u64, cat_hash: u64, group_path: &str, var_hash: u64) -> Handle {
    let vars = static_handles("ModSettings", "GetVars", &[A::Name(mod_hash), A::Name(cat_hash)]);
    for v in vars {
        if id(&v, "GetName", &[]) == var_hash && CName(id(&v, "GetGroupPath", &[])).text() == group_path {
            return v;
        }
    }
    Handle::null()
}

fn ms_write_bool(se: &SettingEntry, val: bool) -> bool {
    let v = ms_find_var(se.mod_hash, se.cat_hash, &se.group_path, se.var_hash);
    if v.is_null() {
        return false;
    }
    ms_ensure_live_owner(&se.group_path);
    rt::call(&v, "SetValue", &[A::B(val)]);
    if se.policy == Policy::Immediate {
        let _ = rt::static_call("ModSettings", "AcceptChanges", &[]);
    }
    true
}

fn ms_write_num(se: &SettingEntry, val: f64, commit: bool) -> bool {
    let v = ms_find_var(se.mod_hash, se.cat_hash, &se.group_path, se.var_hash);
    if v.is_null() {
        return false;
    }
    ms_ensure_live_owner(&se.group_path);
    let clamped = val.clamp(se.num_min.min(se.num_max), se.num_min.max(se.num_max));
    rt::call(&v, "SetValue", &[A::N(clamped)]);
    if commit && se.policy == Policy::Immediate {
        let _ = rt::static_call("ModSettings", "AcceptChanges", &[]);
    }
    true
}

fn ms_write_list(se: &SettingEntry, idx: usize) -> bool {
    let v = ms_find_var(se.mod_hash, se.cat_hash, &se.group_path, se.var_hash);
    if v.is_null() {
        return false;
    }
    ms_ensure_live_owner(&se.group_path);
    rt::call(&v, "SetIndex", &[A::N(idx as f64)]);
    if se.policy == Policy::Immediate {
        let _ = rt::static_call("ModSettings", "AcceptChanges", &[]);
    }
    true
}

// ---- CET Bridge JSON response parsers (defensive against Lua `{}` empty tables)
fn json_array<'a>(v: &'a serde_json::Value, field: &str) -> &'a [serde_json::Value] {
    v.get(field).and_then(|x| x.as_array()).map(Vec::as_slice).unwrap_or(&[])
}

fn json_str(v: &serde_json::Value, field: &str) -> String {
    v.get(field).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn parse_bridge_schema(resp: &serde_json::Value) -> (ModSource, String, Vec<CategoryBlock>, bool, String) {
    let source = if json_str(resp, "source") == "mcm" { ModSource::Mcm } else { ModSource::Nsui };
    let mod_key = json_str(resp, "mod_key");
    let has_drafts = resp.get("has_drafts").and_then(|x| x.as_bool()).unwrap_or(false);
    let err = json_str(resp, "error");
    let on_s = loc_key_or("UI-Settings-On", &loc::tr("ВКЛ", "ON"));
    let off_s = loc_key_or("UI-Settings-Off", &loc::tr("ВЫКЛ", "OFF"));

    let mut blocks = Vec::new();
    for cat in json_array(resp, "categories") {
        let cat_id = json_str(cat, "id");
        let cat_lbl = loc_text_maybe(&json_str(cat, "label"));
        let mut settings = Vec::new();
        for st in json_array(cat, "settings") {
            let sid = json_str(st, "id");
            let label = loc_text_maybe(&json_str(st, "label"));
            let description = loc_text_maybe(&json_str(st, "desc"));
            let disabled = st.get("disabled").and_then(|x| x.as_bool()).unwrap_or(false)
                || !st.get("supported").and_then(|x| x.as_bool()).unwrap_or(true);
            let warning = json_str(st, "unsupported_reason");
            let kind = match json_str(st, "kind").as_str() {
                "bool" => OptionKind::Bool,
                "int" => OptionKind::Int,
                "float" => OptionKind::Float,
                "list" => OptionKind::List,
                "action" => OptionKind::Action,
                "key" => OptionKind::KeyBinding,
                "string" => OptionKind::StringVal,
                _ => OptionKind::Info,
            };
            let mut bool_val = false;
            let mut num_val = 0.0;
            let mut num_min = 0.0;
            let mut num_max = 1.0;
            let mut num_step = 1.0;
            let format_hint = json_str(st, "format");
            let mut list_idx = 0usize;
            let mut list_labels = Vec::new();
            let mut button_text = String::new();
            let value_text: String;
            let default_text: String;

            match kind {
                OptionKind::Bool => {
                    bool_val = st.get("bool_val").and_then(|x| x.as_bool()).unwrap_or(false);
                    value_text = if bool_val { on_s.clone() } else { off_s.clone() };
                    default_text = st
                        .get("default_bool")
                        .and_then(|x| x.as_bool())
                        .map(|d0| if d0 { on_s.clone() } else { off_s.clone() })
                        .unwrap_or_default();
                }
                OptionKind::Int => {
                    num_val = st.get("num_val").and_then(|x| x.as_f64()).unwrap_or(0.0).round();
                    num_min = st.get("num_min").and_then(|x| x.as_f64()).unwrap_or(0.0).round();
                    num_max = st.get("num_max").and_then(|x| x.as_f64()).unwrap_or(100.0).round();
                    num_step = st.get("num_step").and_then(|x| x.as_f64()).unwrap_or(1.0).abs().max(1.0).round();
                    value_text = format!("{}", num_val as i64);
                    default_text = st
                        .get("default_num")
                        .and_then(|x| x.as_f64())
                        .map(|d0| format!("{}", d0.round() as i64))
                        .unwrap_or_default();
                }
                OptionKind::Float => {
                    num_val = st.get("num_val").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    num_min = st.get("num_min").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    num_max = st.get("num_max").and_then(|x| x.as_f64()).unwrap_or(1.0);
                    num_step = st.get("num_step").and_then(|x| x.as_f64()).unwrap_or(0.1).abs().max(0.0001);
                    value_text = format_float(num_val, num_step, &format_hint);
                    default_text = st
                        .get("default_num")
                        .and_then(|x| x.as_f64())
                        .map(|d0| format_float(d0, num_step, &format_hint))
                        .unwrap_or_default();
                }
                OptionKind::List => {
                    list_labels = json_array(st, "elements")
                        .iter()
                        .map(|e| loc_text_maybe(e.as_str().unwrap_or("")))
                        .collect();
                    let raw_idx = st.get("list_idx").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                    list_idx = if list_labels.is_empty() { 0 } else { raw_idx.min(list_labels.len() - 1) };
                    value_text = list_labels.get(list_idx).cloned().unwrap_or_default();
                    default_text = st
                        .get("default_idx")
                        .and_then(|x| x.as_u64())
                        .and_then(|di| list_labels.get(di as usize).cloned())
                        .unwrap_or_default();
                }
                OptionKind::Action => {
                    button_text = loc_text_maybe(&json_str(st, "button_text"));
                    if button_text.is_empty() {
                        button_text = loc::tr("ВЫПОЛНИТЬ", "RUN");
                    }
                    value_text = button_text.clone();
                    default_text = String::new();
                }
                OptionKind::KeyBinding => {
                    value_text = format_key(&json_str(st, "str_val"));
                    default_text = format_key(&json_str(st, "default_str"));
                }
                OptionKind::StringVal | OptionKind::Info => {
                    value_text = json_str(st, "str_val");
                    default_text = json_str(st, "default_str");
                }
            }

            settings.push(SettingEntry {
                id: sid,
                source,
                mod_key: mod_key.clone(),
                mod_hash: 0,
                cat_hash: 0,
                group_path: String::new(),
                var_hash: 0,
                category_label: cat_lbl.clone(),
                label,
                description,
                warning,
                kind,
                policy: Policy::Immediate,
                disabled,
                modified_sym: "",
                bool_val,
                num_val,
                num_min,
                num_max,
                num_step,
                format_hint,
                list_idx,
                list_labels,
                button_text,
                value_text,
                default_text,
            });
        }
        if !settings.is_empty() {
            blocks.push(CategoryBlock { id: cat_id, label: cat_lbl, settings });
        }
    }
    (source, mod_key, blocks, has_drafts, err)
}

// ---- Section state owned by Menu
type RowRefresh = Rc<dyn Fn(&SettingEntry)>;

struct RowSlot {
    row: ListRow,
    held: Rc<Cell<bool>>,
    refresh: Option<RowRefresh>,
}
type SlotRef = Rc<RefCell<RowSlot>>;

#[derive(Clone)]
struct PendingSlider {
    setting: SettingEntry,
    value: f64,
    at: f64,
}

#[derive(Default)]
pub(super) struct ModSettingsState {
    pub active: bool,
    panel: Handle,
    mod_host: Handle,
    set_host: Handle,
    mod_view: Option<ViewRef>,
    current_mod_view: Rc<RefCell<Option<ViewRef>>>,
    set_view: Option<ViewRef>,
    current_set_view: Rc<RefCell<Option<ViewRef>>>,
    mod_arrows: Vec<BtnRef>,
    set_arrows: Vec<BtnRef>,
    ms_mods: Vec<ModEntry>,
    cet_mods: Vec<ModEntry>,
    mods: Vec<ModEntry>,
    active_mod_idx: usize,
    active_mod_key: Option<(ModSource, String)>,
    categories: Vec<CategoryBlock>,
    collapsed: HashSet<String>,
    slots: Vec<SlotRef>,
    sig: Option<u64>,
    mod_sig: Option<u64>,
    scroll_by_mod: HashMap<String, f64>,
    hover_map: HashMap<String, HoverInfo>,
    hovered_key: Option<String>,
    last_hover_info: Option<HoverInfo>,
    status_pill_bg: Handle,
    status_pill_edge: Vec<Handle>,
    status_pill_txt: Handle,
    fw_txt: Handle,
    desc_cat: Handle,
    desc_title: Handle,
    desc_val: Handle,
    desc_body: Handle,
    desc_warn: Handle,
    desc_policy: Handle,
    desc_summary: Handle,
    apply_btn: Option<BtnRef>,
    reset_btn: Option<BtnRef>,
    defaults_btn: Option<BtnRef>,
    has_drafts: bool,
    bridge_loading: bool,
    has_mcm: bool,
    has_nsui: bool,
    confirm_defaults_until: f64,
    dirty_scan: bool,
    poll_at: f64,
    prev_btn_mask: u16,
    queued_sliders: HashMap<String, PendingSlider>,
    sent_sliders: HashMap<String, (f64, f64)>,
}

thread_local! {
    static ACTIVE_MOD_IDX: Cell<usize> = const { Cell::new(0) };
    static APPLY_LIT: Cell<bool> = const { Cell::new(false) };
    static RESET_LIT: Cell<bool> = const { Cell::new(false) };
    static DEFAULTS_ARMED: Cell<bool> = const { Cell::new(false) };
}

fn repaint_btns(m: &Menu, list: &[BtnRef]) {
    for b in list {
        let hv = m.hovered.iter().any(|h| Rc::ptr_eq(h, b));
        b.repaint(hv);
    }
}

fn combined_mod_key(e: &ModEntry) -> String {
    format!("{}:{}", e.source.as_str(), e.key)
}

fn rebuild_mod_list_data(m: &mut Menu) {
    let prev_key = m.modsettings.active_mod_key.clone();
    let mut all = Vec::with_capacity(m.modsettings.ms_mods.len() + m.modsettings.cet_mods.len());
    all.extend(m.modsettings.ms_mods.iter().cloned());
    all.extend(m.modsettings.cet_mods.iter().cloned());
    all.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.key.cmp(&b.key)));
    m.modsettings.mods = all;

    if let Some((ps, pk)) = prev_key {
        if let Some(idx) = m.modsettings.mods.iter().position(|e| e.source == ps && e.key == pk) {
            m.modsettings.active_mod_idx = idx;
        } else {
            m.modsettings.active_mod_idx = 0;
        }
    } else if !m.modsettings.mods.is_empty() {
        m.modsettings.active_mod_idx = m.modsettings.active_mod_idx.min(m.modsettings.mods.len() - 1);
    } else {
        m.modsettings.active_mod_idx = 0;
    }
    ACTIVE_MOD_IDX.with(|c| c.set(m.modsettings.active_mod_idx));

    let mut s = shared_lock();
    s.has_ms_rtti = has_mod_settings_rtti();
    s.has_cet_bridge = BRIDGE_SEEN.load(Ordering::Relaxed);
    s.has_mcm = m.modsettings.has_mcm;
    s.has_nsui = m.modsettings.has_nsui;
    s.mod_count = m.modsettings.mods.len();
    s.active_mod_idx = m.modsettings.active_mod_idx;
    s.active_mod_name = m.modsettings.mods.get(m.modsettings.active_mod_idx).map_or_else(String::new, |e| e.name.clone());
}

fn request_full_refresh(m: &mut Menu) {
    m.modsettings.ms_mods = scan_ms_mods();
    let skip_ms = !m.modsettings.ms_mods.is_empty();
    if BRIDGE_SEEN.load(Ordering::Relaxed) || cet_installed_on_disk() {
        m.modsettings.bridge_loading = true;
        push_bridge_cmd(serde_json::json!({ "op": "refresh", "skip_ms": skip_ms }));
    }
    rebuild_mod_list_data(m);
    sync_mod_sidebar(m, false);
    open_active_mod(m, true);
}

fn cet_installed_on_disk() -> bool {
    cvr_host::paths::game_root()
        .is_some_and(|r| r.join("bin").join("x64").join("plugins").join("cyber_engine_tweaks.asi").is_file())
}

fn open_active_mod(m: &mut Menu, force_reload: bool) {
    let Some(entry) = m.modsettings.mods.get(m.modsettings.active_mod_idx).cloned() else {
        m.modsettings.active_mod_key = None;
        m.modsettings.categories.clear();
        sync_settings_list(m, true);
        return;
    };
    let want = (entry.source, entry.key.clone());
    if !force_reload && m.modsettings.active_mod_key.as_ref() == Some(&want) {
        return;
    }
    if let Some((old_src, old_key)) = m.modsettings.active_mod_key.clone() {
        if let Some(v) = m.modsettings.set_view.as_ref() {
            m.modsettings.scroll_by_mod.insert(format!("{}:{}", old_src.as_str(), old_key), v.borrow().offset);
        }
        if old_src != ModSource::ModSettings && old_key != entry.key {
            push_bridge_cmd(serde_json::json!({ "op": "close", "source": old_src.as_str(), "mod": old_key }));
        }
    }
    m.modsettings.active_mod_key = Some(want);
    m.modsettings.hovered_key = None;
    m.modsettings.last_hover_info = None;
    m.modsettings.confirm_defaults_until = 0.0;
    ACTIVE_MOD_IDX.with(|c| c.set(m.modsettings.active_mod_idx));
    {
        let mut s = shared_lock();
        s.active_mod_idx = m.modsettings.active_mod_idx;
        s.active_mod_name = entry.name.clone();
    }

    match entry.source {
        ModSource::ModSettings => {
            m.modsettings.categories = scan_ms_schema(&entry);
            m.modsettings.has_drafts = ms_changes_requested();
            m.modsettings.bridge_loading = false;
            sync_settings_list(m, true);
        }
        ModSource::Mcm | ModSource::Nsui => {
            m.modsettings.bridge_loading = true;
            push_bridge_cmd(serde_json::json!({
                "op": "open",
                "source": entry.source.as_str(),
                "key": entry.key,
            }));
            sync_settings_list(m, true);
        }
    }
}

fn switch_mod(m: &mut Menu, idx: usize) {
    if m.modsettings.mods.is_empty() {
        return;
    }
    let idx = idx.min(m.modsettings.mods.len() - 1);
    if idx == m.modsettings.active_mod_idx && m.modsettings.active_mod_key.is_some() {
        return;
    }
    flush_all_sliders(m);
    m.modsettings.active_mod_idx = idx;
    play(m, "click");
    open_active_mod(m, true);
    let btns: Vec<BtnRef> = m.buttons.iter().filter(|b| b.group == "mmod").cloned().collect();
    repaint_btns(m, &btns);
}

fn step_mod(m: &mut Menu, delta: isize) {
    let n = m.modsettings.mods.len();
    if n <= 1 {
        return;
    }
    let next = (m.modsettings.active_mod_idx as isize + delta).rem_euclid(n as isize) as usize;
    switch_mod(m, next);
}

// ---- Actions: edit, slider throttle, apply, reset, defaults
fn apply_setting_bool(m: &mut Menu, se: &SettingEntry, next: bool) {
    match se.source {
        ModSource::ModSettings => {
            if ms_write_bool(se, next) {
                m.modsettings.dirty_scan = true;
            }
        }
        ModSource::Mcm | ModSource::Nsui => {
            push_bridge_cmd(serde_json::json!({
                "op": "set",
                "source": se.source.as_str(),
                "mod": se.mod_key,
                "id": se.id,
                "value_kind": "bool",
                "value": next,
                "auto_apply": true,
            }));
        }
    }
}

fn apply_setting_list(m: &mut Menu, se: &SettingEntry, idx: usize) {
    match se.source {
        ModSource::ModSettings => {
            if ms_write_list(se, idx) {
                m.modsettings.dirty_scan = true;
            }
        }
        ModSource::Mcm | ModSource::Nsui => {
            push_bridge_cmd(serde_json::json!({
                "op": "set",
                "source": se.source.as_str(),
                "mod": se.mod_key,
                "id": se.id,
                "value_kind": "list",
                "value": idx,
                "auto_apply": true,
            }));
        }
    }
}

fn apply_setting_action(m: &mut Menu, se: &SettingEntry) {
    if se.source == ModSource::ModSettings {
        return;
    }
    play(m, "click");
    push_bridge_cmd(serde_json::json!({
        "op": "action",
        "source": se.source.as_str(),
        "mod": se.mod_key,
        "id": se.id,
    }));
}

fn queue_slider(m: &mut Menu, se: &SettingEntry, value: f64, immediate: bool) {
    let now = m.time;
    m.modsettings.queued_sliders.insert(se.id.clone(), PendingSlider { setting: se.clone(), value, at: now });
    if immediate {
        flush_slider(m, &se.id, true);
    } else {
        let should_send = m
            .modsettings
            .sent_sliders
            .get(&se.id)
            .is_none_or(|&(last_t, last_v)| (now - last_t) >= 0.12 && (value - last_v).abs() > 1e-6);
        if should_send {
            flush_slider(m, &se.id, false);
        }
    }
}

fn flush_slider(m: &mut Menu, id: &str, commit: bool) {
    let Some(p) = m.modsettings.queued_sliders.remove(id) else {
        return;
    };
    let now = m.time;
    m.modsettings.sent_sliders.insert(id.to_string(), (now, p.value));
    match p.setting.source {
        ModSource::ModSettings => {
            if ms_write_num(&p.setting, p.value, commit) {
                m.modsettings.dirty_scan = true;
            }
        }
        ModSource::Mcm | ModSource::Nsui => {
            let vjson = if p.setting.kind == OptionKind::Int {
                serde_json::json!(p.value.round() as i64)
            } else {
                serde_json::json!(p.value)
            };
            push_bridge_cmd(serde_json::json!({
                "op": "set",
                "source": p.setting.source.as_str(),
                "mod": p.setting.mod_key,
                "id": p.setting.id,
                "value_kind": if p.setting.kind == OptionKind::Int { "int" } else { "float" },
                "value": vjson,
                "auto_apply": commit,
            }));
        }
    }
}

fn flush_due_sliders(m: &mut Menu, now: f64) {
    let due: Vec<String> = m
        .modsettings
        .queued_sliders
        .iter()
        .filter(|(id, p)| {
            m.modsettings
                .sent_sliders
                .get(*id)
                .is_none_or(|&(lt, lv)| (now - lt) >= 0.12 && (p.value - lv).abs() > 1e-6)
        })
        .map(|(k0, _)| k0.clone())
        .collect();
    for id in due {
        flush_slider(m, &id, false);
    }
}

fn flush_all_sliders(m: &mut Menu) {
    let keys: Vec<String> = m.modsettings.queued_sliders.keys().cloned().collect();
    for k0 in keys {
        flush_slider(m, &k0, true);
    }
}

fn do_apply(m: &mut Menu) {
    flush_all_sliders(m);
    let Some((src, key)) = m.modsettings.active_mod_key.clone() else {
        return;
    };
    match src {
        ModSource::ModSettings => {
            let _ = rt::static_call("ModSettings", "AcceptChanges", &[]);
            m.modsettings.dirty_scan = true;
            play(m, "notify");
            toast(m, &loc::tr("Настройки применены", "Settings applied"));
        }
        ModSource::Mcm => {
            push_bridge_cmd(serde_json::json!({ "op": "apply", "source": "mcm", "mod": key }));
            play(m, "notify");
            toast(m, &loc::tr("Настройки применены", "Settings applied"));
        }
        ModSource::Nsui => {
            // Native Settings UI applies live; trigger closedCallback to persist.
            push_bridge_cmd(serde_json::json!({ "op": "close", "source": "nsui", "mod": key.clone() }));
            push_bridge_cmd(serde_json::json!({ "op": "open", "source": "nsui", "key": key }));
            play(m, "notify");
            toast(m, &loc::tr("Настройки сохранены", "Settings saved"));
        }
    }
}

fn do_reset(m: &mut Menu) {
    m.modsettings.queued_sliders.clear();
    let Some((src, key)) = m.modsettings.active_mod_key.clone() else {
        return;
    };
    match src {
        ModSource::ModSettings => {
            let _ = rt::static_call("ModSettings", "RejectChanges", &[]);
            m.modsettings.dirty_scan = true;
            play(m, "click");
            toast(m, &loc::tr("Изменения отменены", "Changes reverted"));
        }
        ModSource::Mcm => {
            push_bridge_cmd(serde_json::json!({ "op": "revert", "source": "mcm", "mod": key }));
            play(m, "click");
            toast(m, &loc::tr("Изменения отменены", "Changes reverted"));
        }
        ModSource::Nsui => {
            open_active_mod(m, true);
            play(m, "click");
        }
    }
}

fn do_restore_defaults(m: &mut Menu, force: bool) {
    let Some(entry) = m.modsettings.mods.get(m.modsettings.active_mod_idx).cloned() else {
        return;
    };
    if !force && m.time >= m.modsettings.confirm_defaults_until {
        m.modsettings.confirm_defaults_until = m.time + 4.5;
        play(m, "click");
        toast(m, &loc::tr("Нажмите ещё раз для сброса по умолчанию", "Press again to restore defaults"));
        sync_status_and_buttons(m);
        return;
    }
    m.modsettings.confirm_defaults_until = 0.0;
    m.modsettings.queued_sliders.clear();
    match entry.source {
        ModSource::ModSettings => {
            let _ = rt::static_call("ModSettings", "RestoreDefaults", &[A::Name(entry.cname_hash)]);
            let _ = rt::static_call("ModSettings", "AcceptChanges", &[]);
            m.modsettings.dirty_scan = true;
        }
        ModSource::Mcm | ModSource::Nsui => {
            push_bridge_cmd(serde_json::json!({
                "op": "defaults",
                "source": entry.source.as_str(),
                "mod": entry.key,
            }));
        }
    }
    play(m, "notify");
    toast(m, &loc::tr("Сброшено по умолчанию", "Defaults restored"));
    sync_status_and_buttons(m);
}

// ---- Drain incoming CET Lua bridge JSON messages
fn drain_bridge_responses(m: &mut Menu) {
    let msgs: Vec<String> = {
        let mut q = bridge_lock();
        q.from_cet.drain(..).collect()
    };
    if msgs.is_empty() {
        return;
    }
    for raw in msgs {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else { continue };
        match json_str(&v, "kind").as_str() {
            "index" => {
                m.modsettings.has_mcm = v.get("has_mcm").and_then(|x| x.as_bool()).unwrap_or(false);
                m.modsettings.has_nsui = v.get("has_nsui").and_then(|x| x.as_bool()).unwrap_or(false);
                m.modsettings.bridge_loading = false;
                let mut cet = Vec::new();
                for item in json_array(&v, "mods") {
                    let src = if json_str(item, "source") == "mcm" { ModSource::Mcm } else { ModSource::Nsui };
                    let key = json_str(item, "key");
                    let name = loc_text_maybe(&json_str(item, "name"));
                    let desc = loc_text_maybe(&json_str(item, "desc"));
                    let badge = json_str(item, "badge");
                    if !key.is_empty() {
                        cet.push(ModEntry {
                            source: src,
                            key: key.clone(),
                            cname_hash: 0,
                            name: if name.is_empty() { key } else { name },
                            desc,
                            badge: if badge.is_empty() { src.as_str().to_uppercase() } else { badge },
                        });
                    }
                }
                m.modsettings.cet_mods = cet;
                rebuild_mod_list_data(m);
                sync_mod_sidebar(m, false);
                // If active mod is not yet opened or became CET-backed, open it now
                let need_open = m.modsettings.active_mod_key.is_none()
                    || m.modsettings
                        .mods
                        .get(m.modsettings.active_mod_idx)
                        .is_some_and(|e| m.modsettings.active_mod_key.as_ref() != Some(&(e.source, e.key.clone())));
                if need_open {
                    open_active_mod(m, true);
                } else {
                    sync_status_and_buttons(m);
                    refresh_desc_panel(m, true);
                }
            }
            "schema" => {
                let (src, mod_key, blocks, has_drafts, err) = parse_bridge_schema(&v);
                m.modsettings.bridge_loading = false;
                if !err.is_empty() {
                    shared_lock().last_error = err.clone();
                    toast(m, &k::clip(&err, 52));
                }
                if m.modsettings.active_mod_key.as_ref() == Some(&(src, mod_key)) {
                    m.modsettings.categories = blocks;
                    m.modsettings.has_drafts = has_drafts;
                    sync_settings_list(m, false);
                }
            }
            "error" => {
                let err = json_str(&v, "error");
                m.modsettings.bridge_loading = false;
                if !err.is_empty() {
                    shared_lock().last_error = err.clone();
                    cvr_host::log!("[VRModSettings] bridge error: {err}\n");
                }
                sync_status_and_buttons(m);
            }
            _ => {}
        }
    }
}

// ---- Lifecycle
fn enter(m: &mut Menu) {
    m.modsettings.active = true;
    m.modsettings.prev_btn_mask = current_btn_mask();
    m.modsettings.confirm_defaults_until = 0.0;
    m.modsettings.queued_sliders.clear();
    m.modsettings.sent_sliders.clear();
    pause_time(true);
    cvr_rig::vrik::vr_menu::set_map_stick_capture(true);
    let mut s = shared_lock();
    s.active = true;
    s.has_ms_rtti = has_mod_settings_rtti();
    s.has_cet_bridge = BRIDGE_SEEN.load(Ordering::Relaxed);
}

pub(super) fn leave(m: &mut Menu) {
    if !m.modsettings.active {
        return;
    }
    flush_all_sliders(m);
    if has_mod_settings_rtti() && ms_changes_requested() {
        let _ = rt::static_call("ModSettings", "AcceptChanges", &[]);
    }
    if let Some((src, key)) = m.modsettings.active_mod_key.take() {
        if src != ModSource::ModSettings {
            push_bridge_cmd(serde_json::json!({ "op": "close", "source": src.as_str(), "mod": key }));
        }
    }
    if let Some(old) = m.modsettings.mod_view.take() {
        drop_view(m, &old);
    }
    if let Some(old) = m.modsettings.set_view.take() {
        drop_view(m, &old);
    }
    *m.modsettings.current_mod_view.borrow_mut() = None;
    *m.modsettings.current_set_view.borrow_mut() = None;
    m.views.retain(|(k0, _)| k0 != "mmods" && k0 != "mset");
    clear_buttons(m, "mmod");
    clear_buttons(m, "mset");
    cvr_rig::vrik::vr_menu::set_map_stick_capture(false);
    pause_time(false);
    m.modsettings = ModSettingsState::default();
    let mut s = shared_lock();
    s.active = false;
    s.time_paused = false;
}

pub(super) fn detach() {
    let mut s = shared_lock();
    *s = SharedModSettings::default();
    let mut q = bridge_lock();
    q.to_cet.clear();
    q.from_cet.clear();
    BRIDGE_HAS_CMD.store(false, Ordering::Release);
}

// ---- Row widget builders (matching menu_gsettings.rs VR holo style)
struct RowStyleCtx {
    hh: At,
    x: f64,
    w: f64,
    h: f64,
    dim: bool,
    held: Rc<Cell<bool>>,
    lit: Rc<dyn Fn(bool)>,
}

fn join_row(ctx: &RowStyleCtx, b: &BtnRef, hover_key: &str) {
    let lit = ctx.lit.clone();
    *b.also.borrow_mut() = Some(Rc::new(move |h| lit(h)));
    *b.tip.borrow_mut() = Some(hover_key.to_string());
}

fn row_backing(m: &mut Menu, c: &Handle, ctx: &mut RowStyleCtx, hover_key: &str) {
    let (x, w, h) = (ctx.x, ctx.w, ctx.h);
    let col = if ctx.dim { k::GREY } else { k::NAVY };
    let (rest, rest_edge) = (if ctx.dim { 0.03 } else { 0.20 }, 0.16);
    let bg = k::round_fill(c, x, 0.0, w, h, col, rest, Some(4.0));
    let edge = k::cut_frame(&mut m.pool, c, x, 0.0, w, h, k::CYAN, rest_edge, Some(9.0), Some(1.0));
    let lit: Rc<dyn Fn(bool)> = Rc::new(move |hover| {
        ink::tint(&bg, if hover { k::YELLOW } else { col });
        ink::opacity(&bg, if hover { 0.16 } else { rest });
        k::tint(&edge, if hover { k::YELLOW } else { k::CYAN }, Some(if hover { 0.85 } else { rest_edge }));
    });
    ctx.lit = lit.clone();
    let b = button(m, "mset", &ctx.hh, x, 0.0, w, h, None, Some(Rc::new(move |h, _| lit(h))));
    b.passive.set(true);
    *b.tip.borrow_mut() = Some(hover_key.to_string());
}

fn row_label_text(v: &SettingEntry) -> String {
    if v.modified_sym.is_empty() {
        v.label.clone()
    } else {
        format!("{} {}", v.modified_sym, v.label)
    }
}

fn draw_row_label(c: &Handle, ctx: &RowStyleCtx, v: &SettingEntry, x: f64, w: f64) -> Handle {
    let max_chars = 8f64.max((w / (FS_LABEL * 0.48)).floor()) as usize;
    let col = if ctx.dim {
        k::GREY
    } else if !v.modified_sym.is_empty() {
        k::YELLOW
    } else {
        k::TEXT
    };
    k::text(c, x, 0.0, w, ctx.h, &k::clip(&row_label_text(v), max_chars), FS_LABEL, col, "left", false)
}

fn build_category_row(m: &mut Menu, c: &Handle, it: &RowCtx, cat_id: &str, label: &str) {
    let (x, w) = (0.0, it.cw);
    let open = !m.modsettings.collapsed.contains(cat_id);
    let rest = if open { 0.24 } else { 0.12 };
    let bg = k::round_fill(c, x, 8.0, w, 60.0, k::CYAN, rest, Some(R_CELL));
    let edge = k::rect(c, x + 16.0, 66.0, w - 32.0, 2.0, k::CYAN, if open { 0.55 } else { 0.25 });
    k::text(c, x + 26.0, 8.0, w - 110.0, 60.0, &k::upper(label), 32.0, k::WHITE, "left", false);
    let chev = chevron(c, x + w - 42.0, 38.0, 11.0, 5.0, if open { "down" } else { "right" }, k::CYAN, 1.0);
    let cid = cat_id.to_string();
    let hh = At { ox: it.vx, oy: it.y, view: Some(it.view.clone()) };
    button(
        m,
        "mset",
        &hh,
        x,
        8.0,
        w,
        60.0,
        Some(Rc::new(move |m: &mut Menu, _| {
            if !m.modsettings.collapsed.remove(&cid) {
                m.modsettings.collapsed.insert(cid.clone());
            }
            sync_settings_list(m, false);
        })),
        Some(Rc::new(move |hover, _| {
            ink::tint(&bg, if hover { k::YELLOW } else { k::CYAN });
            ink::opacity(&bg, if hover { 0.34 } else { rest });
            ink::tint(&edge, if hover { k::YELLOW } else { k::CYAN });
            k::tint(&chev, if hover { k::WHITE } else { k::CYAN }, None);
        })),
    );
}

fn build_bool_row(m: &mut Menu, c: &Handle, v: &SettingEntry, ctx: &mut RowStyleCtx) -> Option<RowRefresh> {
    let (x, w, h) = (ctx.x, ctx.w, ctx.h);
    row_backing(m, c, ctx, &v.id);
    const TW: f64 = 184.0;
    let tx = x + w - TW - 16.0;
    let lbl = draw_row_label(c, ctx, v, x + 24.0, tx - x - 40.0);
    let max_lbl = 8f64.max(((tx - x - 40.0) / (FS_LABEL * 0.48)).floor()) as usize;
    let tbg = k::round_fill(c, tx, 12.0, TW, h - 24.0, k::CYAN, 0.10, Some((h - 24.0) / 2.0));
    let tedge = k::round_edge(c, tx, 12.0, TW, h - 24.0, k::CYAN, 0.60, Some((h - 24.0) / 2.0));
    let ttxt = k::text(c, tx, 12.0, TW, h - 24.0, "", FS_VALUE, k::CYAN, "center", false);
    let on_w = loc_key_or("UI-Settings-On", &m.tx("on"));
    let off_w = loc_key_or("UI-Settings-Off", &m.tx("off"));
    let st = Rc::new(Cell::new((v.bool_val, false)));
    let item = Rc::new(RefCell::new(v.clone()));
    let dim = ctx.dim;
    let s2 = st.clone();
    let paint: Rc<dyn Fn()> = Rc::new(move || {
        let (on, hover) = s2.get();
        let base = if dim { k::GREY } else if on { k::YELLOW } else { k::CYAN };
        let col = if hover { k::YELLOW } else { base };
        ink::tint(&tbg, col);
        ink::opacity(&tbg, if on { 0.38 } else if hover { 0.22 } else { 0.08 });
        k::tint(&tedge, col, Some(if on || hover { 1.0 } else { 0.55 }));
        ink::set_text(&ttxt, if on { &on_w } else { &off_w });
        ink::tint(&ttxt, if on || hover { k::WHITE } else { base });
    });
    paint();
    if !ctx.dim {
        let (s3, p3, it3) = (st.clone(), paint.clone(), item.clone());
        let (s4, p4, lit) = (st.clone(), paint.clone(), ctx.lit.clone());
        let b = button(
            m,
            "mset",
            &ctx.hh,
            x,
            0.0,
            w,
            h,
            Some(Rc::new(move |m: &mut Menu, _| {
                let (on, hv) = s3.get();
                let next = !on;
                s3.set((next, hv));
                p3();
                let cur_se = it3.borrow().clone();
                apply_setting_bool(m, &cur_se, next);
            })),
            Some(Rc::new(move |hv, _| {
                s4.set((s4.get().0, hv));
                p4();
                lit(hv);
            })),
        );
        *b.tip.borrow_mut() = Some(v.id.clone());
    }
    Some(Rc::new(move |nv: &SettingEntry| {
        *item.borrow_mut() = nv.clone();
        st.set((nv.bool_val, st.get().1));
        paint();
        ink::set_text(&lbl, &k::clip(&row_label_text(nv), max_lbl));
        ink::tint(&lbl, if dim { k::GREY } else if !nv.modified_sym.is_empty() { k::YELLOW } else { k::TEXT });
    }))
}

fn build_range_row(m: &mut Menu, c: &Handle, v: &SettingEntry, ctx: &mut RowStyleCtx) -> Option<RowRefresh> {
    let (x, w, h) = (ctx.x, ctx.w, ctx.h);
    row_backing(m, c, ctx, &v.id);
    let (lw, vw, sb) = ((w * 0.44).floor(), 145.0, 68.0);
    let lbl = draw_row_label(c, ctx, v, x + 24.0, lw - 30.0);
    let max_lbl = 8f64.max(((lw - 30.0) / (FS_LABEL * 0.48)).floor()) as usize;
    let val_txt = k::text(c, x + lw, 0.0, vw, h, &v.value_text, FS_VALUE, if ctx.dim { k::GREY } else { k::YELLOW }, "right", false);
    let mx = x + lw + vw + 18.0;
    let px = x + w - sb - 12.0;
    let sx = mx + sb + 34.0;
    let sw = (px - 34.0 - sx).max(140.0);
    let (lo, hi) = (v.num_min.min(v.num_max), v.num_min.max(v.num_max));
    let step = v.num_step.max(if v.kind == OptionKind::Int { 1.0 } else { 0.0001 });
    let cur = Rc::new(Cell::new(v.num_val));
    let sl: Rc<RefCell<Option<BtnRef>>> = Rc::new(RefCell::new(None));
    let item = Rc::new(RefCell::new(v.clone()));
    let (c2, sl2, val2, it2) = (cur.clone(), sl.clone(), val_txt.clone(), item.clone());
    let set: Rc<dyn Fn(&mut Menu, f64, bool) -> f64> = Rc::new(move |m, raw, last| {
        let vi = it2.borrow().clone();
        let is_int = vi.kind == OptionKind::Int;
        let snapped = snap_value(raw, lo, hi, step, is_int);
        c2.set(snapped);
        let formatted = if is_int { format!("{}", snapped as i64) } else { format_float(snapped, step, &vi.format_hint) };
        ink::set_text(&val2, &formatted);
        let show = sl2.borrow().as_ref().and_then(|s| s.show.borrow().clone());
        if let Some(show) = show {
            show(snapped);
        }
        queue_slider(m, &vi, snapped, last);
        snapped
    });
    if ctx.dim {
        let t = if hi > lo { ((cur.get() - lo) / (hi - lo)).clamp(0.0, 1.0) } else { 0.0 };
        k::rect(c, sx, h / 2.0 - 5.0, sw, 10.0, k::GREY, 0.25);
        k::rect(c, sx, h / 2.0 - 5.0, sw * t, 10.0, k::GREY, 0.6);
    } else {
        let (s1, c1) = (set.clone(), cur.clone());
        let b = step_button(m, c, "mset", &ctx.hh, mx, 10.0, sb, h - 20.0, Err(false), true, Rc::new(move |m: &mut Menu, _| {
            s1(m, c1.get() - step, true);
        }));
        join_row(ctx, &b, &v.id);
        let (s1, c1) = (set.clone(), cur.clone());
        let b = step_button(m, c, "mset", &ctx.hh, px, 10.0, sb, h - 20.0, Err(true), true, Rc::new(move |m: &mut Menu, _| {
            s1(m, c1.get() + step, true);
        }));
        join_row(ctx, &b, &v.id);
        let s1 = set.clone();
        let (held, vid) = (ctx.held.clone(), v.id.clone());
        let b = slider(
            m,
            c,
            "mset",
            &ctx.hh,
            sx,
            0.0,
            sw,
            h,
            lo,
            hi,
            Some(cur.get()),
            Rc::new(move |m: &mut Menu, val| Some(s1(m, val, false))),
            Some(step),
            Some(Rc::new(move |m: &mut Menu, phase: &str| {
                held.set(phase == "begin");
                if phase == "end" {
                    flush_slider(m, &vid, true);
                }
            })),
        );
        join_row(ctx, &b, &v.id);
        *sl.borrow_mut() = Some(b);
    }
    let held = ctx.held.clone();
    let dim = ctx.dim;
    Some(Rc::new(move |nv: &SettingEntry| {
        ink::set_text(&lbl, &k::clip(&row_label_text(nv), max_lbl));
        ink::tint(&lbl, if dim { k::GREY } else if !nv.modified_sym.is_empty() { k::YELLOW } else { k::TEXT });
        if held.get() {
            return;
        }
        *item.borrow_mut() = nv.clone();
        cur.set(nv.num_val);
        ink::set_text(&val_txt, &nv.value_text);
        let show = sl.borrow().as_ref().and_then(|s| s.show.borrow().clone());
        if let Some(show) = show {
            show(nv.num_val);
        }
    }))
}

fn build_list_row(m: &mut Menu, c: &Handle, v: &SettingEntry, ctx: &mut RowStyleCtx) -> Option<RowRefresh> {
    let (x, w, h) = (ctx.x, ctx.w, ctx.h);
    row_backing(m, c, ctx, &v.id);
    let (sb, ow) = (68.0, 480f64.min((w * 0.36).floor()));
    let rx = x + w - sb - 12.0;
    let ox = rx - 10.0 - ow;
    let lx = ox - 10.0 - sb;
    let lbl = draw_row_label(c, ctx, v, x + 24.0, lx - x - 40.0);
    let max_lbl = 8f64.max(((lx - x - 40.0) / (FS_LABEL * 0.48)).floor()) as usize;
    let col = if ctx.dim { k::GREY } else { k::CYAN };
    let obg = k::round_fill(c, ox, 10.0, ow, h - 20.0, col, 0.10, Some(R_CELL));
    let oedge = k::round_edge(c, ox, 10.0, ow, h - 20.0, col, 0.50, Some(R_CELL));
    let otxt = k::text(c, ox + 10.0, 10.0, ow - 20.0, h - 28.0, "", FS_VALUE, if ctx.dim { k::GREY } else { k::YELLOW }, "center", false);
    let mut dots = Vec::new();
    let n_opts = v.list_labels.len();
    if n_opts > 1 && n_opts <= 12 {
        let gap = 6.0;
        let dw = ((ow - 44.0 - (n_opts - 1) as f64 * gap) / n_opts as f64).clamp(10.0, 40.0);
        let total = dw * n_opts as f64 + gap * (n_opts - 1) as f64;
        let dx0 = ox + (ow - total) * 0.5;
        for i in 0..n_opts {
            dots.push(k::rect(c, dx0 + i as f64 * (dw + gap), h - 18.0, dw, 4.0, col, 0.25));
        }
    }
    let state = Rc::new(RefCell::new((v.list_labels.clone(), v.list_idx)));
    let item = Rc::new(RefCell::new(v.clone()));
    let (s2, t2, dots2, dim) = (state.clone(), otxt.clone(), dots, ctx.dim);
    let max_opt = 6f64.max(((ow - 20.0) / (FS_VALUE * 0.48)).floor()) as usize;
    let show: Rc<dyn Fn()> = Rc::new(move || {
        let s = s2.borrow();
        let text = s.0.get(s.1).map_or("?", String::as_str);
        ink::set_text(&t2, &k::clip(text, max_opt));
        for (i, d_h) in dots2.iter().enumerate() {
            let active = i == s.1;
            ink::tint(d_h, if dim { k::GREY } else if active { k::YELLOW } else { k::CYAN });
            ink::opacity(d_h, if active { 0.95 } else { 0.25 });
        }
    });
    show();
    let (s3, sh3, it3) = (state.clone(), show.clone(), item.clone());
    let pick: Rc<dyn Fn(&mut Menu, i64)> = Rc::new(move |m, delta| {
        let target = {
            let s = s3.borrow();
            let n = s.0.len() as i64;
            if n == 0 {
                return;
            }
            ((s.1 as i64 + delta).rem_euclid(n)) as usize
        };
        s3.borrow_mut().1 = target;
        sh3();
        let cur_se = it3.borrow().clone();
        apply_setting_list(m, &cur_se, target);
    });
    if !ctx.dim {
        let p1 = pick.clone();
        let b = step_button(m, c, "mset", &ctx.hh, lx, 10.0, sb, h - 20.0, Ok("left"), true, Rc::new(move |m: &mut Menu, _| p1(m, -1)));
        join_row(ctx, &b, &v.id);
        let p2 = pick.clone();
        let b = button(
            m,
            "mset",
            &ctx.hh,
            ox,
            10.0,
            ow,
            h - 20.0,
            Some(Rc::new(move |m: &mut Menu, _| p2(m, 1))),
            Some(Rc::new(move |hv, _| {
                ink::tint(&obg, if hv { k::YELLOW } else { k::CYAN });
                ink::opacity(&obg, if hv { 0.28 } else { 0.10 });
                k::tint(&oedge, if hv { k::YELLOW } else { k::CYAN }, Some(if hv { 1.0 } else { 0.50 }));
                ink::tint(&otxt, if hv { k::WHITE } else { k::YELLOW });
            })),
        );
        join_row(ctx, &b, &v.id);
        let p3 = pick.clone();
        let b = step_button(m, c, "mset", &ctx.hh, rx, 10.0, sb, h - 20.0, Ok("right"), true, Rc::new(move |m: &mut Menu, _| p3(m, 1)));
        join_row(ctx, &b, &v.id);
    }
    Some(Rc::new(move |nv: &SettingEntry| {
        *item.borrow_mut() = nv.clone();
        *state.borrow_mut() = (nv.list_labels.clone(), nv.list_idx);
        show();
        ink::set_text(&lbl, &k::clip(&row_label_text(nv), max_lbl));
        ink::tint(&lbl, if dim { k::GREY } else if !nv.modified_sym.is_empty() { k::YELLOW } else { k::TEXT });
    }))
}

fn build_action_row(m: &mut Menu, c: &Handle, v: &SettingEntry, ctx: &mut RowStyleCtx) -> Option<RowRefresh> {
    let (x, w, h) = (ctx.x, ctx.w, ctx.h);
    row_backing(m, c, ctx, &v.id);
    let bw = 340.0;
    let bx = x + w - bw - 16.0;
    let lbl = draw_row_label(c, ctx, v, x + 24.0, bx - x - 40.0);
    let max_lbl = 8f64.max(((bx - x - 40.0) / (FS_LABEL * 0.48)).floor()) as usize;
    let col = if ctx.dim { k::GREY } else { k::YELLOW };
    let bbg = k::round_fill(c, bx, 12.0, bw, h - 24.0, col, 0.14, Some(10.0));
    let bedge = k::round_edge(c, bx, 12.0, bw, h - 24.0, col, 0.72, Some(10.0));
    let btxt = k::text(c, bx + 10.0, 12.0, bw - 20.0, h - 24.0, &k::clip(&k::upper(&v.button_text), 20), 28.0, k::WHITE, "center", false);
    let item = Rc::new(RefCell::new(v.clone()));
    if !ctx.dim {
        let it2 = item.clone();
        let lit = ctx.lit.clone();
        let b = button(
            m,
            "mset",
            &ctx.hh,
            bx,
            12.0,
            bw,
            h - 24.0,
            Some(Rc::new(move |m: &mut Menu, _| {
                let cur_se = it2.borrow().clone();
                apply_setting_action(m, &cur_se);
            })),
            Some(Rc::new(move |hv, _| {
                ink::tint(&bbg, if hv { k::YELLOW } else { k::CYAN });
                ink::opacity(&bbg, if hv { 0.36 } else { 0.14 });
                k::tint(&bedge, if hv { k::YELLOW } else { k::CYAN }, Some(if hv { 1.0 } else { 0.72 }));
                ink::tint(&btxt, if hv { k::WHITE } else { k::YELLOW });
                lit(hv);
            })),
        );
        *b.tip.borrow_mut() = Some(v.id.clone());
    }
    Some(Rc::new(move |nv: &SettingEntry| {
        *item.borrow_mut() = nv.clone();
        ink::set_text(&lbl, &k::clip(&row_label_text(nv), max_lbl));
    }))
}

fn build_readonly_row(m: &mut Menu, c: &Handle, v: &SettingEntry, ctx: &mut RowStyleCtx) -> Option<RowRefresh> {
    let (x, w, h) = (ctx.x, ctx.w, ctx.h);
    row_backing(m, c, ctx, &v.id);
    let kw = 380.0;
    let kx = x + w - kw - 16.0;
    draw_row_label(c, ctx, v, x + 24.0, kx - x - 40.0);
    k::round_fill(c, kx, 10.0, kw, h - 20.0, k::ICE, 0.08, Some(10.0));
    k::round_edge(c, kx, 10.0, kw, h - 20.0, k::CYAN, 0.35, Some(10.0));
    let ktxt = k::text(c, kx + 10.0, 10.0, kw - 20.0, h - 20.0, &k::clip(&v.value_text, 24), 28.0, k::YELLOW, "center", false);
    Some(Rc::new(move |nv: &SettingEntry| {
        ink::set_text(&ktxt, &k::clip(&nv.value_text, 24));
    }))
}

fn build_row_widget(m: &mut Menu, c: &Handle, it: &RowCtx, slot: &SlotRef) {
    let (row, held) = {
        let s = slot.borrow();
        (s.row.clone(), s.held.clone())
    };
    match row {
        ListRow::Category { id, label } => build_category_row(m, c, it, &id, &label),
        ListRow::Setting(v) => {
            let mut ctx = RowStyleCtx {
                hh: At { ox: it.vx, oy: it.y, view: Some(it.view.clone()) },
                x: 0.0,
                w: it.cw,
                h: it.h - GAP,
                dim: v.disabled,
                held,
                lit: Rc::new(|_| {}),
            };
            let refresh = match v.kind {
                OptionKind::Bool => build_bool_row(m, c, &v, &mut ctx),
                OptionKind::Int | OptionKind::Float => build_range_row(m, c, &v, &mut ctx),
                OptionKind::List => build_list_row(m, c, &v, &mut ctx),
                OptionKind::Action => build_action_row(m, c, &v, &mut ctx),
                OptionKind::KeyBinding | OptionKind::StringVal | OptionKind::Info => build_readonly_row(m, c, &v, &mut ctx),
            };
            slot.borrow_mut().refresh = refresh;
        }
    }
}

fn row_height(r: &ListRow) -> f64 {
    match r {
        ListRow::Category { .. } => RH_HEAD,
        ListRow::Setting(v) if matches!(v.kind, OptionKind::KeyBinding | OptionKind::StringVal | OptionKind::Info) => RH_SMALL,
        ListRow::Setting(_) => RH,
    }
}

fn flatten_categories(blocks: &[CategoryBlock], collapsed: &HashSet<String>) -> Vec<ListRow> {
    let mut rows = Vec::new();
    for b in blocks {
        if !b.label.is_empty() {
            rows.push(ListRow::Category { id: b.id.clone(), label: b.label.clone() });
            if collapsed.contains(&b.id) {
                continue;
            }
        }
        for se in &b.settings {
            rows.push(ListRow::Setting(se.clone()));
        }
    }
    rows
}

fn rows_signature(rows: &[ListRow]) -> u64 {
    let mut h: u64 = 14695981039346656037;
    let mix = |h: &mut u64, b: &[u8]| {
        for &x in b {
            *h ^= u64::from(x);
            *h = h.wrapping_mul(1099511628211);
        }
    };
    for r in rows {
        match r {
            ListRow::Category { id, label } => {
                mix(&mut h, b"C");
                mix(&mut h, id.as_bytes());
                mix(&mut h, label.as_bytes());
            }
            ListRow::Setting(v) => {
                mix(&mut h, b"S");
                mix(&mut h, v.id.as_bytes());
                mix(&mut h, &[v.kind as u8, u8::from(v.disabled)]);
                mix(&mut h, &(v.list_labels.len() as u32).to_le_bytes());
            }
        }
    }
    h
}

fn mods_signature(mods: &[ModEntry]) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for e in mods {
        for &x in e.key.as_bytes().iter().chain(e.name.as_bytes()).chain(e.badge.as_bytes()) {
            h ^= u64::from(x);
            h = h.wrapping_mul(1099511628211);
        }
        h ^= e.source as u64;
        h = h.wrapping_mul(1099511628211);
    }
    h
}

// ---- Sync left mod sidebar & middle settings list
fn sync_mod_sidebar(m: &mut Menu, force: bool) {
    if m.modsettings.mod_host.is_null() {
        return;
    }
    let sig = mods_signature(&m.modsettings.mods);
    if !force && m.modsettings.mod_sig == Some(sig) {
        let btns: Vec<BtnRef> = m.buttons.iter().filter(|b| b.group == "mmod").cloned().collect();
        repaint_btns(m, &btns);
        return;
    }
    m.modsettings.mod_sig = Some(sig);

    let prev_off = m.modsettings.mod_view.as_ref().map_or(0.0, |v| v.borrow().offset);
    if let Some(old) = m.modsettings.mod_view.take() {
        drop_view(m, &old);
    }
    m.views.retain(|(k0, _)| k0 != "mmods");
    clear_buttons(m, "mmod");
    ink::remove_all(&m.modsettings.mod_host);

    let mut view = View::new(&m.modsettings.mod_host, MOD_X, BODY_Y, WX + MOD_X, WY + BODY_Y, MOD_W, VIEW_H, Style { track: k::CYAN, thumb: k::CYAN, held: k::YELLOW });
    view.enable_mask();
    let mut builds: Vec<RowBuild> = Vec::with_capacity(m.modsettings.mods.len());
    for (i, entry) in m.modsettings.mods.iter().enumerate() {
        let name = entry.name.clone();
        let badge = entry.badge.clone();
        view.add(RH_MOD);
        builds.push(Rc::new(move |m: &mut Menu, c: &Handle, it: RowCtx| {
            let (x, w, h) = (0.0, it.cw, it.h - GAP);
            let bg = k::round_fill(c, x, 0.0, w, h, k::NAVY, 0.24, Some(8.0));
            let edge = k::cut_frame(&mut m.pool, c, x, 0.0, w, h, k::CYAN, 0.24, Some(10.0), Some(1.0));
            let bar = k::rect(c, x + 2.0, 10.0, 6.0, h - 20.0, k::YELLOW, 0.0);
            let bw = 82.0;
            let bx = x + w - bw - 12.0;
            let bbg = k::round_fill(c, bx, 18.0, bw, h - 36.0, k::CYAN, 0.14, Some(8.0));
            let btxt = k::text(c, bx, 18.0, bw, h - 36.0, &k::clip(&badge, 5), 22.0, k::CYAN, "center", false);
            let max_c = 8f64.max(((bx - x - 34.0) / (28.0 * 0.50)).floor()) as usize;
            let lbl = k::text(c, x + 22.0, 0.0, bx - x - 30.0, h, &k::clip(&name, max_c), 28.0, k::TEXT, "left", false);
            let hh = At { ox: it.vx, oy: it.y, view: Some(it.view.clone()) };
            let paint: Paint = Rc::new(move |hv, _| {
                let sel = ACTIVE_MOD_IDX.with(Cell::get) == i;
                let col = if hv || sel { k::YELLOW } else { k::CYAN };
                ink::tint(&bg, if hv || sel { k::YELLOW } else { k::NAVY });
                ink::opacity(&bg, if hv { 0.26 } else if sel { 0.18 } else { 0.24 });
                k::tint(&edge, col, Some(if hv || sel { 0.92 } else { 0.24 }));
                ink::opacity(&bar, if sel { 1.0 } else { 0.0 });
                ink::tint(&lbl, if hv { k::WHITE } else if sel { k::YELLOW } else { k::TEXT });
                ink::tint(&bbg, col);
                ink::tint(&btxt, if hv || sel { k::WHITE } else { k::CYAN });
            });
            let b = button(m, "mmod", &hh, x, 0.0, w, h, Some(Rc::new(move |m: &mut Menu, _| switch_mod(m, i))), Some(paint));
            b.repaint(false);
        }));
    }
    view.scroll_to(prev_off);
    let vref: ViewRef = Rc::new(RefCell::new(view));
    *m.modsettings.current_mod_view.borrow_mut() = Some(vref.clone());
    m.modsettings.mod_view = Some(vref.clone());
    let arrows = m.modsettings.mod_arrows.clone();
    m.views.push(("mmods".to_string(), MView { v: vref, builds, section: m.section.clone(), arrows: arrows.clone(), first: true, last_offset: f64::NAN }));
    update_view(m, "mmods", 0.0, 0);
    repaint_btns(m, &arrows);

    if m.modsettings.mods.is_empty() {
        let msg = if m.modsettings.bridge_loading {
            loc::tr("Поиск модов…", "Scanning mods…")
        } else {
            loc::tr("Моды с настройками не найдены", "No configurable mods found")
        };
        let lines = sd::wrap(&msg, 22);
        k::text(&m.modsettings.mod_host, MOD_X + 20.0, BODY_Y + 60.0, MOD_W - 40.0, 220.0, &lines.join("\n"), 28.0, k::GREY, "center", false);
    }
    sync_status_and_buttons(m);
}

fn sync_settings_list(m: &mut Menu, force_rebuild: bool) {
    if m.modsettings.set_host.is_null() {
        return;
    }
    let rows = flatten_categories(&m.modsettings.categories, &m.modsettings.collapsed);
    let active_mod = m.modsettings.mods.get(m.modsettings.active_mod_idx).cloned();
    let mod_name = active_mod.as_ref().map_or_else(String::new, |e| e.name.clone());
    let badge = active_mod.as_ref().map_or_else(String::new, |e| e.badge.clone());

    m.modsettings.hover_map.clear();
    for r in &rows {
        if let ListRow::Setting(v) = r {
            m.modsettings.hover_map.insert(
                v.id.clone(),
                HoverInfo {
                    mod_name: mod_name.clone(),
                    badge: badge.clone(),
                    category: v.category_label.clone(),
                    label: v.label.clone(),
                    value: v.value_text.clone(),
                    default_val: v.default_text.clone(),
                    description: v.description.clone(),
                    warning: v.warning.clone(),
                    policy: v.policy,
                    disabled: v.disabled,
                    modified_sym: v.modified_sym,
                },
            );
        }
    }

    let sig = rows_signature(&rows);
    shared_lock().row_count = rows.len();

    if !force_rebuild && m.modsettings.sig == Some(sig) && m.modsettings.slots.len() == rows.len() && !rows.is_empty() {
        for (slot, r) in m.modsettings.slots.iter().zip(rows.into_iter()) {
            let refresh = {
                let mut sb = slot.borrow_mut();
                sb.row = r.clone();
                sb.refresh.clone()
            };
            if let (ListRow::Setting(v), Some(rf)) = (r, refresh) {
                rf(&v);
            }
        }
        sync_status_and_buttons(m);
        refresh_desc_panel(m, true);
        return;
    }

    let keep_off = m
        .modsettings
        .set_view
        .as_ref()
        .map(|v| v.borrow().offset)
        .or_else(|| active_mod.as_ref().and_then(|e| m.modsettings.scroll_by_mod.get(&combined_mod_key(e)).copied()))
        .unwrap_or(0.0);

    if let Some(old) = m.modsettings.set_view.take() {
        drop_view(m, &old);
    }
    m.views.retain(|(k0, _)| k0 != "mset");
    clear_buttons(m, "mset");
    ink::remove_all(&m.modsettings.set_host);
    m.modsettings.slots.clear();
    m.modsettings.sig = Some(sig);

    if rows.is_empty() {
        *m.modsettings.current_set_view.borrow_mut() = None;
        let msg = if m.modsettings.bridge_loading {
            loc::tr("Загрузка настроек мода…", "Loading mod settings…")
        } else if m.modsettings.mods.is_empty() {
            let ms_ok = has_mod_settings_rtti();
            let cet_ok = BRIDGE_SEEN.load(Ordering::Relaxed);
            format!(
                "{}\n\n{}\n• Mod Settings (RTTI): {}\n• CET Bridge (Native Settings / MCM): {}\n• Native Settings UI: {}   • MCM API: {}\n\n{}",
                loc::tr(
                    "Сейчас не зарегистрировано ни одного мода с настройками.",
                    "No configurable mods are currently registered.",
                ),
                loc::tr("Обнаруженные фреймворки:", "Detected frameworks:"),
                if ms_ok { loc::tr("активен", "active") } else { loc::tr("не найден", "not found") },
                if cet_ok { loc::tr("подключён", "connected") } else { loc::tr("ожидание / нет CET", "waiting / no CET") },
                if m.modsettings.has_nsui { loc::tr("да", "yes") } else { loc::tr("нет", "no") },
                if m.modsettings.has_mcm { loc::tr("да", "yes") } else { loc::tr("нет", "no") },
                loc::tr(
                    "Если моды установлены, но не появились, проверьте r6\\logs\\redscript_rCURRENT.log и red4ext\\logs\\red4ext-*.log на отсутствующие зависимости.",
                    "If mods are installed but missing, check r6\\logs\\redscript_rCURRENT.log and red4ext\\logs\\red4ext-*.log for missing dependencies.",
                ),
            )
        } else {
            loc::tr("У этого мода нет отображаемых параметров.", "This mod has no visible settings.")
        };
        let box_bg = k::round_fill(&m.modsettings.set_host, SET_X + 60.0, BODY_Y + 80.0, SET_W - 120.0, 560.0, k::NAVY, 0.35, Some(16.0));
        ink::opacity(&box_bg, 0.35);
        k::cut_frame(&mut m.pool, &m.modsettings.set_host, SET_X + 60.0, BODY_Y + 80.0, SET_W - 120.0, 560.0, k::CYAN, 0.40, Some(14.0), Some(1.5));
        top_text(&m.modsettings.set_host, SET_X + 100.0, BODY_Y + 120.0, SET_W - 200.0, &msg, 30.0, SOFT);
        sync_status_and_buttons(m);
        refresh_desc_panel(m, true);
        return;
    }

    let mut view = View::new(&m.modsettings.set_host, SET_X, BODY_Y, WX + SET_X, WY + BODY_Y, SET_W, VIEW_H, Style { track: k::CYAN, thumb: k::CYAN, held: k::YELLOW });
    view.enable_mask();

    let mut builds: Vec<RowBuild> = Vec::with_capacity(rows.len());
    for r in rows {
        view.add(row_height(&r));
        let slot: SlotRef = Rc::new(RefCell::new(RowSlot { row: r, held: Rc::new(Cell::new(false)), refresh: None }));
        m.modsettings.slots.push(slot.clone());
        builds.push(Rc::new(move |m: &mut Menu, c: &Handle, it: RowCtx| build_row_widget(m, c, &it, &slot)));
    }
    view.scroll_to(keep_off);
    let vref: ViewRef = Rc::new(RefCell::new(view));
    *m.modsettings.current_set_view.borrow_mut() = Some(vref.clone());
    m.modsettings.set_view = Some(vref.clone());
    let arrows = m.modsettings.set_arrows.clone();
    m.views.push(("mset".to_string(), MView { v: vref, builds, section: m.section.clone(), arrows: arrows.clone(), first: true, last_offset: f64::NAN }));
    update_view(m, "mset", 0.0, 0);
    repaint_btns(m, &arrows);
    sync_status_and_buttons(m);
    refresh_desc_panel(m, true);
}

fn sync_status_and_buttons(m: &mut Menu) {
    let ms_dirty = has_mod_settings_rtti() && ms_changes_requested();
    let has_pending = ms_dirty || m.modsettings.has_drafts;
    let defaults_armed = m.time < m.modsettings.confirm_defaults_until;
    shared_lock().dirty = has_pending;

    APPLY_LIT.with(|c| c.set(has_pending));
    RESET_LIT.with(|c| c.set(has_pending));
    DEFAULTS_ARMED.with(|c| c.set(defaults_armed));

    let mut to_repaint = Vec::new();
    for opt in [&m.modsettings.apply_btn, &m.modsettings.reset_btn, &m.modsettings.defaults_btn] {
        if let Some(b) = opt.as_ref() {
            to_repaint.push(b.clone());
        }
    }
    repaint_btns(m, &to_repaint);

    if !m.modsettings.fw_txt.is_null() {
        let mut tags = Vec::new();
        if has_mod_settings_rtti() {
            tags.push("Mod Settings");
        }
        if m.modsettings.has_mcm {
            tags.push("MCM");
        }
        if m.modsettings.has_nsui {
            tags.push("Native Settings");
        }
        let s = if tags.is_empty() {
            format!("{} {}", m.modsettings.mods.len(), loc::tr("мод.", "mod(s)"))
        } else {
            format!("{}  •  {} {}", tags.join(" + "), m.modsettings.mods.len(), loc::tr("мод.", "mod(s)"))
        };
        ink::set_text(&m.modsettings.fw_txt, &k::clip(&s, 60));
    }

    if !m.modsettings.status_pill_txt.is_null() {
        let (msg, col, show) = if m.modsettings.bridge_loading {
            (loc::tr("Синхронизация с CET…", "Syncing CET bridge…"), k::CYAN, true)
        } else if has_pending {
            (loc::tr("* Есть неприменённые изменения", "* Unapplied changes pending"), k::YELLOW, true)
        } else {
            (String::new(), k::CYAN, false)
        };
        ink::visible(&m.modsettings.status_pill_bg, show);
        for e in &m.modsettings.status_pill_edge {
            ink::visible(e, show);
        }
        ink::visible(&m.modsettings.status_pill_txt, show);
        if show {
            ink::tint(&m.modsettings.status_pill_bg, col);
            k::tint(&m.modsettings.status_pill_edge, col, Some(0.90));
            ink::tint(&m.modsettings.status_pill_txt, col);
            ink::set_text(&m.modsettings.status_pill_txt, &k::clip(&msg, 42));
        }
    }

    if !m.modsettings.desc_summary.is_null() {
        let text = if has_pending {
            loc::tr("Нажмите A (Применить) или X (Сбросить)", "Press A (Apply) or X (Reset)")
        } else {
            loc::tr("Изменения применяются и сохраняются", "Changes apply and persist automatically")
        };
        ink::set_text(&m.modsettings.desc_summary, &text);
        ink::tint(&m.modsettings.desc_summary, if has_pending { k::YELLOW } else { k::GREY });
    }
}

fn refresh_desc_panel(m: &mut Menu, force: bool) {
    if m.modsettings.desc_body.is_null() {
        return;
    }
    let info = m.modsettings.hovered_key.as_ref().and_then(|k0| m.modsettings.hover_map.get(k0)).cloned();
    if !force && info == m.modsettings.last_hover_info {
        return;
    }
    m.modsettings.last_hover_info = info.clone();

    let wrap_chars = ((DESC_W - 56.0) / (FS_DESC * 0.62)).floor().max(16.0) as usize;
    match info {
        Some(h) => {
            let crumb = if h.category.is_empty() {
                format!("[{}] {}", h.badge, k::upper(&h.mod_name))
            } else {
                format!("[{}] {}  /  {}", h.badge, k::upper(&h.mod_name), k::upper(&h.category))
            };
            ink::set_text(&m.modsettings.desc_cat, &k::clip(&crumb, 34));
            let title_lines = sd::wrap(&h.label, ((DESC_W - 56.0) / (34.0 * 0.62)).floor().max(12.0) as usize);
            ink::set_text(&m.modsettings.desc_title, &title_lines.into_iter().take(2).collect::<Vec<_>>().join("\n"));
            ink::tint(&m.modsettings.desc_title, if h.disabled { k::GREY } else { k::WHITE });

            let mut val_line = h.value.clone();
            if !h.default_val.is_empty() && h.default_val != h.value {
                val_line.push_str(&format!(" ({}: {})", loc::tr("умолч.", "def"), h.default_val));
            }
            if !h.modified_sym.is_empty() {
                val_line = format!("{} {}", h.modified_sym, val_line);
            }
            ink::set_text(&m.modsettings.desc_val, &k::clip(&val_line, 34));
            ink::tint(&m.modsettings.desc_val, if h.disabled { k::GREY } else { k::YELLOW });

            let body_src = if h.description.is_empty() {
                loc::tr("Дополнительное описание отсутствует.", "No additional description.")
            } else {
                h.description.clone()
            };
            let body_lines: Vec<String> = sd::wrap(&body_src, wrap_chars).into_iter().take(13).collect();
            ink::set_text(&m.modsettings.desc_body, &body_lines.join("\n"));
            ink::tint(&m.modsettings.desc_body, if h.description.is_empty() { k::GREY } else { SOFT });

            if !h.warning.is_empty() {
                let w_lines: Vec<String> = sd::wrap(&h.warning, wrap_chars).into_iter().take(4).collect();
                ink::set_text(&m.modsettings.desc_warn, &w_lines.join("\n"));
                ink::visible(&m.modsettings.desc_warn, true);
            } else {
                ink::set_text(&m.modsettings.desc_warn, "");
                ink::visible(&m.modsettings.desc_warn, false);
            }

            let (pol_txt, pol_col) = match h.policy {
                Policy::ConfirmationRequired => (loc_key_or("LocKey#76947", &loc::tr("(Требуется подтверждение)", "(Confirmation Required)")), k::YELLOW),
                Policy::RestartRequired => (loc_key_or("LocKey#76948", &loc::tr("(Требуется перезапуск игры)", "(Restart Required)")), k::RED),
                Policy::LoadLastCheckpoint => (loc::tr("(Требуется загрузка контрольной точки)", "(Reload Last Checkpoint Required)"), k::RED),
                Policy::Immediate => (String::new(), k::CYAN),
            };
            if !pol_txt.is_empty() {
                let p_lines: Vec<String> = sd::wrap(&pol_txt, wrap_chars).into_iter().take(3).collect();
                ink::set_text(&m.modsettings.desc_policy, &p_lines.join("\n"));
                ink::tint(&m.modsettings.desc_policy, pol_col);
                ink::visible(&m.modsettings.desc_policy, true);
            } else {
                ink::set_text(&m.modsettings.desc_policy, "");
                ink::visible(&m.modsettings.desc_policy, false);
            }
        }
        None => {
            let active = m.modsettings.mods.get(m.modsettings.active_mod_idx);
            let cat_txt = active.map_or_else(String::new, |e| format!("[{}] {}", e.badge, k::upper(&e.name)));
            ink::set_text(&m.modsettings.desc_cat, &k::clip(&cat_txt, 34));
            let title = active
                .map(|e| e.name.clone())
                .unwrap_or_else(|| loc::tr("НАСТРОЙКИ МОДОВ", "MOD SETTINGS"));
            ink::set_text(&m.modsettings.desc_title, &k::clip(&title, 26));
            ink::tint(&m.modsettings.desc_title, k::WHITE);
            ink::set_text(&m.modsettings.desc_val, "");
            let desc = active
                .filter(|e| !e.desc.is_empty())
                .map(|e| e.desc.clone())
                .unwrap_or_else(|| m.tx("hint"));
            let hint_lines = sd::wrap(&desc, wrap_chars);
            ink::set_text(&m.modsettings.desc_body, &hint_lines.into_iter().take(12).collect::<Vec<_>>().join("\n"));
            ink::tint(&m.modsettings.desc_body, k::GREY);
            ink::set_text(&m.modsettings.desc_warn, "");
            ink::visible(&m.modsettings.desc_warn, false);
            ink::set_text(&m.modsettings.desc_policy, "");
            ink::visible(&m.modsettings.desc_policy, false);
        }
    }
}

pub(super) fn hover(m: &mut Menu, hovered: &[BtnRef]) {
    if !m.modsettings.active || m.modsettings.desc_body.is_null() {
        return;
    }
    let mut key: Option<String> = None;
    for b in hovered {
        if let Some(t) = b.tip.borrow().as_ref().filter(|t| !t.is_empty()) {
            key = Some(t.clone());
            if !b.passive.get() {
                break;
            }
        }
    }
    if key == m.modsettings.hovered_key {
        return;
    }
    m.modsettings.hovered_key = key;
    refresh_desc_panel(m, false);
}

// ---- UI chrome helpers
fn top_text(parent: &Handle, x: f64, y: f64, w: f64, s: &str, size: f64, col: [f64; 3]) -> Handle {
    let t = k::text(parent, x, y, w, size * 1.4, s, size, col, "left", false);
    ink::v2(&t, "SetAnchorPoint", 0.0, 0.0);
    ink::move_to(&t, x, y);
    if let Some(v) = crate::script_call::enum_value("textVerticalAlignment", "Top") {
        ink::call(&t, "SetVerticalAlignment", &[crate::script_call::Value::U64(v as u64)]);
    }
    t
}

fn hud_icon(host: &Handle, part: &str, x: f64, y: f64, size: f64, col: [f64; 3]) -> Handle {
    k::image(host, x, y, size, size, ATLAS_HUD_HINTS, part, Some(col), 1.0)
}

#[allow(clippy::too_many_arguments)]
fn action_btn(
    m: &mut Menu,
    host: &Handle,
    hh: &At,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    icon_part: Option<&str>,
    text: &str,
    key: &str,
    accent: [f64; 3],
    dynamic_mode: u8,
    f: Act,
) -> BtnRef {
    let bg = k::round_fill(host, x, y, w, h, accent, 0.14, Some(10.0));
    let edge = k::round_edge(host, x, y, w, h, accent, 0.72, Some(10.0));
    let icon_h = icon_part.map(|part| hud_icon(host, part, x + 14.0, y + (h - 36.0) * 0.5, 36.0, accent));
    let (tx, tw, align) = if icon_part.is_some() { (x + 56.0, w - 66.0, "left") } else { (x + 10.0, w - 20.0, "center") };
    let max_c = 6f64.max((tw / (24.0 * 0.50)).floor()) as usize;
    let base_label = k::clip(&k::upper(text), max_c);
    let confirm_label = k::clip(&loc::tr("ПОДТВЕРДИТЬ?", "CONFIRM?"), max_c);
    let lbl = k::text(host, tx, y, tw, h, &base_label, 25.0, k::WHITE, align, false);
    let b = button(
        m,
        "p1",
        hh,
        x,
        y,
        w,
        h,
        Some(f),
        Some(Rc::new(move |hov, _| {
            let (col, bg_op, edge_op, txt_col, txt_str) = match dynamic_mode {
                1 => {
                    let lit = APPLY_LIT.with(Cell::get);
                    let c = if hov || lit { k::YELLOW } else { k::CYAN };
                    (c, if hov { 0.38 } else if lit { 0.28 } else { 0.10 }, if hov || lit { 1.0 } else { 0.50 }, if hov || lit { k::WHITE } else { k::TEXT }, base_label.as_str())
                }
                2 => {
                    let lit = RESET_LIT.with(Cell::get);
                    let c = if hov { k::YELLOW } else if lit { k::CYAN } else { k::GREY };
                    (c, if hov { 0.30 } else if lit { 0.16 } else { 0.05 }, if hov || lit { 1.0 } else { 0.30 }, if hov || lit { k::WHITE } else { k::GREY }, base_label.as_str())
                }
                3 => {
                    let armed = DEFAULTS_ARMED.with(Cell::get);
                    let c = if hov || armed { k::YELLOW } else { accent };
                    let s = if armed { confirm_label.as_str() } else { base_label.as_str() };
                    (c, if hov { 0.36 } else if armed { 0.28 } else { 0.14 }, if hov || armed { 1.0 } else { 0.72 }, if hov || armed { k::WHITE } else { k::TEXT }, s)
                }
                _ => {
                    let c = if hov { k::YELLOW } else { accent };
                    (c, if hov { 0.34 } else { 0.14 }, if hov { 1.0 } else { 0.72 }, if hov { k::YELLOW } else { k::WHITE }, base_label.as_str())
                }
            };
            ink::tint(&bg, col);
            ink::opacity(&bg, bg_op);
            k::tint(&edge, col, Some(edge_op));
            ink::set_text(&lbl, txt_str);
            ink::tint(&lbl, txt_col);
            if let Some(ic) = icon_h.as_ref() {
                ink::tint(ic, col);
            }
        })),
    );
    *b.key.borrow_mut() = Some(key.to_string());
    b
}

/// Draw the full-window native VR Mod Settings UI directly on `m.layer_panel`.
pub(super) fn draw(m: &mut Menu, layer: &Handle, _frame_pose: Option<(V3, V3, V3)>) {
    if !m.modsettings.active {
        enter(m);
    }
    m.modsettings.panel = Handle::null();
    m.modsettings.mod_host = Handle::null();
    m.modsettings.set_host = Handle::null();
    m.modsettings.mod_view = None;
    m.modsettings.set_view = None;
    *m.modsettings.current_mod_view.borrow_mut() = None;
    *m.modsettings.current_set_view.borrow_mut() = None;
    m.modsettings.mod_arrows.clear();
    m.modsettings.set_arrows.clear();
    m.modsettings.slots.clear();
    m.modsettings.sig = None;
    m.modsettings.mod_sig = None;
    m.modsettings.last_hover_info = None;
    m.modsettings.apply_btn = None;
    m.modsettings.reset_btn = None;
    m.modsettings.defaults_btn = None;

    let panel = ink::canvas(layer, WX, WY, WW, WH);
    glass(m, &panel, WW, WH, Some((WX, WY)));
    k::round_fill(&panel, 12.0, 12.0, WW - 24.0, WH - 24.0, k::NAVY, 0.72, Some(18.0));
    m.modsettings.panel = panel.clone();

    let hh = at(WX, WY);

    // ---- Title bar
    let title = k::upper(&m.tx("modSettings"));
    k::text(&panel, 30.0, TITLE_Y, 920.0, TITLE_H, &title, 48.0, k::WHITE, "left", false);
    m.modsettings.fw_txt = k::text(&panel, 960.0, TITLE_Y + 8.0, 1180.0, TITLE_H - 12.0, "", 28.0, k::CYAN, "left", false);
    k::rect(&panel, 24.0, TITLE_Y + TITLE_H + 2.0, WW - 48.0, 2.0, k::ICE, 0.22);

    // Pending status pill (top-right)
    let pill_w = 840.0;
    let pill_x = WW - pill_w - 30.0;
    let pill_y = TITLE_Y + 8.0;
    let pill_h = 48.0;
    m.modsettings.status_pill_bg = k::round_fill(&panel, pill_x, pill_y, pill_w, pill_h, k::YELLOW, 0.16, Some(22.0));
    m.modsettings.status_pill_edge = k::round_edge(&panel, pill_x, pill_y, pill_w, pill_h, k::YELLOW, 0.85, Some(22.0));
    m.modsettings.status_pill_txt = k::text(&panel, pill_x + 18.0, pill_y, pill_w - 36.0, pill_h, "", 26.0, k::YELLOW, "center", false);
    ink::visible(&m.modsettings.status_pill_bg, false);
    for e in &m.modsettings.status_pill_edge {
        ink::visible(e, false);
    }
    ink::visible(&m.modsettings.status_pill_txt, false);

    // ---- Left column: Mods list backing + scroll arrows
    k::round_fill(&panel, MOD_X - 6.0, BODY_Y - 6.0, MOD_W + 12.0, VIEW_H + 12.0, k::ICE, 0.04, Some(14.0));
    k::cut_frame(&mut m.pool, &panel, MOD_X - 6.0, BODY_Y - 6.0, MOD_W + 12.0, VIEW_H + 12.0, k::CYAN, 0.30, Some(12.0), Some(1.0));
    let cur_mod = m.modsettings.current_mod_view.clone();
    let cur_mod_fn: Rc<dyn Fn() -> Option<ViewRef>> = Rc::new(move || cur_mod.borrow().clone());
    let maw = (MOD_W - 12.0) / 2.0;
    m.modsettings.mod_arrows = vec![
        arrow_bar_of(m, &panel, "p1", &hh, MOD_X, ARROW_Y, maw, ARROW_H_MS, true, cur_mod_fn.clone()),
        arrow_bar_of(m, &panel, "p1", &hh, MOD_X + maw + 12.0, ARROW_Y, maw, ARROW_H_MS, false, cur_mod_fn),
    ];
    m.modsettings.mod_host = ink::canvas(&panel, 0.0, 0.0, WW, WH);

    // ---- Middle column: Active mod settings + scroll arrows
    let cur_set = m.modsettings.current_set_view.clone();
    let cur_set_fn: Rc<dyn Fn() -> Option<ViewRef>> = Rc::new(move || cur_set.borrow().clone());
    let saw = (SET_W - 16.0) / 2.0;
    m.modsettings.set_arrows = vec![
        arrow_bar_of(m, &panel, "p1", &hh, SET_X, ARROW_Y, saw, ARROW_H_MS, true, cur_set_fn.clone()),
        arrow_bar_of(m, &panel, "p1", &hh, SET_X + saw + 16.0, ARROW_Y, saw, ARROW_H_MS, false, cur_set_fn),
    ];
    m.modsettings.set_host = ink::canvas(&panel, 0.0, 0.0, WW, WH);

    // ---- Right column: Description & details pane
    k::round_fill(&panel, DESC_X, BODY_Y, DESC_W, DESC_H, k::ICE, 0.05, Some(R_CELL));
    k::cut_frame(&mut m.pool, &panel, DESC_X, BODY_Y, DESC_W, DESC_H, k::CYAN, 0.45, Some(16.0), Some(1.5));
    let px = DESC_X + 24.0;
    let pw = DESC_W - 48.0;
    m.modsettings.desc_cat = top_text(&panel, px, BODY_Y + 24.0, pw, "", 23.0, k::CYAN);
    m.modsettings.desc_title = top_text(&panel, px, BODY_Y + 64.0, pw, "", 34.0, k::WHITE);
    m.modsettings.desc_val = top_text(&panel, px, BODY_Y + 166.0, pw, "", 26.0, k::YELLOW);
    k::rect(&panel, px, BODY_Y + 216.0, pw, 2.0, k::CYAN, 0.28);
    m.modsettings.desc_body = top_text(&panel, px, BODY_Y + 236.0, pw, "", FS_DESC, SOFT);
    m.modsettings.desc_warn = top_text(&panel, px, BODY_Y + 790.0, pw, "", 25.0, k::YELLOW);
    m.modsettings.desc_policy = top_text(&panel, px, BODY_Y + 950.0, pw, "", 26.0, k::YELLOW);
    k::rect(&panel, px, BODY_Y + DESC_H - 150.0, pw, 2.0, k::ICE, 0.22);
    m.modsettings.desc_summary = top_text(&panel, px, BODY_Y + DESC_H - 130.0, pw, "", 23.0, k::GREY);

    // ---- Bottom VR Hints & Action Bar
    k::rect(&panel, 24.0, BAR_Y - 6.0, WW - 48.0, 2.0, k::ICE, 0.18);
    let hint_items = [
        ("rs_vertical", loc::tr("Прокрутка списка", "Scroll list")),
        ("rt", loc::tr("Палец / луч: выбрать", "Finger / ray: select")),
        ("vr_grip_l", loc::tr("LB / RB: моды", "LB / RB: mods")),
    ];
    let hint_w = |s: &str| 42.0 + (s.chars().count() as f64 * 15.5).clamp(120.0, 380.0);
    let total_hw: f64 = hint_items.iter().map(|(_, l)| hint_w(l)).sum::<f64>() + 48.0 * (hint_items.len() - 1) as f64;
    let mut hx = ((WW - total_hw) * 0.5).max(80.0);
    for (part, label) in &hint_items {
        hud_icon(&panel, part, hx, BAR_Y + 2.0, 36.0, k::CYAN);
        let lw = (label.chars().count() as f64 * 15.5).clamp(120.0, 380.0);
        k::text(&panel, hx + 44.0, BAR_Y + 2.0, lw, 36.0, label, 26.0, k::TEXT, "left", false);
        hx += 44.0 + lw + 48.0;
    }

    let y_btn = BAR_Y + 50.0;
    let h_btn = 72.0;
    let close_lbl = loc_key_or("Common-Access-Close", &loc::tr("ЗАКРЫТЬ", "CLOSE"));
    let apply_lbl = loc_key_or("UI-ResourceExports-Apply", &loc::tr("ПРИМЕНИТЬ", "APPLY"));
    let reset_lbl = loc_key_or("UI-Settings-Reset", &loc::tr("СБРОСИТЬ", "RESET"));
    let defaults_lbl = loc_key_or("UI-Settings-Defaults", &loc::tr("ПО УМОЛЧАНИЮ", "DEFAULTS"));

    let specs: [(&str, Option<&str>, String, [f64; 3], f64, u8, Act); 7] = [
        ("msClose", Some("b"), close_lbl, k::RED, 280.0, 0, Rc::new(|m, _| super::menu_main::close(m))),
        ("msBack", Some("menu"), loc::tr("МЕНЮ", "MENU"), k::CYAN, 235.0, 0, Rc::new(|m, _| super::menu_main::open_section(m, Some("game"), true))),
        ("msModPrev", Some("vr_grip_l"), loc::tr("МОД <", "PREV MOD"), k::CYAN, 255.0, 0, Rc::new(|m, _| step_mod(m, -1))),
        ("msModNext", Some("vr_grip_r"), loc::tr("МОД >", "NEXT MOD"), k::CYAN, 255.0, 0, Rc::new(|m, _| step_mod(m, 1))),
        ("msApply", Some("a"), apply_lbl, k::YELLOW, 310.0, 1, Rc::new(|m, _| do_apply(m))),
        ("msReset", Some("x"), reset_lbl, k::CYAN, 280.0, 2, Rc::new(|m, _| do_reset(m))),
        ("msDefaults", Some("y"), defaults_lbl, k::CYAN, 355.0, 3, Rc::new(|m, _| do_restore_defaults(m, false))),
    ];
    let b_gap = 18.0;
    let total_bw: f64 = specs.iter().map(|s| s.4).sum::<f64>() + b_gap * (specs.len() - 1) as f64;
    let mut bx = ((WW - total_bw) * 0.5).max(24.0);
    for (key, icon, lbl, accent, bw, mode, act) in specs {
        let btn = action_btn(m, &panel, &hh, bx, y_btn, bw, h_btn, icon, &lbl, key, accent, mode, act);
        match mode {
            1 => m.modsettings.apply_btn = Some(btn),
            2 => m.modsettings.reset_btn = Some(btn),
            3 => m.modsettings.defaults_btn = Some(btn),
            _ => {}
        }
        bx += bw + b_gap;
    }

    request_full_refresh(m);
    m.modsettings.poll_at = m.time + 0.50;
}

fn current_btn_mask() -> u16 {
    let mut mask = 0u16;
    for bit in [BTN_A, BTN_B, BTN_X, BTN_Y, BTN_LB, BTN_RB] {
        if cvr_rig::vrik::xinput::face_buttons_held(bit) {
            mask |= bit;
        }
    }
    mask
}

fn find_setting_by_query(m: &Menu, q: &str) -> Option<SettingEntry> {
    let low = q.to_ascii_lowercase();
    for b in &m.modsettings.categories {
        for se in &b.settings {
            if se.id.to_ascii_lowercase() == low || se.label.to_ascii_lowercase() == low {
                return Some(se.clone());
            }
        }
    }
    for b in &m.modsettings.categories {
        for se in &b.settings {
            if se.id.to_ascii_lowercase().contains(&low) || se.label.to_ascii_lowercase().contains(&low) {
                return Some(se.clone());
            }
        }
    }
    None
}

fn process_dev_cmds(m: &mut Menu) {
    let cmds: Vec<DevCmd> = {
        let mut s = shared_lock();
        s.pending_cmd.drain(..).collect()
    };
    for cmd in cmds {
        let reply = match cmd {
            DevCmd::Refresh => {
                request_full_refresh(m);
                format!("refreshed: {} mod(s)", m.modsettings.mods.len())
            }
            DevCmd::SelectMod(q) => {
                let idx = if let Ok(n) = q.parse::<usize>() {
                    (n < m.modsettings.mods.len()).then_some(n)
                } else {
                    let low = q.to_ascii_lowercase();
                    m.modsettings
                        .mods
                        .iter()
                        .position(|e| e.name.to_ascii_lowercase().contains(&low) || e.key.to_ascii_lowercase().contains(&low))
                };
                if let Some(i) = idx {
                    switch_mod(m, i);
                    format!("selected mod[{i}] {}", m.modsettings.mods[i].name)
                } else {
                    format!("mod '{q}' not found (have {})", m.modsettings.mods.len())
                }
            }
            DevCmd::Toggle(q) => match find_setting_by_query(m, &q) {
                Some(se) if se.kind == OptionKind::Bool => {
                    let next = !se.bool_val;
                    apply_setting_bool(m, &se, next);
                    format!("toggled {} -> {next}", se.id)
                }
                Some(se) => format!("{} is not bool ({:?})", se.id, se.kind),
                None => format!("setting '{q}' not found"),
            },
            DevCmd::Set(q, val_s) => match find_setting_by_query(m, &q) {
                Some(se) => match se.kind {
                    OptionKind::Bool => {
                        let next = matches!(val_s.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes");
                        apply_setting_bool(m, &se, next);
                        format!("set {} = {next}", se.id)
                    }
                    OptionKind::Int | OptionKind::Float => {
                        if let Ok(raw) = val_s.parse::<f64>() {
                            let snapped = snap_value(raw, se.num_min.min(se.num_max), se.num_min.max(se.num_max), se.num_step, se.kind == OptionKind::Int);
                            queue_slider(m, &se, snapped, true);
                            format!("set {} = {snapped}", se.id)
                        } else {
                            format!("invalid number '{val_s}'")
                        }
                    }
                    OptionKind::List => {
                        let idx = val_s.parse::<usize>().ok().filter(|&i| i < se.list_labels.len()).or_else(|| {
                            let low = val_s.to_ascii_lowercase();
                            se.list_labels.iter().position(|l| l.to_ascii_lowercase().contains(&low))
                        });
                        if let Some(i) = idx {
                            apply_setting_list(m, &se, i);
                            format!("set {} = [{}] {}", se.id, i, se.list_labels[i])
                        } else {
                            format!("invalid option '{val_s}'")
                        }
                    }
                    _ => format!("{} is read-only ({:?})", se.id, se.kind),
                },
                None => format!("setting '{q}' not found"),
            },
            DevCmd::Step(q, delta) => match find_setting_by_query(m, &q) {
                Some(se) => match se.kind {
                    OptionKind::Int | OptionKind::Float => {
                        let next = snap_value(se.num_val + delta * se.num_step, se.num_min.min(se.num_max), se.num_min.max(se.num_max), se.num_step, se.kind == OptionKind::Int);
                        queue_slider(m, &se, next, true);
                        format!("step {} -> {next}", se.id)
                    }
                    OptionKind::List if !se.list_labels.is_empty() => {
                        let n = se.list_labels.len() as i64;
                        let next = (se.list_idx as i64 + delta.round() as i64).rem_euclid(n) as usize;
                        apply_setting_list(m, &se, next);
                        format!("step {} -> [{}] {}", se.id, next, se.list_labels[next])
                    }
                    _ => format!("cannot step {} ({:?})", se.id, se.kind),
                },
                None => format!("setting '{q}' not found"),
            },
            DevCmd::Action(q) => match find_setting_by_query(m, &q) {
                Some(se) if se.kind == OptionKind::Action => {
                    apply_setting_action(m, &se);
                    format!("invoked action {}", se.id)
                }
                Some(se) => format!("{} is not an action ({:?})", se.id, se.kind),
                None => format!("action '{q}' not found"),
            },
            DevCmd::Apply => {
                do_apply(m);
                "applied".into()
            }
            DevCmd::Reset => {
                do_reset(m);
                "reverted".into()
            }
            DevCmd::Defaults => {
                do_restore_defaults(m, true);
                "defaults restored".into()
            }
        };
        shared_lock().last_dev_reply = reply;
    }
}

/// Per-frame tick while Mod Settings is open.
pub(super) fn update(m: &mut Menu, dt: f64, _c: V3, _r: V3, _u: V3, _moving: bool) {
    if !m.modsettings.active {
        return;
    }
    let now = m.time;
    flush_due_sliders(m, now);
    drain_bridge_responses(m);
    process_dev_cmds(m);

    if m.modsettings.confirm_defaults_until > 0.0 && now >= m.modsettings.confirm_defaults_until {
        m.modsettings.confirm_defaults_until = 0.0;
        sync_status_and_buttons(m);
    }

    // Controller face/shoulder shortcuts (rising edges)
    let mask = current_btn_mask();
    let rising = mask & !m.modsettings.prev_btn_mask;
    m.modsettings.prev_btn_mask = mask;
    if rising != 0 {
        if rising & BTN_B != 0 {
            super::menu_main::close(m);
            return;
        }
        if rising & BTN_LB != 0 {
            step_mod(m, -1);
        } else if rising & BTN_RB != 0 {
            step_mod(m, 1);
        }
        if rising & BTN_A != 0 {
            do_apply(m);
        } else if rising & BTN_X != 0 {
            do_reset(m);
        } else if rising & BTN_Y != 0 {
            do_restore_defaults(m, false);
        }
    }

    // Smooth right-stick Y scrolling (routes to left mod sidebar if pointer is over it, else settings list)
    let sticks = cvr_rig::vrik::vr_menu::map_sticks();
    let ry = f64::from(sticks[3]);
    if ry.abs() > 0.16 {
        let norm = ((ry.abs() - 0.16) / 0.84).clamp(0.0, 1.0);
        let speed = 1350.0 * norm * norm;
        let dy = -ry.signum() * speed * dt;
        let over_sidebar = m.pointer_xy.iter().flatten().any(|&(px, _)| px < WX + MOD_X + MOD_W + 12.0);
        let target = if over_sidebar {
            m.modsettings.mod_view.as_ref().or(m.modsettings.set_view.as_ref())
        } else {
            m.modsettings.set_view.as_ref().or(m.modsettings.mod_view.as_ref())
        };
        if let Some(vref) = target {
            vref.borrow_mut().scroll_by(dy);
        }
    }

    if m.modsettings.dirty_scan || now >= m.modsettings.poll_at {
        let was_dirty = m.modsettings.dirty_scan;
        m.modsettings.dirty_scan = false;
        m.modsettings.poll_at = now + 0.55;
        if let Some(entry) = m.modsettings.mods.get(m.modsettings.active_mod_idx).cloned() {
            if entry.source == ModSource::ModSettings && (was_dirty || m.modsettings.queued_sliders.is_empty()) {
                m.modsettings.categories = scan_ms_schema(&entry);
                m.modsettings.has_drafts = ms_changes_requested();
                sync_settings_list(m, false);
            }
        }
    }
}

/// Dev command CLI: `modsettings [status|refresh|mods|mod <i|name>|list|get <q>|toggle <q>|set <q> <v>|step <q> <d>|action <q>|apply|reset|defaults]`
pub(super) fn dev(arg: &str) -> String {
    let mut parts = arg.split_whitespace();
    let sub = parts.next().unwrap_or("status");
    match sub {
        "status" => {
            let s = shared_lock();
            let ms_direct = scan_ms_mods();
            format!(
                "active={} ms_rtti={} (direct_mods={}) cet_bridge={} mcm={} nsui={} ui_mods={} cur_mod=[{}] '{}' rows={} dirty={} last_reply='{}' err='{}'",
                s.active,
                has_mod_settings_rtti(),
                ms_direct.len(),
                BRIDGE_SEEN.load(Ordering::Relaxed),
                s.has_mcm,
                s.has_nsui,
                s.mod_count,
                s.active_mod_idx,
                s.active_mod_name,
                s.row_count,
                s.dirty,
                s.last_dev_reply,
                s.last_error
            )
        }
        "mods" => {
            let ms_direct = scan_ms_mods();
            let mut out = Vec::new();
            for (i, m0) in ms_direct.iter().enumerate() {
                out.push(format!("[ms:{i}] {} ({})", m0.name, m0.key));
            }
            if let Ok(mut g) = super::menu_main::menu_lock_for_dev() {
                if let Some(m) = g.as_mut() {
                    if m.modsettings.active {
                        out.clear();
                        for (i, e) in m.modsettings.mods.iter().enumerate() {
                            let mark = if i == m.modsettings.active_mod_idx { "*" } else { " " };
                            out.push(format!("{mark}[{i}] [{}] {} ({})", e.badge, e.name, e.key));
                        }
                    }
                }
            }
            if out.is_empty() { "0 mods".into() } else { out.join("; ") }
        }
        "list" => {
            if let Ok(mut g) = super::menu_main::menu_lock_for_dev() {
                if let Some(m) = g.as_mut() {
                    if m.modsettings.active {
                        let mut lines = Vec::new();
                        for b in &m.modsettings.categories {
                            for se in &b.settings {
                                lines.push(format!("{} [{}] {:?} = {}", se.id, se.label, se.kind, se.value_text));
                            }
                        }
                        return if lines.is_empty() { "0 settings".into() } else { lines.join("; ") };
                    }
                }
            }
            // Fallback direct RTTI scan when UI isn't open
            let mods = scan_ms_mods();
            let Some(first) = mods.first() else { return "open 'menu mod_settings' first (0 direct MS mods)".into() };
            let blocks = scan_ms_schema(first);
            let mut lines = Vec::new();
            for b in blocks {
                for se in b.settings {
                    lines.push(format!("{} [{}] {:?} = {}", se.id, se.label, se.kind, se.value_text));
                }
            }
            if lines.is_empty() { "0 settings".into() } else { lines.join("; ") }
        }
        "get" => {
            let q = parts.collect::<Vec<_>>().join(" ");
            if let Ok(mut g) = super::menu_main::menu_lock_for_dev() {
                if let Some(m) = g.as_mut() {
                    if let Some(se) = find_setting_by_query(m, &q) {
                        return format!("{} ({}) kind={:?} val='{}' def='{}' disabled={}", se.id, se.label, se.kind, se.value_text, se.default_text, se.disabled);
                    }
                }
            }
            format!("setting '{q}' not found")
        }
        "refresh" => {
            shared_lock().pending_cmd.push_back(DevCmd::Refresh);
            "queued refresh".into()
        }
        "mod" => {
            let q = parts.collect::<Vec<_>>().join(" ");
            shared_lock().pending_cmd.push_back(DevCmd::SelectMod(q.clone()));
            format!("queued mod '{q}'")
        }
        "toggle" => {
            let q = parts.collect::<Vec<_>>().join(" ");
            shared_lock().pending_cmd.push_back(DevCmd::Toggle(q.clone()));
            format!("queued toggle '{q}'")
        }
        "set" => {
            let Some(q) = parts.next() else { return "usage: modsettings set <id> <val>".into() };
            let val = parts.collect::<Vec<_>>().join(" ");
            shared_lock().pending_cmd.push_back(DevCmd::Set(q.to_string(), val.clone()));
            format!("queued set '{q}' = '{val}'")
        }
        "step" => {
            let Some(q) = parts.next() else { return "usage: modsettings step <id> <delta>".into() };
            let d = parts.next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(1.0);
            shared_lock().pending_cmd.push_back(DevCmd::Step(q.to_string(), d));
            format!("queued step '{q}' by {d}")
        }
        "action" => {
            let q = parts.collect::<Vec<_>>().join(" ");
            shared_lock().pending_cmd.push_back(DevCmd::Action(q.clone()));
            format!("queued action '{q}'")
        }
        "apply" => {
            shared_lock().pending_cmd.push_back(DevCmd::Apply);
            "queued apply".into()
        }
        "reset" => {
            shared_lock().pending_cmd.push_back(DevCmd::Reset);
            "queued reset".into()
        }
        "defaults" => {
            shared_lock().pending_cmd.push_back(DevCmd::Defaults);
            "queued defaults".into()
        }
        _ => "usage: modsettings [status|refresh|mods|mod <i|name>|list|get <q>|toggle <q>|set <q> <v>|step <q> <d>|action <q>|apply|reset|defaults]".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_and_format_float() {
        assert_eq!(snap_value(1.23, 0.0, 10.0, 0.25, false), 1.25);
        assert_eq!(snap_value(5.6, 0.0, 10.0, 1.0, true), 6.0);
        assert_eq!(format_float(1.5, 0.05, ""), "1.50");
        assert_eq!(format_float(1.5, 0.5, "%.3f"), "1.500");
        assert_eq!(format_float(1.5, 1.0, ""), "2");
    }

    #[test]
    fn substitute_percent_matches_mod_settings() {
        assert_eq!(substitute_percent("Speed % (%)", &["10".into(), "m/s".into()]), "Speed 10 (m/s)");
    }

    #[test]
    fn bridge_queue_roundtrip() {
        push_bridge_cmd(serde_json::json!({"op":"refresh"}));
        let polled = bridge_poll();
        assert!(polled.contains("\"refresh\""));
        assert!(bridge_poll().is_empty());
        assert!(bridge_submit("{\"kind\":\"ok\"}"));
        let got = bridge_lock().from_cet.pop_front();
        assert_eq!(got.as_deref(), Some("{\"kind\":\"ok\"}"));
    }
}
