//! Merge SUS cells in file order before interpreting any slide channels.
//! Only the linked arena survives parsing. Both rendering and combo counting
//! use that arena, including the attachments for composite notes.

use crate::notes::{
    Directional, DirectionalType, NO_NOTE, NoteBase, NoteData, NoteIdx, Slide, SlideType, Tap,
    TapType,
};

use super::Score;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Category {
    Normal,
    Long,
    Relay,
    Flick,
    Trace,
    HiddenTrace,
    TraceLong,
    HiddenTraceLong,
    TraceFlick,
    Guide,
    GuideEnd,
    GuideHidden,
    HiddenRelay = 13, // 12 is generated on the hold grid, never read from a cell.
    Skip,
}

impl Category {
    fn is_guide(self) -> bool {
        matches!(self, Self::Guide | Self::GuideEnd | Self::GuideHidden)
    }

    fn promote(self, incoming: Self) -> Self {
        use Category::*;
        match (self, incoming) {
            (_, Normal) => self,
            (Trace, Long) => TraceLong,
            (Trace, Flick) => TraceFlick,
            (HiddenTrace, Long) => HiddenTraceLong,
            _ => incoming,
        }
    }
}

struct NoteInfo {
    base: NoteBase,
    time_key: f32,
    category: Category,
    channel: Option<i32>,
    critical: bool,
    direction: DirectionalType,
    curve: Option<DirectionalType>,
    skip: bool,
}

impl NoteInfo {
    fn from_cell(cell: NoteData) -> Option<Self> {
        use Category::*;
        let mut channel = None;
        let mut critical = false;
        let mut direction = DirectionalType::Up;
        let mut curve = None;
        let (base, category) = match cell {
            NoteData::Tap(base, _) => {
                critical = Tap::is_critical_type(base.note_type);
                let category = match TapType::from_i32(base.note_type)? {
                    TapType::Tap | TapType::Critical => Normal,
                    TapType::Skip => Skip,
                    TapType::Skill => return None, // dispatched as an event by Line
                    TapType::Trend | TapType::CriticalTrend => Trace,
                    TapType::Cancel | TapType::CriticalCancel => HiddenTrace,
                };
                (base, category)
            }
            NoteData::Directional(base, _) => {
                let code = DirectionalType::from_i32(base.note_type)?;
                let category = match code {
                    DirectionalType::EaseIn
                    | DirectionalType::EaseOut
                    | DirectionalType::EaseOutAlt => {
                        curve = Some(code);
                        Normal
                    }
                    _ => {
                        direction = code;
                        Flick
                    }
                };
                (base, category)
            }
            NoteData::Slide(base, slide) => {
                channel = Some(slide.channel);
                let category = match (slide.decoration, SlideType::from_i32(base.note_type)?) {
                    (false, SlideType::Start) => Long,
                    (false, SlideType::End) => Normal,
                    (false, SlideType::Relay) => Relay,
                    (false, SlideType::Invisible) => HiddenRelay,
                    (true, SlideType::Start) => Guide,
                    (true, SlideType::End) => GuideEnd,
                    (true, SlideType::Relay | SlideType::Invisible) => GuideHidden,
                };
                (base, category)
            }
        };

        // The client keys its dictionaries by Single(bar + Single(i / n)).
        // Keep the first cell's exact fraction for layout and timing.
        let bar = base.bar.trunc();
        let time_key = bar as f32 + (base.bar.to_f64() - bar as f64) as f32;
        Some(Self {
            base,
            time_key,
            category,
            channel,
            critical,
            direction,
            curve,
            skip: category == Skip,
        })
    }

    fn merge(&mut self, later: Self) {
        // Width and IsSkip are set only on insertion. Channel zero is valid.
        self.category = self.category.promote(later.category);
        self.critical |= later.critical;
        if later.direction != DirectionalType::Up {
            self.direction = later.direction;
        }
        self.curve = later.curve.or(self.curve);
        self.channel = later.channel.or(self.channel);
        if later.base.speed.is_some_and(|speed| speed != 1.0) {
            self.base.speed = later.base.speed;
        }
    }

    fn tap_type(&self) -> Option<TapType> {
        use Category::*;
        match self.category {
            Trace | TraceLong | TraceFlick => Some(if self.critical {
                TapType::CriticalTrend
            } else {
                TapType::Trend
            }),
            HiddenTrace | HiddenTraceLong => Some(if self.critical {
                TapType::CriticalCancel
            } else {
                TapType::Cancel
            }),
            Relay | HiddenRelay => self.skip.then_some(TapType::Skip),
            // Carry guide styling without drawing a second note or tick.
            Guide | GuideHidden if self.critical => Some(TapType::CriticalCancel),
            Guide | GuideHidden if self.curve.is_some() => Some(TapType::Cancel),
            _ => self.critical.then_some(TapType::Critical),
        }
    }

    fn flick(&self) -> Option<DirectionalType> {
        matches!(self.category, Category::Flick | Category::TraceFlick).then_some(self.direction)
    }

    fn tap(&self, kind: TapType) -> NoteData {
        NoteData::Tap(
            NoteBase {
                note_type: kind as i32,
                ..self.base.clone()
            },
            Tap,
        )
    }

    fn directional(&self, kind: DirectionalType, tap_idx: NoteIdx) -> NoteData {
        NoteData::Directional(
            NoteBase {
                note_type: kind as i32,
                ..self.base.clone()
            },
            Directional { tap_idx },
        )
    }
}

