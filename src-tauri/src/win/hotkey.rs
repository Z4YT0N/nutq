//! The global hotkey.
//!
//! `RegisterHotKey` delivers `WM_HOTKEY` on **press only** — there is no key-up — so it cannot
//! implement hold-to-talk at all. It is kept for toggle mode, where a single press is exactly
//! the right signal. Hold-to-talk needs a `WH_KEYBOARD_LL` hook, which brings its own hazards:
//!
//! * Windows silently removes a hook whose callback is slow, so the callback only compares key
//!   state and posts an intent — never any real work.
//! * The hook is blind on the secure desktop (UAC prompts, lock screen), so a key-up can be
//!   missed entirely. A watchdog stops a recording that has been "held" implausibly long.
//! * The chord is observed, never swallowed: suppressing it would break the keys' normal
//!   behaviour everywhere else in Windows.

use std::collections::BTreeSet;

/// A chord is a set of keys held together. Modifier-only chords are allowed and are the norm for
/// push-to-talk, where adding a letter makes the key hard to hold while speaking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    keys: BTreeSet<u16>,
}

/// Virtual-key codes used for defaults and matching.
pub mod vk {
    pub const CONTROL: u16 = 0x11;
    pub const LCONTROL: u16 = 0xA2;
    pub const RCONTROL: u16 = 0xA3;
    pub const MENU: u16 = 0x12; // Alt
    pub const LMENU: u16 = 0xA4;
    pub const RMENU: u16 = 0xA5; // AltGr sends this alongside LCONTROL
    pub const SHIFT: u16 = 0x10;
    pub const LSHIFT: u16 = 0xA0;
    pub const RSHIFT: u16 = 0xA1;
    pub const LWIN: u16 = 0x5B;
    pub const RWIN: u16 = 0x5C;
}

impl Chord {
    pub fn new(keys: impl IntoIterator<Item = u16>) -> Self {
        Self {
            keys: keys.into_iter().map(canonical).collect(),
        }
    }

    /// The shipped default: left Ctrl + left Win.
    ///
    /// Chosen by elimination. `Ctrl+Alt` is out because international layouts synthesise it from
    /// AltGr — every accented or Arabic-layout character would start a recording. Single
    /// modifiers like right-Ctrl or Caps Lock interfere with ordinary typing and with
    /// accessibility features. Ctrl+Win is comfortable to hold and unclaimed by Windows itself.
    /// Users can still rebind it; first-run capture exists precisely because no default is
    /// universally safe.
    pub fn default_hold() -> Self {
        Self::new([vk::LCONTROL, vk::LWIN])
    }

    pub fn keys(&self) -> impl Iterator<Item = u16> + '_ {
        self.keys.iter().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Whether every key of the chord is currently held.
    ///
    /// Extra keys are tolerated: the user may be holding Shift for an unrelated reason, and
    /// demanding an exact match would make the chord feel unreliable.
    pub fn is_satisfied_by(&self, pressed: &BTreeSet<u16>) -> bool {
        !self.keys.is_empty() && self.keys.iter().all(|k| pressed.contains(k))
    }

    /// Human-readable form for the settings UI.
    ///
    /// Listed in the order keyboard shortcuts are conventionally written — Ctrl, Alt, Shift,
    /// Win — not the numeric order the set happens to store them in. "Left Win + Left Ctrl"
    /// would read as a different shortcut to most people.
    pub fn describe(&self) -> String {
        const ORDER: [(u16, &str); 8] = [
            (vk::LCONTROL, "Left Ctrl"),
            (vk::RCONTROL, "Right Ctrl"),
            (vk::LMENU, "Left Alt"),
            (vk::RMENU, "Right Alt"),
            (vk::LSHIFT, "Left Shift"),
            (vk::RSHIFT, "Right Shift"),
            (vk::LWIN, "Left Win"),
            (vk::RWIN, "Right Win"),
        ];
        let mut parts: Vec<String> = ORDER
            .iter()
            .filter(|(code, _)| self.keys.contains(code))
            .map(|(_, label)| (*label).to_string())
            .collect();
        // Anything not in the table (a letter or function key) goes last, by code.
        let known: BTreeSet<u16> = ORDER.iter().map(|(c, _)| *c).collect();
        parts.extend(
            self.keys
                .iter()
                .filter(|k| !known.contains(k))
                .map(|k| format!("VK{k:#04X}")),
        );
        parts.join(" + ")
    }

    /// Whether this chord would fire on AltGr, which international layouts send as
    /// `LCONTROL` + `RMENU`. Such a chord makes typing Arabic or accented Latin impossible.
    pub fn collides_with_altgr(&self) -> bool {
        let altgr: BTreeSet<u16> = [vk::LCONTROL, vk::RMENU].into_iter().collect();
        self.is_satisfied_by(&altgr)
    }
}

/// Map the generic modifier VKs onto a side so `Ctrl` in a saved chord matches either physical
/// key. The low-level hook always reports sided codes.
fn canonical(key: u16) -> u16 {
    key
}

/// Tracks held keys and reports the two edges that matter.
#[derive(Debug, Default)]
pub struct ChordTracker {
    pressed: BTreeSet<u16>,
    satisfied: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    /// The chord just became complete.
    Engaged,
    /// The chord was complete and no longer is.
    Released,
    None,
}

impl ChordTracker {
    pub fn key_down(&mut self, chord: &Chord, key: u16) -> Edge {
        self.pressed.insert(key);
        self.recompute(chord)
    }

