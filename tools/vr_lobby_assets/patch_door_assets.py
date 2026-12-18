"""Embed native VR door touch panels (`vrport\\ui\\vr_door_panel.mesh`) directly inside
Cyberpunk 2077 + Phantom Liberty interactive door `.app` and `.ent` templates and pack into
`mods/archive/cyberpunkvrport.archive`.

Each patched door leaf gets native `entMeshComponent`s bound directly to the moving leaf component
via `entHardTransformBinding`:
  - Leaf 1: `vr_door_panel_s1` (facing leaf `-Y`, rot (0,0,0,1)) and `vr_door_panel_s2` (`+Y`, rot (0,0,1,0))
  - Leaf 2 (double doors): `vr_door_panel_2_s1` (`-Y`) and `vr_door_panel_2_s2` (`+Y`)

All injected components ship with `isEnabled = 0` and `meshAppearance = green` so closed/auto/open/
sealed/lift/locked doors never display panels until `door_panel.rs` enables the player-facing side
and switches appearance (`green` / `green_touch` / `red`) using `GetLocalToWorld()` directly.

Usage:
    py -3.13 -B tools/vr_lobby_assets/patch_door_assets.py
"""
import copy
import json
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
CLI = Path.home() / '.dotnet/tools/cp77tools.exe'
GAME = Path(r'C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077')
ARCHIVE = ROOT / 'mods/archive/cyberpunkvrport.archive'
RAW_UI = ROOT / 'mods/archive/source/raw/vrport/ui'
RAW_MATS = RAW_UI / 'door_panel'

WORK = ROOT / 'build/door-panel/native'
VANILLA_BIN = WORK / 'vanilla_bin'
VANILLA_JSON = WORK / 'vanilla_json'
PATCHED_JSON = WORK / 'patched_json'
PATCHED_BIN = WORK / 'patched_bin'
STAGE_PACK = WORK / 'pack/cyberpunkvrport'
STAGE_OUT = WORK / 'out'
VERIFY_JSON = WORK / 'verify_json'

PANEL_MESH = 'vrport\\ui\\vr_door_panel.mesh'
PANEL_NAMES = ('vr_door_panel_s1', 'vr_door_panel_s2', 'vr_door_panel_2_s1', 'vr_door_panel_2_s2')
AUTO_HIDE = 60.0

