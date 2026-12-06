# H3VR: throwing, catching, the magazine well and the bolt (2026-11-30)

What Hot Dogs, Horseshoes & Hand Grenades 2 (the Quest build the user keeps on the desktop as a zip, main assembly
`Footlong.dll`) does when a held gun is let go, thrown and caught, how its magazine moves in the well, and how a bolt
or a slide cycles by inertia -- read from its own code -- and what the port took from it (gun_flight.rs,
cvr_physhands::loose_body / throw_velocity, reload_mag.rs, gun_sounds.rs).

## How it was read

The APK inside the zip is an IL2CPP build: `assets/bin/Data/Managed/Metadata/global-metadata.dat` (version 39) and
`lib/arm64-v8a/libil2cpp.so` (ARM64, ~170 MB).

- `tools/il2cpp_study/il2cpp_names_v39_elf.py` reads both directly: every type, method and field of the images, the
  method addresses from each image's `Il2CppCodeGenModule` (the module records are found through the ELF's
  `R_AARCH64_RELATIVE` relocation addends: the pointers are not in the file until the loader writes them) and the
  field offsets from the metadata registration. Output: `methods.tsv`, `fields.tsv`, `types.tsv` (outside the repo).
- Auto-analysing the whole ELF in IDA takes more than half an hour; instead `ida_decompile_raw.py` loads only the
  code range the wanted types live in (here VA 0x4c3c000..0x4ff2000, cut from the file at its own base) as a raw
  binary, sets the segment to 64-bit, names every method in it from `methods.tsv`, makes the wanted methods
  functions and runs Hex-Rays on them: about 40 s for 547 methods.
- il2cpp's throw helpers (null reference, index out of range) are calls that never return. IDA's pattern finder
  makes functions that run past them into the next method, so four `MagazineWell` methods came out as one 2000-line
  function; the script now deletes such functions and makes each method from the last one back, bounded at the next
  method's start.
- `il2cpp_annotate.py` replaces `sub_<address>` with `Type__Method` and puts the type's field legend at the head of
  each file; a field substitution (`a1 + 192` -> `_lockThreshold`) makes the bodies readable.

## Letting go and throwing