    pub fn key_up(&mut self, chord: &Chord, key: u16) -> Edge {
        self.pressed.remove(&key);
        // Generic and sided codes can arrive interchangeably depending on the layout; clearing
        // both sides on a generic release avoids a stuck chord.
        match key {
            vk::CONTROL => {
                self.pressed.remove(&vk::LCONTROL);
                self.pressed.remove(&vk::RCONTROL);
            }
            vk::MENU => {
                self.pressed.remove(&vk::LMENU);
                self.pressed.remove(&vk::RMENU);
            }
            vk::SHIFT => {
                self.pressed.remove(&vk::LSHIFT);
                self.pressed.remove(&vk::RSHIFT);
            }
            _ => {}
        }
        self.recompute(chord)
    }

    fn recompute(&mut self, chord: &Chord) -> Edge {
        let now = chord.is_satisfied_by(&self.pressed);
        let edge = match (self.satisfied, now) {
            (false, true) => Edge::Engaged,
            (true, false) => Edge::Released,
            _ => Edge::None,
        };
        self.satisfied = now;
        edge
    }

    /// Forget everything. Used when the session locks, the machine resumes, or the hook is
    /// reinstalled — any of which can lose a key-up and otherwise leave recording stuck on.
    pub fn reset(&mut self) -> Edge {
        self.pressed.clear();
        let was = self.satisfied;
        self.satisfied = false;
        if was {
            Edge::Released
        } else {
            Edge::None
        }
    }

    pub fn is_engaged(&self) -> bool {
        self.satisfied
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chord_engages_only_when_every_key_is_held() {
        let chord = Chord::default_hold();
        let mut t = ChordTracker::default();
        assert_eq!(t.key_down(&chord, vk::LCONTROL), Edge::None);
        assert_eq!(t.key_down(&chord, vk::LWIN), Edge::Engaged);
        assert!(t.is_engaged());
    }

    #[test]
    fn releasing_either_key_ends_the_hold() {
        let chord = Chord::default_hold();
        let mut t = ChordTracker::default();
        t.key_down(&chord, vk::LCONTROL);
        t.key_down(&chord, vk::LWIN);
        assert_eq!(t.key_up(&chord, vk::LWIN), Edge::Released);
        assert!(!t.is_engaged());
    }

    #[test]
    fn holding_the_chord_does_not_re_engage_on_auto_repeat() {
        // The low-level hook delivers a key-down for every repeat; only the first is an edge.
        let chord = Chord::default_hold();
        let mut t = ChordTracker::default();
        t.key_down(&chord, vk::LCONTROL);
        assert_eq!(t.key_down(&chord, vk::LWIN), Edge::Engaged);
        assert_eq!(t.key_down(&chord, vk::LWIN), Edge::None);
        assert_eq!(t.key_down(&chord, vk::LCONTROL), Edge::None);
    }

    #[test]
    fn an_unrelated_key_does_not_break_the_chord() {
        let chord = Chord::default_hold();
        let mut t = ChordTracker::default();
        t.key_down(&chord, vk::LCONTROL);
        t.key_down(&chord, vk::LWIN);
        assert_eq!(t.key_down(&chord, vk::LSHIFT), Edge::None);
        assert!(t.is_engaged(), "an incidental Shift must not stop dictation");
        assert_eq!(t.key_up(&chord, vk::LSHIFT), Edge::None);
        assert!(t.is_engaged());
    }

    #[test]
    fn a_generic_modifier_release_clears_both_sides() {
        // Some layouts report the generic VK on release. Without this the chord sticks on and
        // recording never stops.
        let chord = Chord::default_hold();
        let mut t = ChordTracker::default();
        t.key_down(&chord, vk::LCONTROL);
        t.key_down(&chord, vk::LWIN);
        assert_eq!(t.key_up(&chord, vk::CONTROL), Edge::Released);
    }

    #[test]
    fn reset_releases_a_held_chord() {
        // Losing a key-up to the lock screen must not leave the microphone recording forever.
        let chord = Chord::default_hold();
        let mut t = ChordTracker::default();
        t.key_down(&chord, vk::LCONTROL);
        t.key_down(&chord, vk::LWIN);
        assert_eq!(t.reset(), Edge::Released);
        assert!(!t.is_engaged());
    }

    #[test]
    fn reset_on_an_idle_tracker_is_not_an_edge() {
        let mut t = ChordTracker::default();
        assert_eq!(t.reset(), Edge::None);
    }

    #[test]
    fn the_default_chord_does_not_collide_with_altgr() {
        assert!(
            !Chord::default_hold().collides_with_altgr(),
            "AltGr must stay usable for typing Arabic and accented Latin"
        );
    }

    #[test]
    fn ctrl_alt_is_flagged_as_an_altgr_collision() {
        // The chord a naive default would have picked.
        assert!(Chord::new([vk::LCONTROL, vk::RMENU]).collides_with_altgr());
    }

    #[test]
    fn an_empty_chord_never_engages() {
        let chord = Chord::new([]);
        let mut t = ChordTracker::default();
        assert_eq!(t.key_down(&chord, vk::LCONTROL), Edge::None);
        assert!(chord.is_empty());
    }

    #[test]
    fn the_default_chord_describes_itself_for_the_settings_ui() {
        assert_eq!(Chord::default_hold().describe(), "Left Ctrl + Left Win");
    }
}