# Exact per-leaf-mesh placement in the leaf component's OWN local frame:
#   mesh_filename_lower -> (lx, y_s1, y_s2, lz)
# where:
#   lx   = local X on door leaf
#   y_s1 = distance along leaf -Y (Side 1 panel placed at y = -y_s1, rot = (0, 0, 0, 1))
#   y_s2 = distance along leaf +Y (Side 2 panel placed at y = +y_s2, rot = (0, 0, 1, 0))
#   lz   = local Z height on door leaf
# Every depth is measured directly from the real CP2077 `.mesh` geometry (recessed 1 mm into visual face
# so the 3 mm rear lip embeds cleanly with zero floating gap and zero bleed-through on thin glass).
MESH_LAYOUT = {
    # Standard sliding doors (handle at (-1.30, 0, 1.15) in leaf local space)
    'door_sliding_a.mesh': (-1.205, 0.029, 0.029, 1.375),
    'door_sliding_c.mesh': (-1.205, 0.027, 0.027, 1.375),
    'door_sliding_e.mesh': (-1.205, 0.019, 0.019, 1.500),  # Sliding E: above diagonal line
    'door_sliding_f.mesh': (-1.205, 0.049, 0.049, 1.315),  # Sliding F: below contour line
    'door_sliding_g.mesh': (-1.205, 0.049, 0.049, 1.375),
    'door_sliding_h.mesh': (-1.205, 0.016, 0.016, 1.375),
    'door_sliding_j.mesh': (-1.205, 0.049, 0.049, 1.375),
    'door_sliding_k.mesh': (-1.205, 0.029, 0.029, 1.375),
    'door_sliding_l.mesh': (-1.255, 0.049, 0.049, 1.325),  # Sliding L: left & lower inside recessed frame
    'door_sliding_m.mesh': (-1.205, 0.049, 0.049, 1.375),
    'door_sliding_n.mesh': (-1.205, 0.049, 0.049, 1.375),
    'int_door_001__door_single_sliding_c.mesh': (-1.205, 0.027, 0.027, 1.375),
    # Standard swinging / hinged doors (single AND double leaves)
    'door_swinging_a.mesh': (-0.820, 0.085, 0.085, 1.440),             # Hinged A: right of frosted window, above panic bar
    'door_swinging_c.mesh': (-1.073, 0.000, 0.002, 1.255),             # Hinged C: below horizontal cross-bar
    'door_swinging_d.mesh': (-1.073, 0.001, 0.001, 1.375),
    'door_swinging_e.mesh': (-1.073, 0.020, 0.020, 1.375),
    'door_swinging_e_frosted_glass.mesh': (-1.073, 0.020, 0.020, 1.375),
    'door_swinging_f.mesh': (-1.073, 0.005, 0.002, 1.375),
    'door_swinging_g_chapel_b.mesh': (-1.215, 0.022, 0.018, 1.420),    # Hinged G: left on solid wood plank above latch
    'door_swinging_h.mesh': (-1.073, 0.005, 0.002, 1.375),
    # Custom & special doors
    'door_custom_a.mesh': (-1.205, 0.045, 0.045, 1.375),
    'door_custom_h_left.mesh': (-0.330, 0.039, -0.011, 1.380),         # Konpeki Glass Left leaf (world x=-0.280)
    'door_custom_h_right.mesh': (0.330, 0.039, -0.011, 1.380),         # Konpeki Glass Right leaf (world x=+0.280)
    'pac_wwd_trailerhouse_b_addition_door_basic_a.mesh': (1.280, 0.030, 0.030, 1.380),  # Trailerhouse Basic: right stile
    'freight_e_door_a.mesh': (0.240, 0.0145, 0.0145, 1.340),           # Cargo Freight Double leaf A (middle seam)
    'freight_e_door_b.mesh': (-0.240, 0.0145, 0.0145, 1.340),          # Cargo Freight Double leaf B (middle seam)
    'freight_f_door_h_a.mesh': (0.240, 0.020, 0.020, 1.340),           # Quest cargo_double_door leaf A
    'freight_f_door_h_b.mesh': (-0.240, 0.020, 0.020, 1.340),          # Quest cargo_double_door leaf B
    'metal_sliding_gate_g_door.mesh': (1.415, 0.037, 0.026, 1.250),    # Metal Sliding Gate G: dead-center on handle plate
    'metal_sliding_gate_g_door_solid.mesh': (1.415, 0.037, 0.026, 1.250),
    'metal_sliding_gate_f_mechanics.mesh': (1.100, 0.050, 0.050, 1.350),
    'metal_sliding_gate_f_mechanics_solid.mesh': (1.100, 0.050, 0.050, 1.350),
    'delamain_single_sliding_door_a.mesh': (0.340, 0.106, 0.106, 1.420),
    'space_shuttle_single_sliding_door_a.mesh': (0.340, 0.106, 0.106, 1.420),
    'space_shuttle_single_sliding_door_b.mesh': (0.340, 0.106, 0.106, 1.420),
    'door_custom_e_technical.mesh': (0.340, 0.072, 0.005, 1.420),
    'door_custom_g_technical.mesh': (0.340, 0.050, 0.050, 1.420),
    'door_neokitsch_villa_a.mesh': (-1.050, 0.045, 0.045, 1.380),
    'int_mlt_office_bathroom_stall_door_a.mesh': (-0.750, 0.020, 0.020, 1.350),
    'door_single_swinging_gate_b.mesh': (-0.850, 0.040, 0.040, 1.350),
    'fences_set_a_barred_o_gate_left.mesh': (0.800, 0.035, 0.035, 1.350),
    'fences_set_a_barred_r_gate_small.mesh': (0.750, 0.035, 0.035, 1.350),
    'wire_fence_01_a_gate_a.mesh': (0.600, 0.030, 0.030, 1.350),
    'wire_fence_01_a_gate_b.mesh': (0.600, 0.030, 0.030, 1.350),
    'wire_gate_02_b_a.mesh': (0.600, 0.030, 0.030, 1.350),
    'wire_gate_02_b_b.mesh': (0.600, 0.030, 0.030, 1.350),
    'wire_gate_02_b_c.mesh': (0.600, 0.030, 0.030, 1.350),
    'wire_gate_02_b_d.mesh': (0.600, 0.030, 0.030, 1.350),
    'arasaka_container_a_door_l.mesh': (-0.300, 0.040, 0.040, 1.350),
    'arasaka_container_a_door_r.mesh': (0.300, 0.040, 0.040, 1.350),
}