impl Score {
    /// Normalize raw SUS cells in `notes`, merging cells at the same time and
    /// lane before linking notes and attachments. Guides merge separately.
    ///
    /// Call this only on raw cells. Calling it on an already linked arena,
    /// including one built from chart JSON, can merge distinct notes and
    /// discard explicit connections.
    pub fn init_notes(&mut self) {
        let mut cells: Vec<_> = self
            .notes
            .drain(..)
            .filter_map(NoteInfo::from_cell)
            .collect();
        self.active_notes.clear();
        self.active_notes.reserve(cells.len());
        // Stable sorting preserves both the first width and lane insertion order.
        cells.sort_by(|a, b| a.time_key.total_cmp(&b.time_key));
        let mut chains = Chains::default();
        let mut slots: Vec<NoteInfo> = Vec::new();
        for cell in cells {
            if slots
                .first()
                .is_some_and(|first| first.time_key != cell.time_key)
            {
                chains.push_time(self, &mut slots);
            }
            // Typically one or two occupied lanes at a time, at most 12 per dictionary.
            if let Some(existing) = slots.iter_mut().find(|n| {
                n.base.lane == cell.base.lane && n.category.is_guide() == cell.category.is_guide()
            }) {
                existing.merge(cell);
            } else {
                slots.push(cell);
            }
        }
        chains.push_time(self, &mut slots);
        // Different exact bars can share a float32 key. Keep the linked arena
        // intact and order only the indices used for layout and timing.
        self.sort_active_notes();
    }

    fn push_attachment(&mut self, note: NoteData) -> NoteIdx {
        let idx = self.notes.len();
        self.notes.push(note);
        idx
    }

    fn push_standalone(&mut self, note: NoteInfo) {
        let active = if let Some(direction) = note.flick() {
            let tap_idx = note
                .tap_type()
                .map_or(NO_NOTE, |kind| self.push_attachment(note.tap(kind)));
            note.directional(direction, tap_idx)
        } else {
            note.tap(note.tap_type().unwrap_or(TapType::Tap))
        };
        self.active_notes.push(self.notes.len());
        self.notes.push(active);
    }

    fn push_slide(
        &mut self,
        note: NoteInfo,
        kind: SlideType,
        channel: i32,
        previous: NoteIdx,
    ) -> NoteIdx {
        let mut slide = Slide::new(channel, note.category.is_guide());
        // Relay critical is entirely inherited via head_idx. Attaching the
        // relay's own critical marker would also turn it into a skip point.
        if let Some(tap) = note.tap_type() {
            slide.tap_idx = self.push_attachment(note.tap(tap));
        }
        let direction = match kind {
            SlideType::End => note.flick(),
            SlideType::Relay | SlideType::Invisible if note.skip => None,
            _ => note.curve,
        };
        if let Some(direction) = direction {
            slide.directional_idx =
                self.push_attachment(note.directional(direction, slide.tap_idx));
        }
        let idx = self.notes.len();
        slide.head_idx = idx;
        if previous != NO_NOTE {
            let prev = self.notes[previous].as_slide_mut().unwrap();
            prev.next_idx = idx;
            slide.head_idx = prev.head_idx;
        }
        self.active_notes.push(idx);
        self.notes.push(NoteData::Slide(
            NoteBase {
                note_type: kind as i32,
                ..note.base
            },
            slide,
        ));
        idx
    }
}

/// Last linked node of each open long or guide. A new head replaces an
/// unfinished chain without connecting the two.
struct Chains {
    normal: [NoteIdx; 16],
    guide: [NoteIdx; 16],
}

impl Default for Chains {
    fn default() -> Self {
        Self {
            normal: [NO_NOTE; 16],
            guide: [NO_NOTE; 16],
        }
    }
}

impl Chains {
    fn push_time(&mut self, score: &mut Score, slots: &mut Vec<NoteInfo>) {
        // AddGuideInfo looks up visual attributes at the same time and lane.
        // The normal object stays independent, with its own width and chain.
        for i in 0..slots.len() {
            if matches!(slots[i].category, Category::Guide | Category::GuideHidden)
                && let Some(normal) = slots
                    .iter()
                    .find(|n| !n.category.is_guide() && n.base.lane == slots[i].base.lane)
            {
                let (critical, curve) = (normal.critical, normal.curve);
                slots[i].critical = critical;
                slots[i].curve = curve;
            }
        }
        for note in slots.drain(..) {
            self.push(score, note);
        }
    }

    fn push(&mut self, score: &mut Score, note: NoteInfo) {
        use Category::*;
        if note.category == Skip {
            return;
        }
        let Some(channel) = note.channel else {
            return score.push_standalone(note);
        };
        let open = if note.category.is_guide() {
            &mut self.guide
        } else {
            &mut self.normal
        };
        let Some(last) = open.get_mut(channel as usize) else {
            return;
        };
        let previous = *last;
        let kind = match note.category {
            Long | TraceLong | HiddenTraceLong | Guide => SlideType::Start,
            Relay | HiddenRelay if previous == NO_NOTE => return,
            Relay => SlideType::Relay,
            HiddenRelay | GuideHidden => SlideType::Invisible,
            GuideEnd => SlideType::End,
            _ if previous == NO_NOTE => return score.push_standalone(note),
            _ => SlideType::End,
        };
        let previous = if kind == SlideType::Start {
            NO_NOTE
        } else {
            previous
        };
        let idx = score.push_slide(note, kind, channel, previous);
        if kind == SlideType::End {
            *last = NO_NOTE;
        } else if kind == SlideType::Start || previous != NO_NOTE {
            *last = idx;
        }
    }
}
