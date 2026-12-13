# Who the hands are on: reading the physics hands' contacts with people

For a mod that wants to know where the player's hands touch an NPC: which person, which part of them, where and which
way. Two exports, found by name; no API table, no header, no version. Code:
`rust/crates/cvr-rig/src/vrik/physhands/people_touch.rs` (the pass and `CyberpunkVR_HandContacts`) and
`rust/crates/cvr-physhands/src/people_touch.rs` (the struct, the part names, `CyberpunkVR_PartName`).

## The calls

```c
typedef struct {
    uint64_t entity;     /* the person's EntityID hash */
    uint8_t  part;       /* which of their capsules: CyberpunkVR_PartName(part) */
    uint8_t  handPart;   /* 0 the palm, 1 a finger, 2 the forearm */
    uint8_t  pad[2];
    float    point[3];   /* the game's world, on the person's capsule */
    float    normal[3];  /* out of that capsule, toward the hand */
    float    depth;      /* m in, less the test's own grow: about 0, see below */
    uint32_t touchedMs;  /* ms since the physics step that last met it (the clock's grain is about 16 ms) */
} CvrHandContact;        /* 48 bytes */

typedef uint32_t (*CvrHandContactsFn)(int32_t right, CvrHandContact* out, uint32_t cap);
typedef const char* (*CvrPartNameFn)(uint8_t part);

HMODULE m = GetModuleHandleW(L"cyberpunkvrport.dll");
CvrHandContactsFn contacts = m ? (CvrHandContactsFn)GetProcAddress(m, "CyberpunkVR_HandContacts") : NULL;
CvrPartNameFn partName = m ? (CvrPartNameFn)GetProcAddress(m, "CyberpunkVR_PartName") : NULL;

CvrHandContact c[8];
uint32_t n = contacts ? contacts(1, c, 8) : 0;   /* the right hand */
for (uint32_t i = 0; i < n; ++i) printf("%llx %s\n", c[i].entity, partName(c[i].part));
```

`CyberpunkVR_HandContacts(right, out, cap)` writes what hand `right` (0 the left, any other value the right) is on and
returns the count: at most `cap`, and at most 8 a hand. One entry per person, part and hand part -- of a hand part's
shapes on the same capsule (the fifteen finger segments, say), the deepest. With more than 8, every part the hand is on
gets an entry before a second hand part on one does. 0 when the hand is on nobody or the hands are off.

`CyberpunkVR_PartName(part)` is a static NUL-terminated string, never freed; `""` for a part the table does not have.
Both take any thread.

## When it runs

The test runs on the physics thread, every step a hand is steered, while somebody has called
`CyberpunkVR_HandContacts` within the last second; with nobody asking it costs one atomic load a step. So the first
call after a pause returns 0 and arms it, and the contacts are there from the next physics step: poll it (20 Hz is
plenty) rather than calling it once.

Each step the hand's shapes, grown as the port's own touch test grows them (the palm's box by 1.5 cm, the fingers' and
the forearm's capsules by 1 cm), are tested against each person's capsules; a finger's or the forearm's capsule the port
has parked in the palm (nothing to pose it by) counts as the palm. A contact is kept 100 ms past the last step
that met it, `touchedMs` saying how long ago that was, so a reader at 20 Hz does not miss a touch of one or two steps.
It is a state, not an event: began and ended come from comparing two reads.

A hand that holds somebody still reports them, and the port's own handling of the hands is unchanged by any of this.

## The fields

- `entity`: the person's `EntityID` hash (`GetEntityID`). Entity ids repeat across loads.
- `part`: a place in one name table that covers every body type, so the same number is always the same name. The
  capsules of a person whose bones answer: `head`, `face`, `neck`; down each side of the trunk (left `_l`, then right
  `_r`) `trunk_low`, `trunk_mid`, `trunk_high`, `shoulder`; `chest_front` (only some body types have it); `upper_arm`,
  `forearm`, `hand`; `thigh`, `foot`, `shin`. Without bones, three upright capsules: `fallback_legs`, `fallback_trunk`,
  `fallback_head`. Read the name; the numbers follow the port's table and may change with it.
- `point`: on the surface of the person's capsule, the nearest point to the centre of the hand shape that met it (the
  centre itself in the rare case it is inside the capsule). Where on a long capsule the hand is (which end of a thigh)
  is where `point` lies along it.
- `normal`: the way PhysX would move the hand shape out of the capsule -- out of the person, toward the hand.
- `depth`: the overlap less the grow, floored at 0. **It stays near 0**: the capsules stop the physics hand at the
  person's surface, and the grow is what lets a resting hand read as touching. It is not how far the player's real hand
  went past the surface.

## Who it cannot see

Only the people the port gives capsules to: living NPCs within 1.6 m of the player, at most 4 (`NPC_MAX` in
`cvr-ffi/src/mechanics/hand_collision/people.rs`), not mirror reflections. A fifth person, someone further off, a dead
body, the world, the other hand and the player's own body are never reported.

## Telling a port that has this

The export `CyberpunkVR_HandContacts` exists exactly in the builds that report contacts. No export: an older port --
turn the feature off.