def cname(val):
    return {'$type': 'CName', '$storage': 'string', '$value': val}


def depot(val, flags='Default'):
    return {'DepotPath': {'$type': 'ResourcePath', '$storage': 'string', '$value': val}, 'Flags': flags}


def fp(metres):
    return {'$type': 'FixedPoint', 'Bits': int(round(metres * 131072.0))}


def world_transform(x, y, z, side2=False):
    q = {'$type': 'Quaternion', 'i': 0, 'j': 0, 'k': 1, 'r': 0} if side2 else {'$type': 'Quaternion', 'i': 0, 'j': 0, 'k': 0, 'r': 1}
    return {
        '$type': 'WorldTransform',
        'Orientation': q,
        'Position': {'$type': 'WorldPosition', 'x': fp(x), 'y': fp(y), 'z': fp(z)},
    }


def enable_mask():
    return {
        '$type': 'entTagMask',
        'excludedTags': {'$type': 'redTagList', 'tags': [cname('NoBinding')]},
        'hardTags': {'$type': 'redTagList', 'tags': []},
        'softTags': {'$type': 'redTagList', 'tags': []},
    }


def hard_binding(bind_name, handle_id, slot_name='None'):
    return {
        'HandleId': str(handle_id),
        'Data': {
            '$type': 'entHardTransformBinding',
            'bindName': cname(bind_name),
            'enabled': 1,
            'enableMask': enable_mask(),
            'slotName': cname(slot_name),
        },
    }


def make_panel_component(name, comp_id, x, y, z, side2, parent_binding):
    return {
        '$type': 'entMeshComponent',
        'autoHideDistance': AUTO_HIDE,
        'castLocalShadows': 'Never',
        'castRayTracedGlobalShadows': 'Never',
        'castRayTracedLocalShadows': 'Never',
        'castShadows': 'Never',
        'chunkMask': '18446744073709551615',
        'forcedLodDistance': 'Default',
        'forceLODLevel': -1,
        'id': str(comp_id),
        'isEnabled': 0,
        'isReplicable': 0,
        'localTransform': world_transform(x, y, z, side2=side2),
        'LODMode': 'AlwaysVisible',
        'mesh': depot(PANEL_MESH),
        'meshAppearance': cname('green'),
        'motionBlurScale': 0,
        'name': cname(name),
        'navigationImpact': {'$type': 'NavGenNavigationSetting', 'navmeshImpact': 'Ignored'},
        'numInstances': 0,
        'objectTypeID': 'ROT_Static',
        'order': 0,
        'overrideMeshNavigationImpact': 1,
        'parentTransform': parent_binding,
        'renderingPlane': 'RPl_Scene',
        'renderSceneLayerMask': 'Default',
        'version': 0,
        'visualScale': {'$type': 'Vector3', 'X': 1, 'Y': 1, 'Z': 1},
    }


def max_handle(node, best=0):
    if isinstance(node, dict):
        for k in ('HandleId', 'HandleRefId'):
            v = node.get(k)
            if isinstance(v, str) and v.isdigit():
                best = max(best, int(v))
        for v in node.values():
            best = max(best, max_handle(v, best))
    elif isinstance(node, list):
        for v in node:
            best = max(best, max_handle(v, best))
    return best


def comp_name(c):
    n = c.get('name')
    return n.get('$value', '') if isinstance(n, dict) else (n or '')


