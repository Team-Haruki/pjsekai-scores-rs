use super::tap::Tap;
use super::{NO_NOTE, NoteData, NoteIdx};

/// SUS channel 5 cell codes. Only up, upper left and upper right are flicks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum DirectionalType {
    Up = 1,
    #[deprecated(note = "use DirectionalType::EaseIn for the slide curve marker")]
    Down = 2,
    UpperLeft = 3,
    UpperRight = 4,
    #[deprecated(note = "use DirectionalType::EaseOut for the slide curve marker")]
    LowerLeft = 5,
    #[deprecated(note = "use DirectionalType::EaseOutAlt for the slide curve marker")]
    LowerRight = 6,
}

// Keep the original variants for users who import them directly.
#[allow(deprecated, non_upper_case_globals)]
impl DirectionalType {
    pub const EaseIn: Self = Self::Down;
    pub const EaseOut: Self = Self::LowerLeft;
    pub const EaseOutAlt: Self = Self::LowerRight;

    pub fn from_i32(v: i32) -> Option<DirectionalType> {
        match v {
            1 => Some(DirectionalType::Up),
            2 => Some(DirectionalType::EaseIn),
            3 => Some(DirectionalType::UpperLeft),
            4 => Some(DirectionalType::UpperRight),
            5 => Some(DirectionalType::EaseOut),
            6 => Some(DirectionalType::EaseOutAlt),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Directional {
    pub tap_idx: NoteIdx,
}

impl Default for Directional {
    fn default() -> Self {
        Self::new()
    }
}

impl Directional {
    pub fn new() -> Self {
        Directional { tap_idx: NO_NOTE }
    }

    pub fn is_critical(&self, arena: &[NoteData]) -> bool {
        if self.tap_idx != NO_NOTE {
            let tap_note = &arena[self.tap_idx];
            return Tap::is_critical_type(tap_note.note_type());
        }
        false
    }

    pub fn is_trend(&self, arena: &[NoteData]) -> bool {
        if self.tap_idx != NO_NOTE {
            let tap_note = &arena[self.tap_idx];
            return Tap::is_trend_type(tap_note.note_type());
        }
        false
    }

    pub fn is_tick(&self, arena: &[NoteData]) -> Option<bool> {
        if self.is_none_inner(arena) {
            return None;
        }
        if self.is_trend(arena) {
            return Some(false);
        }
        Some(true)
    }

    fn is_none_inner(&self, _arena: &[NoteData]) -> bool {
        false
    }
}
