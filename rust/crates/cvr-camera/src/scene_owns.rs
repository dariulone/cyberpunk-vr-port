//! Another mod's workspot scene taken as the port's own cutscenes are (VRSetSceneOwnsCamera): the view takes the heading
//! the mod writes on the player's camera, as a quest scene's animated camera turns it. Bound to the full 64-bit player
//! identity (`PlayerPuppet*`) so VR Recenter keeps an active scene intact while save loads / main-menu transitions and
//! workspot exit drop it cleanly.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneOwnsState {
    pub on: bool,
    pub comfort: bool,
    pub owner: u64,
}

impl SceneOwnsState {
    pub const fn new() -> Self {
        Self {
            on: false,
            comfort: false,
            owner: 0,
        }
    }

    /// Evaluate ownership on a frame without mutating state -> `(owns, comfort)`.
    /// A flag outlives neither the unmounted workspot nor the player entity it was set on.
    pub fn read(self, in_workspot: bool, owner: u64) -> (bool, bool) {
        let held = self.on && in_workspot && owner != 0 && self.owner == owner;
        (held, held && self.comfort)
    }

    /// True when the flag is set but no longer valid on this frame and must be dropped.
    pub fn stale(self, in_workspot: bool, owner: u64) -> bool {
        self.on && !self.read(in_workspot, owner).0
    }

    /// Set or clear ownership. Returns `(accepted, changed)` where `accepted` is the script return value and
    /// `changed` indicates whether state transitioned (for logging).
    pub fn set(&mut self, on: bool, comfort: bool, in_workspot: bool, owner: u64) -> (bool, bool) {
        if !on {
            let was_on = self.on;
            *self = Self::new();
            return (true, was_on);
        }
        if !in_workspot || owner == 0 {
            return (false, false);
        }
        let changed = !self.on || self.comfort != comfort || self.owner != owner;
        self.on = true;
        self.comfort = comfort;
        self.owner = owner;
        (true, changed)
    }

    /// Evaluate this frame's answer and drop the state if stale -> `(owns, comfort, dropped)`.
    pub fn take(&mut self, in_workspot: bool, owner: u64) -> (bool, bool, bool) {
        if self.stale(in_workspot, owner) {
            *self = Self::new();
            return (false, false, true);
        }
        let (owns, comfort) = self.read(in_workspot, owner);
        (owns, comfort, false)
    }
}

#[cfg(test)]
mod tests {
    use super::SceneOwnsState;
    use crate::frames::use_native_main_heading;

    const PLAYER_A: u64 = 0x0000_0151_3A0F_7440;
    const PLAYER_B: u64 = 0x0000_0299_8B10_2200;

    #[test]
    fn a_held_flag_takes_the_native_heading_at_tier_1() {
        let mut st = SceneOwnsState::new();
        assert_eq!(st.set(true, false, true, PLAYER_A), (true, true));
        let (owns, _) = st.read(true, PLAYER_A);
        assert!(owns);
        assert!(use_native_main_heading(false, 1, false, false, owns));
        assert!(!use_native_main_heading(false, 1, false, false, false));
        assert!(!use_native_main_heading(false, 1, true, false, owns), "a device camera keeps its own");
        assert!(!use_native_main_heading(false, 1, false, true, owns), "a braindance keeps its own");
    }

    #[test]
    fn the_flag_is_refused_and_dropped_outside_a_workspot() {
        let mut st = SceneOwnsState::new();
        assert_eq!(st.set(true, true, false, PLAYER_A), (false, false));
        assert_eq!(st.set(true, true, true, 0), (false, false));
        assert_eq!(st.set(true, true, true, PLAYER_A), (true, true));
        assert_eq!(st.read(false, PLAYER_A), (false, false));
        assert!(st.stale(false, PLAYER_A));
        assert_eq!(st.take(false, PLAYER_A), (false, false, true));
        assert_eq!(st.take(true, PLAYER_A), (false, false, false), "stays dropped back in a workspot");
    }

    #[test]
    fn player_identity_change_or_menu_drops_flag_while_same_player_survives_recenter() {
        let mut st = SceneOwnsState::new();
        assert_eq!(st.set(true, true, true, PLAYER_A), (true, true));
        // VR recenter does not change PlayerPuppet*, so ownership remains active.
        assert_eq!(st.take(true, PLAYER_A), (true, true, false));
        // Save load / new player puppet or menu (owner=0) drops ownership cleanly.
        assert!(st.stale(true, PLAYER_B));
        assert!(st.stale(true, 0));
        assert_eq!(st.take(true, PLAYER_B), (false, false, true));
        assert_eq!(st.take(true, PLAYER_A), (false, false, false));
    }

    #[test]
    fn comfort_only_with_the_flag_held_and_idempotent_reset_keeps_state() {
        let mut st = SceneOwnsState::new();
        assert_eq!(st.set(true, true, true, PLAYER_A), (true, true));
        assert_eq!(st.set(true, true, true, PLAYER_A), (true, false));
        assert_eq!(st.read(true, PLAYER_A), (true, true));
        assert_eq!(st.set(true, false, true, PLAYER_A), (true, true));
        assert_eq!(st.read(true, PLAYER_A), (true, false));
        assert_eq!(st.set(false, true, true, PLAYER_A), (true, true));
        assert_eq!(st.set(false, true, true, PLAYER_A), (true, false));
        assert!(!st.stale(false, PLAYER_A));
    }
}