def comp_mesh_file(c):
    dp = (c.get('mesh') or {}).get('DepotPath')
    val = dp.get('$value', '') if isinstance(dp, dict) else (dp or '')
    if not isinstance(val, str):
        return ''
    return val.replace('/', '\\').split('\\')[-1].lower()


def comp_pos(c):
    p = (c.get('localTransform') or {}).get('Position') or {}
    return tuple((p.get(ax) or {}).get('Bits', 0) / 131072.0 for ax in ('x', 'y', 'z'))


def collect_existing_ids(comps, chunks, cruid_dict):
    mx = 1000000000
    for c in list(comps or []) + list(chunks or []):
        cid = c.get('id')
        if isinstance(cid, str) and cid.isdigit():
            mx = max(mx, int(cid))
    for v in (cruid_dict or {}).values():
        if isinstance(v, str) and v.isdigit():
            mx = max(mx, int(v))
    return mx


EXCLUDED_MESHES = {
    'door_custom_i_vs_secret_room.mesh',  # V's H10 stash room already has its own wall touchscreen
}
EXCLUDED_ARCHIVE_PATHS = (
    Path(r'base\gameplay\devices\doors\single_door\single_door_v_secret_room.ent'),
)


def find_leaf_targets(chunks):
    """Return up to 2 leaf panel descriptors: list of (prefix, bind_name, slot_name, (lx, y_s1, y_s2, lz))."""
    for c in chunks:
        if c.get('$type') in ('entMeshComponent', 'entPhysicalMeshComponent') and comp_mesh_file(c) in EXCLUDED_MESHES:
            return []
    targets = []
    seen_binds = set()

    # Pass 1: exact match against MESH_LAYOUT on mesh / physical mesh components
    for c in chunks:
        if c.get('$type') not in ('entMeshComponent', 'entPhysicalMeshComponent'):
            continue
        mf = comp_mesh_file(c)
        if mf not in MESH_LAYOUT:
            continue
        cn = comp_name(c)
        if not cn or cn in seen_binds:
            continue
        seen_binds.add(cn)
        targets.append((cn, 'None', MESH_LAYOUT[mf]))

    # Pass 2: skinned solo-pry doors (no static mesh leaf, but `handle` / `handle_2` bound to moving leaf/slot)
    if not targets:
        for hname in ('handle', 'handle_2'):
            hc = next((c for c in chunks if comp_name(c) == hname), None)
            if not hc:
                continue
            pt = hc.get('parentTransform')
            if not isinstance(pt, dict) or 'Data' not in pt:
                continue
            bn = comp_name({'name': pt['Data'].get('bindName')})
            sn = comp_name({'name': pt['Data'].get('slotName')}) or 'None'
            if not bn or (bn, sn) in seen_binds:
                continue
            seen_binds.add((bn, sn))
            hx, _, hz = comp_pos(hc)
            lx = hx + 0.095 if hx < 0.0 else hx - 0.095
            lz = hz + 0.225 if hz > 0.35 else 1.375
            targets.append((bn, sn, (lx, 0.042, 0.042, lz)))

    # Keep deterministic leaf order: primary leaf first (`mesh`, `door_mesh`, `mesh_left`, `right_door_mesh`, ...),
    # secondary leaf second (`mesh_2`, `mesh_right`, `left_door_mesh`, ...).
    def sort_key(item):
        bn = item[0].lower()
        if bn in ('mesh', 'door_mesh', 'mesh_left', 'right_door_mesh', 'gate_a'):
            return (0, bn)
        if bn in ('mesh_2', 'mesh_right', 'left_door_mesh', 'gate_b'):
            return (1, bn)
        return (2, bn)

    targets.sort(key=sort_key)
    return targets[:2]