- **Dropped when the grip opens.** `InteractionHand.CheckIfShouldDrop` (read): a held interactable that is gone or
  inactive is dropped at once (`Drop(1)`); else two checks on the input object (arguments 4 and 5, the hand) keep it
  while either answers true, and when neither does it is dropped (`Drop(0)`). What 4 and 5 stand for, and any
  threshold, is behind that call and was not read. The port keeps the old glued hold as a switch (`xr_weapon_grip_hold`, the overlay's "Hold the gun by the grip").
- **The throw velocity is the peak of a short buffer.** `Throwable` keeps `velocityBuffer` and
  `angularVelocityBuffer` (8 entries each, written every physics step). `GetPeakVelocity` takes the rigidbody's
  current velocity and replaces it with any buffered sample of larger magnitude -- linear and angular each on their
  own. `GetFinalThrowVelocity` scales the linear velocity by `throwVelocityMultiplier` x a global setting x
  the square root of a value looked up on the player (at least 1), the angular one by the same factor clamped to 1, then applies `throwVelMods`.
  Port: `throw_velocity::release` (peak of the last 0.1 s, linear and angular apart), the velocity of the centre of
  mass from the grip's (`v + w x r`).
- **Holding is a force-limited body** (from the fields' names only, the method's body NOT read).
  `Throwable.OnFixedUpdate` drives the held rigidbody to the hand with
  `clampHoldingForces`, `maxHoldingForce`, `maxHoldingTorque`: a heavy gun lags a fast hand and cannot be spun as
  fast. Port: `throw_velocity::Hold` (300 N / 12 N m caps by mass and moment of inertia about the grip), so a rifle
  leaves the hand slower and spinning less than a pistol.
- **The grab is buffered** (from the fields' names; their use not read). `InteractionHand.grabInputBuffer` /
  `grabInputBufferTime`: a grip pressed shortly before
  something comes into reach still grabs it when it arrives. Port: `CATCH_BUFFER` 0.2 s, with a swept reach so a fast
  gun crossing the hand between two frames is caught.

## The magazine well (`MagazineWell`)

Fields (offsets in the instance): `_insertionType` (0 snap, 1 linear, 2 hinge), `_linearInsertionDirection`,
`_linearInsertionDistance`, `_lockThreshold`, `_dropThreshold`, `_dropFree`, `_dropFriction`,
`_dropFrictionIsRough`, `_insertionMargin`, `_extractionMargin`, `_magazineRotationLimits`, `_hasMagCatch`,
`_magCatchForce`, `_magCatchEnterThreshold`, `_magazineIntegrator` (a one-dimensional body: position 0..1 along the
well at +16, velocity at +20), `_magazineLocked`, `_magazineHeld`, the gun's `_gunCenterOfMass`,
`_gunMomentOfInertia`, `_gunVel`, `_gunAccel`.

- **TryInsertMagazine**: refused for an incompatible container, a magazine just removed (`RecentlyRemoved`), one not
  insertable, or turned past `_magazineRotationLimits` (each limit a dot product of a magazine axis and a well axis);
  the insertion position is the magazine's nearest normalised position on the well's line and must be at least
  `-_insertionMargin`. The integrator starts there with zero velocity.
- **Update, unlocked and held**: the magazine follows the hand along the well (the controller pose offset kept from
  the grab, `UpdateControllerPoseOffset`); the hand can move it only along the axis.
- **Update, unlocked and free** (`_dropFree`): the integrator's acceleration along the axis is
  - gravity's component along the well (out positive),
  - the gun's own acceleration as felt in its frame: `UpdateGunVelocityEstimate` differences the well's position
    at the gun's centre of mass every frame and averages the last two accelerations;
  - Coulomb friction against the rest of that acceleration: the friction coefficient is the larger of the
    magazine's and the well's when either is "rough", their mean otherwise; it is applied as a displacement that
    cannot reverse the motion (`|dx| <= friction dt^2` stops it);
  - the catch: past `_magCatchEnterThreshold` and with the release not pressed, `_magCatchForce / mass /
    distance` is added to the friction, so a magazine pushed most of the way in stays there;
  - `GetMagazineSpringAcceleration`: over the last part of the travel the follower spring pushes back, scaled
    by the round count (`Magazine.SpringForceScale(roundCount)` and of one round more).
- **Lock and removal**: released and at or past `_lockThreshold` -> `LockMagazine` (the click). At or below the
  extraction threshold and moving out -> `RemoveMagazine` (a free rigidbody again). A locked magazine is snapped to 1.
- **Release**: the release input (`MagazineRelease`) unlocks; while it is held the catch does not drag.

Port (reload_mag.rs, the pistols with a straight well on the weapon's own basis): the same one-dimensional body on
the well's axis in metres -- gravity and the gun's acceleration (the seat's world position differenced, two frames
averaged, below 4 m/s^2 not felt: the tracking's jitter differenced twice) along the axis, friction 0.4 x the rest,
the catch's 14 m/s^2 drag over the last 30 mm before the lock while B is not held, lock at the seat fraction, the
free fall past the mouth. B unlocks with a 0.25 m/s push; a hand that grips the base takes hold of the magazine and
moves it along the well; an open palm under the base holds it up, and pushes or slaps it in. A gun let go of with
its magazine part way in carries it (the magazine is made the gun's slot's child while it flies).

Which guns (2026-12-01): every gun whose magazine is an entity on a straight well -- the pistols, the rifles whose
magazine the hand pulls (`handPull`: their release is the free hand's trigger, `pullTrigger`, held while the hand takes
the magazine at its base), the guns with a second well axis (`wellAxes`: the magazine runs along the axis the hand
brought it in by) and the guns whose well a cover shuts (an automatic `hatch`: the cover opens when the magazine is
released and the magazine waits at the seat until it is open, going in but not out). A well that points up keeps an
unlocked magazine in it by its weight -- the hand pulls it out, as in H3VR (the Ashura). Still on the old magnet: a
self-seating magazine (`selfSeat`), a cylinder (`eject`), a manual hatch, and three guns opted out in the data
(`mag.well.off`) because the hand could not get their magazine out by the well in the simulator: the Burya's side drum
(the hand held it at the seat and it locked again), the Rasetsu's side magazine (the hand never took hold) and the
Achilles' turned well (`wellTurn`: the well physics turns the magazine and the holding hand as the magnet does, but
the hand lost its hold 42 mm out).


A magazine the hand holds where the release let it go is not locked again until it has gone out past the catch. A
magazine is a thing, an empty one too: put back, it holds what it held, 0 included (a fresh one is another). A dropped
magazine keeps its rounds: lying on a hand, falling, or on the floor (until it is cleared, `litterTime` 3 s off a hand), a
grip closing with the palm at it -- or the closed hand touching it -- takes it back, and while one is coming within
10 cm of the palm in 0.4 s of its fall the hand takes no fresh one; it goes into the hold over 0.12 s. A magazine
pulled before a locked slide is let go takes back the rounds it gave the reserve to be chambered.

## The bolt and the slide by inertia (`CyclicBoltHandle`)

Fields: `maxPullLength`, `cycleDirection`, `enableInertialCycling`, `inertialCycleFriction`,
`inertialCycleStiction`, `oneHandedGrabType`, `physicsVelocity`, `physicsAcceleration`, `inertialMoving`.

`BoltInertialCycle` runs only when the bolt handle is held and the gun itself is not (`oneHandedGrabType == 2`, the
gun hanging from the hand that holds the handle). The bolt's mass (`CyclicBolt.MassKg`) against the gun's compound
mass gives a reduced mass `m_b (M - m_b) / M`; the hand's acceleration times it, less the bolt's weight, projected on
the cycle axis is the drive; the rest of the force, times the friction, opposes it; below `inertialCycleStiction` of
speed (and a quarter of it to keep moving) nothing moves. So a pistol held by its slide racks when the hand is
jerked: the frame runs on by its inertia.

Port (gun_flight.rs `one_hand_rack`): the frame is a mass on the slide's axis that keeps its own speed along the bore;
the hand moves by what it moved, gravity and the recoil spring (a preload of 12 m/s^2 -- more than gravity, so a pistol
hanging from its slide stays home -- and 250 1/s^2 over the travel) change the frame's speed; a pull along the bore runs
it the full travel, the round thrown out and the next chambered (reload.rs `one_hand_rack`). A pull across the bore does
nothing: held by the slide's rear with the muzzle ahead, the pull is back, not down.

## Where a hand takes a thing (`InteractionHand`, `GrabPoint`, `HandPose`, read)

- **The point.** `InteractionHand.GetBestGrabPoint` weighs every active point the hand may use (`allowHandedness`,
  `CheckGrabEnabledModifiers`): minus the distance from the hand's hover position to the nearest point of its shape
  (`GetNearestDistance`; three times that inside a grab volume of the held kind); with `rotationWeighting`, times
  `1 + 0.25 * min(angle / 180, 1)`, the angle between the hand's palm and the pose's palm on the point; times
  `grabDistanceMul` and the interactable's own multiplier; twice that when it is held already and `twoHandGrabAllowed` is
  off. The greatest (least negative) weight wins.
- **The pose.** `UpdateBlendedPose` copies `mainPose` for that hand and blends `alternatePoses` in;
  `InteractableGrabPosition` / `InteractableGrabRotation` put the hand at the point's transform times that pose's palm
  position and rotation. It is authored per point and per hand, not solved from the collider.
- **Port** (reload_frame.rs `slide_grips`, gun_flight.rs `catch`): the same weight between the gun's own grip and the
  port's own recorded slide grips; the hold over the slide's top slides along it and is taken turned about (the fields
  `shapeAllowSliding` and `shapeAllowFlip` are there; their use was not read). No pose data of H3VR's is in the port.

## A loose thing on the hands (the port's own)

Not from H3VR, whose bodies PhysX moves. cvr-physhands `part_shape.rs` (the weapon meshes' closed shapes, made by
tools/weapon_shapes in C++), `hand_contact.rs` (the drawn hand's balls, the contacts' solver, rest on a hand, the trigger
guard on a finger) and cvr-ffi's `loose_hands.rs`, used by the gun in flight and by a dropped magazine. While the index
finger is through the guard three constraints hold it that contact and friction alone did not give: square to the
finger, held along it by Coulomb friction (0.6 times what presses the guard on the finger -- the weight across it and
the spin's pull round it -- taken off the slip each step, all of it when that is less: a finger pointing down a
little holds it, one 63 degrees down lets it run off), kept off the knuckle. So the gun is twirled
by the hand's small circles or by the wrist's cone (the controller still, the hand turned 25-30 degrees about the
finger at 4 Hz). The hand that throws a gun stays out of it 0.15 s: its fingers opening after the throw are part of
the throw. Things lie on the palm, on the back of the hand and on the forearm (its balls run from the wrist to the
elbow).

## Impact sounds (`SimpleObjectImpactController`, `ObjectImpacts`, `SoundParamsObjectImpact`)

From the names of the classes, methods and fields only; their bodies were NOT read.

`OnCollisionEnter` queues an impact (`ObjectImpacts.QueueObjectImpactSound`, deduplicated per frame) with the
relative speed mapped to `Intensity` and `Strength` and the other collider's `SurfaceType`; the audio profile picks
the event by surface. Port (gun_sounds.rs): the physics material the probe ray hit picks the surface event (water,
glass, wood, metal, concrete, dirt, carpet, trash, plastic), the object's own event is the gun's or the magazine's
drop sound (loaded or empty), both with the impact speed in Wwise's `ph_impact_velocity` / `ph_collision_intensity`.