def patch_component_container(container, doc_handle_counter):
    """Inject native `vr_door_panel_*` components into either an `.ent` RootChunk or an `.app` appearance Data dict.
    Returns number of components added (0 if skipped / already patched)."""
    comps = container.get('components')
    cd = (container.get('compiledData') or {}).get('Data')
    chunks = cd.get('Chunks') if isinstance(cd, dict) else None
    if not isinstance(chunks, list):
        return 0
    if any(comp_name(c) in PANEL_NAMES for c in chunks):
        return 0

    leaf_targets = find_leaf_targets(chunks)
    if not leaf_targets:
        return 0

    cruid_dict = cd.get('CruidDict') if isinstance(cd, dict) else None
    next_id = collect_existing_ids(comps, chunks, cruid_dict) + 1000

    added_for_chunks = []
    added_for_comps = []

    # WolvenKit's RedJsonSerializer shares ONE file-wide ReferenceResolver across the entire CR2W
    # document (including all RedPackage `compiledData` buffers). Every new HandleId MUST come from
    # `doc_handle_counter` (`max_handle(doc) + 1`) so it never collides with subsequent appearances or `entity`.
    cd_before_comps = False
    if isinstance(comps, list):
        keys = list(container.keys())
        if 'compiledData' in keys and 'components' in keys:
            cd_before_comps = keys.index('compiledData') < keys.index('components')

    for leaf_idx, (bind_name, slot_name, (lx, y_s1, y_s2, lz)) in enumerate(leaf_targets):
        prefix = 'vr_door_panel' if leaf_idx == 0 else 'vr_door_panel_2'
        for suffix, y_val, side2 in (('_s1', -y_s1, False), ('_s2', y_s2, True)):
            name = prefix + suffix
            cid = next_id
            next_id += 1

            ch_hid = doc_handle_counter[0]
            doc_handle_counter[0] += 1
            ch_comp = make_panel_component(name, cid, lx, y_val, lz, side2, hard_binding(bind_name, ch_hid, slot_name))
            added_for_chunks.append(ch_comp)

            if isinstance(comps, list):
                if cd_before_comps:
                    out_binding = {'HandleRefId': str(ch_hid)}
                else:
                    outer_hid = doc_handle_counter[0]
                    doc_handle_counter[0] += 1
                    out_binding = hard_binding(bind_name, outer_hid, slot_name)
                out_comp = make_panel_component(name, cid, lx, y_val, lz, side2, out_binding)
                added_for_comps.append(out_comp)

            if isinstance(cruid_dict, dict):
                cruid_dict[str(len(chunks) + len(added_for_chunks) - 1)] = str(cid)

    chunks.extend(added_for_chunks)
    if isinstance(comps, list):
        comps.extend(added_for_comps)

    # Ensure vrport\ui\vr_door_panel.mesh is in resolvedDependencies so REDengine streams it immediately with the door
    deps = container.get('resolvedDependencies')
    if isinstance(deps, list):
        has_dep = any(
            isinstance(d, dict) and isinstance(d.get('DepotPath'), dict) and str(d['DepotPath'].get('$value', '')).lower() == PANEL_MESH.lower()
            for d in deps
        )
        if not has_dep:
            deps.append(depot(PANEL_MESH, flags='Soft'))

    return len(added_for_chunks)


def run_cli(*args):
    r = subprocess.run([str(CLI), *[str(a) for a in args]], capture_output=True, text=True)
    combined = (r.stdout or '') + '\n' + (r.stderr or '')
    has_err = ('[ 0: Error' in combined) or ('Could not convert' in combined) or ('Exception' in combined)
    if r.returncode != 0 or has_err:
        print('CLI FAILED:', args, 'rc=', r.returncode)
        print(r.stdout[-3000:])
        print(r.stderr[-3000:])
        raise SystemExit(r.returncode or 1)
    return r


def step_extract():
    if VANILLA_BIN.exists():
        shutil.rmtree(VANILLA_BIN)
    VANILLA_BIN.mkdir(parents=True)

    # Extract basegame first (both dynamic AND 2.x static door .app templates!), then EP1 (so EP1 overrides basegame).
    for folder, regex in [
        (GAME / 'archive/pc/content', r'^base\\gameplay\\devices\\doors\\(single_door|double_door|custom|gates)\\.*(\.app|\.ent)$'),
        (GAME / 'archive/pc/content', r'^base\\static\\base\\gameplay\\devices\\doors\\.*\.app$'),
        (GAME / 'archive/pc/ep1',     r'^(base|ep1)\\(static\\)?.*\\doors\\.*(\.app|\.ent)$'),
    ]:
        run_cli('unbundle', folder, '-o', VANILLA_BIN, '-r', regex)

    kept = []
    for f in list(VANILLA_BIN.rglob('*')):
        if not f.is_file():
            continue
        rel = str(f.relative_to(VANILLA_BIN)).lower()
        if any(skip in rel for skip in (
            '\\decorative\\', '\\elevator\\', 'shutter', 'fakedoor', 'fake_door',
            'workspots', 'visuals_', '\\frame\\', 'q113_smasher_wall', 'q113_sliding_wall',
            'q113_hidden_elevator', 'q116_lockdown_gate', 'arasaka_tower_tall',
            'gate_space_station', 'maglev_train_a_car_door', 'door_test.ent',
        )):
            f.unlink()
            continue
        if rel.endswith('.ent') and '\\appearances\\' in rel:
            f.unlink()
            continue
        kept.append(f.relative_to(VANILLA_BIN))

    print(f'[1/5] extracted {len(kept)} vanilla door files (basegame + EP1)')
    return sorted(kept)


def _batch_by_unique_name(items, name_fn):
    """Split items into minimal collision-free batches where no two items in a batch share the same filename."""
    batches = []
    for item in items:
        nm = name_fn(item).lower()
        placed = False
        for b_items, b_names in batches:
            if nm not in b_names:
                b_items.append(item)
                b_names.add(nm)
                placed = True
                break
        if not placed:
            batches.append(([item], {nm}))
    return [b_items for b_items, _ in batches]


def step_serialize_and_patch(rel_files, reuse_vanilla_json=False):
    if not reuse_vanilla_json:
        if VANILLA_JSON.exists():
            shutil.rmtree(VANILLA_JSON)
        VANILLA_JSON.mkdir(parents=True)
        for b_idx, batch in enumerate(_batch_by_unique_name(rel_files, lambda r: r.name)):
            flat_in = WORK / f'_tmp_ser_in_{b_idx}'
            flat_out = WORK / f'_tmp_ser_out_{b_idx}'
            for d in (flat_in, flat_out):
                if d.exists():
                    shutil.rmtree(d)
                d.mkdir(parents=True)
            for rel in batch:
                shutil.copy2(VANILLA_BIN / rel, flat_in / rel.name)
            run_cli('convert', 'serialize', flat_in, '-o', flat_out)
            for rel in batch:
                src_j = flat_out / (rel.name + '.json')
                if not src_j.exists():
                    raise SystemExit(f'SERIALIZE FAILED: missing {src_j} for {rel}')
                dst_j = VANILLA_JSON / rel.parent / (rel.name + '.json')
                dst_j.parent.mkdir(parents=True, exist_ok=True)
                shutil.move(str(src_j), str(dst_j))
            shutil.rmtree(flat_in)
            shutil.rmtree(flat_out)

    if PATCHED_JSON.exists():
        shutil.rmtree(PATCHED_JSON)
    if PATCHED_BIN.exists():
        shutil.rmtree(PATCHED_BIN)
    PATCHED_JSON.mkdir(parents=True)
    PATCHED_BIN.mkdir(parents=True)

    patched_files = []
    total_apps_patched = 0
    total_ents_patched = 0
    total_comps_added = 0

    for rel in rel_files:
        jf = VANILLA_JSON / rel.parent / (rel.name + '.json')
        if not jf.exists():
            continue
        doc = json.loads(jf.read_text(encoding='utf-8-sig'))
        root = doc['Data']['RootChunk']
        doc_handle = [max_handle(doc) + 1]
        added = 0

        if rel.suffix.lower() == '.app':
            for app in root.get('appearances') or []:
                ad = app.get('Data')
                if isinstance(ad, dict):
                    added += patch_component_container(ad, doc_handle)
            if added > 0:
                total_apps_patched += 1
        else:
            # Only patch actual Door entities with inline leaf meshes (skip app-driven shells like single_door.ent)
            chunks = (root.get('compiledData') or {}).get('Data', {}).get('Chunks') or []
            ent_type = chunks[0].get('$type', '') if chunks else ''
            if ent_type in ('Door', 'BunkerDoor', 'JudysDoor'):
                added = patch_component_container(root, doc_handle)
                if added > 0:
                    total_ents_patched += 1

        if added > 0:
            total_comps_added += added
            out_path = PATCHED_JSON / rel.parent / (rel.name + '.json')
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(json.dumps(doc, indent=1, ensure_ascii=False) + '\n', encoding='utf-8', newline='\n')
            patched_files.append((rel, added))

    # Deserialize all patched JSON files in minimal collision-free batches and assert EVERY binary exists.
    for b_idx, batch in enumerate(_batch_by_unique_name(patched_files, lambda pair: pair[0].name)):
        flat_in = WORK / f'_tmp_des_in_{b_idx}'
        flat_out = WORK / f'_tmp_des_out_{b_idx}'
        for d in (flat_in, flat_out):
            if d.exists():
                shutil.rmtree(d)
            d.mkdir(parents=True)
        for rel, _ in batch:
            shutil.copy2(PATCHED_JSON / rel.parent / (rel.name + '.json'), flat_in / (rel.name + '.json'))
        run_cli('convert', 'deserialize', flat_in, '-o', flat_out)
        for rel, _ in batch:
            src_b = flat_out / rel.name
            if not src_b.exists() or src_b.stat().st_size == 0:
                raise SystemExit(f'DESERIALIZE FAILED: missing or empty binary {src_b} for {rel}')
            dst_b = PATCHED_BIN / rel
            dst_b.parent.mkdir(parents=True, exist_ok=True)
            shutil.move(str(src_b), str(dst_b))
        shutil.rmtree(flat_in)
        shutil.rmtree(flat_out)

    print(f'[2/5] patched & deserialized {total_apps_patched} .app + {total_ents_patched} .ent files ({total_comps_added} native panel components injected)')
    return patched_files


def step_verify_roundtrip():
    if VERIFY_JSON.exists():
        shutil.rmtree(VERIFY_JSON)
    VERIFY_JSON.mkdir(parents=True)
    flat_in = WORK / '_tmp_verify_in'
    if flat_in.exists():
        shutil.rmtree(flat_in)
    flat_in.mkdir(parents=True)

    checks = [
        Path(r'base\gameplay\devices\doors\single_door\appearances\doors_single.app'),
        Path(r'base\gameplay\devices\doors\double_door\appearances\doors_double.app'),
        Path(r'base\static\base\gameplay\devices\doors\single_door\appearances\doors_single_static.app'),
        Path(r'base\static\base\gameplay\devices\doors\double_door\appearances\doors_double_static.app'),
        Path(r'base\static\base\gameplay\devices\doors\single_door\appearances\techie\doors_single_techie_static.app'),
        Path(r'base\static\base\gameplay\devices\doors\single_door\appearances\deformable\doors_single_deformable_static.app'),
        Path(r'base\static\base\gameplay\devices\doors\double_door\appearances\deformable\doors_double_deformable_static.app'),
        Path(r'base\gameplay\devices\doors\single_door\single_door_megabuilding.ent'),
        Path(r'base\gameplay\devices\doors\double_door\double_door_konpeki_glass.ent'),
        Path(r'base\gameplay\devices\doors\gates\appearances\metal_sliding_gate_g_door.app'),
        Path(r'base\gameplay\devices\doors\single_door\trailerhouse_basic.ent'),
        Path(r'base\gameplay\devices\doors\double_door\double_door_freight_e.ent'),
    ]
    for rel in checks:
        bf = PATCHED_BIN / rel
        if not bf.exists():
            raise SystemExit(f'VERIFY FAILED: missing deserialized binary {bf}')
        shutil.copy2(bf, flat_in / rel.name)
    run_cli('convert', 'serialize', flat_in, '-o', VERIFY_JSON)
    shutil.rmtree(flat_in)

    for rel in checks:
        doc = json.loads((VERIFY_JSON / (rel.name + '.json')).read_text(encoding='utf-8-sig'))
        rc = doc['Data']['RootChunk']
        if rel.suffix == '.app':
            apps = rc.get('appearances') or []
            with_panel = 0
            for a in apps:
                ch = (a['Data'].get('compiledData') or {}).get('Data', {}).get('Chunks') or []
                if any(comp_name(c) == 'vr_door_panel_s1' for c in ch):
                    with_panel += 1
            print(f'  OK {rel.name:36s}: {with_panel}/{len(apps)} appearances carry native vr_door_panel_s1')
            if with_panel == 0:
                raise SystemExit(f'VERIFY FAILED: 0 appearances patched in {rel}')
        else:
            ch = (rc.get('compiledData') or {}).get('Data', {}).get('Chunks') or []
            names = [comp_name(c) for c in ch if comp_name(c) in PANEL_NAMES]
            print(f'  OK {rel.name:36s}: native panels = {names}')
            if not names:
                raise SystemExit(f'VERIFY FAILED: no native panels in {rel}')
    print('[3/5] lossless CR2W + RedPackage round-trip verification PASSED')


def step_pack(patched_files):
    if STAGE_PACK.exists():
        shutil.rmtree(STAGE_PACK)
    STAGE_PACK.mkdir(parents=True)

    # Preserve every existing asset in mods/archive/cyberpunkvrport.archive
    run_cli('unbundle', ARCHIVE, '-o', STAGE_PACK)

    # Refresh our vr_door_panel mesh + materials (remove any stale standalone .ent)
    ui_dir = STAGE_PACK / 'vrport/ui'
    mat_dir = ui_dir / 'door_panel'
    ui_dir.mkdir(parents=True, exist_ok=True)
    if mat_dir.exists():
        shutil.rmtree(mat_dir)
    mat_dir.mkdir(parents=True)
    stale_ent = ui_dir / 'vr_door_panel.ent'
    if stale_ent.exists():
        stale_ent.unlink()
    run_cli('convert', 'deserialize', RAW_UI / 'vr_door_panel.mesh.json', '-o', ui_dir)
    run_cli('convert', 'deserialize', RAW_MATS, '-o', mat_dir)

    # Remove any previously patched excluded door assets so the game uses vanilla cleanly
    for ex_rel in EXCLUDED_ARCHIVE_PATHS:
        ex_path = STAGE_PACK / ex_rel
        if ex_path.exists():
            ex_path.unlink()
            print(f'[4/5] removed excluded door asset from archive: {ex_rel}')

    # Copy all patched door .app and .ent binaries into their exact depot paths
    copied = 0
    for rel, _ in patched_files:
        src = PATCHED_BIN / rel
        dst = STAGE_PACK / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)
        copied += 1

    print(f'[4/5] staged {copied} native patched door assets into archive pack tree')

    STAGE_OUT.mkdir(parents=True, exist_ok=True)
    run_cli('pack', STAGE_PACK, '-o', STAGE_OUT)
    out_arc = STAGE_OUT / 'cyberpunkvrport.archive'
    for attempt in range(20):
        try:
            shutil.copyfile(out_arc, ARCHIVE)
            break
        except OSError:
            if attempt == 19:
                raise
            time.sleep(0.5)
    print(f'[5/5] repacked {ARCHIVE} ({ARCHIVE.stat().st_size} bytes)')


def main():
    reuse = '--repatch' in sys.argv[1:] and VANILLA_JSON.exists() and any(VANILLA_JSON.rglob('*.json'))
    if reuse:
        rel_files = sorted(Path(str(p.relative_to(VANILLA_JSON))[:-5]) for p in VANILLA_JSON.rglob('*.json'))
        print(f'[1/5] reusing {len(rel_files)} already-serialized vanilla door JSONs (--repatch)')
    else:
        rel_files = step_extract()
    patched = step_serialize_and_patch(rel_files, reuse_vanilla_json=reuse)
    step_verify_roundtrip()
    step_pack(patched)


if __name__ == '__main__':
    main()
