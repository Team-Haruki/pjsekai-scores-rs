mod sus;

use num::integer::{div_ceil, div_floor};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use crate::fraction::Fraction;
use crate::line::{BpmDefinition, BpmReference, Line, ParsedItem, TicksPerBeat};
use crate::meta::Meta;
use crate::notes::event::Event;
use crate::notes::slide::SlideType;
use crate::notes::{NoteData, NoteIdx};
use crate::score_json::{ScoreJsonError, parse_score_json};

/// The main score container. Holds all parsed notes in an arena
/// and events in a sorted list.
#[derive(Clone)]
pub struct Score {
    pub meta: Meta,
    /// Arena of all notes; indices are stable after init
    pub notes: Vec<NoteData>,
    /// Linked objects in exact bar order, including guides and hidden nodes,
    /// excluding attachments and combo ticks.
    pub active_notes: Vec<NoteIdx>,
    pub events: Vec<Event>,
    /// Cached timed events (time_fraction, merged_event) — uses Fraction for exact arithmetic
    pub timed_events_cache: Option<Vec<(Fraction, Event)>>,
    /// Cached exact elapsed time for queried bar positions.
    pub time_cache: HashMap<Fraction, Fraction>,
    /// Cached limited-denominator elapsed time for rendering coordinates.
    pub time_f64_cache: HashMap<Fraction, f64>,
}

impl Score {
    pub fn new() -> Self {
        Score {
            meta: Meta::new(),
            notes: Vec::new(),
            active_notes: Vec::new(),
            events: Vec::new(),
            timed_events_cache: None,
            time_cache: HashMap::new(),
            time_f64_cache: HashMap::new(),
        }
    }

    /// Open and parse a score file. `.json` files and JSON-looking content are parsed
    /// as Project SEKAI custom chart JSON; all other files are parsed as `.sus`.
    pub fn open(path: &str) -> io::Result<Score> {
        let content = fs::read_to_string(path)?;
        if path_looks_json(path) || content_looks_json(&content) {
            return Self::parse_json(&content).map_err(invalid_json_data);
        }

        Ok(Self::parse(&content))
    }

    /// Open and parse a .sus file
    pub fn open_sus(path: &str) -> io::Result<Score> {
        let content = fs::read_to_string(path)?;
        Ok(Self::parse(&content))
    }

    /// Open and parse Project SEKAI custom chart JSON
    pub fn open_json(path: &str) -> io::Result<Score> {
        let content = fs::read_to_string(path)?;
        Self::parse_json(&content).map_err(invalid_json_data)
    }

    /// Parse from .sus string content
    pub fn parse(content: &str) -> Score {
        let mut score = Score::new();
        score.init_by_lines(content.lines().map(Line::new));
        score
    }

    /// Parse from Project SEKAI custom chart JSON string content
    pub fn parse_json(content: &str) -> Result<Score, ScoreJsonError> {
        parse_score_json(content)
    }

    /// Parse score string content, auto-detecting JSON-looking content.
    pub fn parse_auto(content: &str) -> Result<Score, ScoreJsonError> {
        if content_looks_json(content) {
            Self::parse_json(content)
        } else {
            Ok(Self::parse(content))
        }
    }

    fn init_by_lines(&mut self, lines: impl Iterator<Item = Line>) {
        let mut bpm_definitions: HashMap<i32, Fraction> = HashMap::new();
        let mut speeds = Vec::new();
        let mut signatures = Vec::new();
        let mut ticks_per_beat = TicksPerBeat::default();

        for line in lines {
            for item in line.parse() {
                match item {
                    ParsedItem::Meta(m) => {
                        self.meta = self.meta.merge(&m);
                    }
                    ParsedItem::TicksPerBeat(tpb) => {
                        ticks_per_beat = tpb;
                    }
                    ParsedItem::SpeedControl(_) => {}
                    ParsedItem::SpeedDefinition(sd) => speeds.extend(sd.items),
                    ParsedItem::Event(e) => {
                        if let Some(length) = e.bar_length {
                            signatures.push((e.bar, length));
                        }
                        self.events.push(e);
                    }
                    ParsedItem::BpmDefinition(BpmDefinition { id, bpm }) => {
                        bpm_definitions.insert(id, bpm);
                    }
                    ParsedItem::BpmReference(BpmReference { bar, id }) => {
                        if let Some(&bpm) = bpm_definitions.get(&id) {
                            self.events.push(Event::new(bar).with_bpm(bpm));
                        }
                    }
                    ParsedItem::Note(note) => {
                        self.notes.push(note);
                    }
                }
            }
        }

        // TIL can precede both the ticks_per_beat request and the signatures.
        signatures.sort_by_key(|&(bar, _)| bar);
        for item in speeds {
            let bar = Fraction::from_integer(item.bar.into());
            let n = signatures.partition_point(|&(start, _)| start <= bar);
            let length = signatures[..n]
                .last()
                .map_or(Fraction::from_integer(4), |&(_, length)| length);
            let beats = Fraction::new(item.tick.into(), ticks_per_beat.0.into());
            // Even with a valid signature, a large bar and tick resolution can
            // overflow the position's numerator. Skip only that speed change.
            if let Some(position) = beats
                .checked_div(length)
                .and_then(|offset| bar.checked_add(offset))
            {
                self.events
                    .push(Event::new(position).with_speed(item.speed));
            }
        }

        self.init_notes();
        self.init_events();
    }

    pub(crate) fn sort_active_notes(&mut self) {
        self.active_notes.sort_by_key(|&idx| self.notes[idx].bar());
    }

    /// Number of judgments, including automatic hold ticks on the eight-per-bar grid.
    /// Guides and hidden nodes do not score, but hidden endpoints still bound holds.
    /// The count saturates at `u64::MAX`.
    pub fn combo_count(&self) -> u64 {
        let mut count: u64 = 0;
        self.for_each_judgment(|judgment| {
            let n = match judgment {
                Judgment::Note(_) => 1,
                Judgment::HoldTicks(ticks) => {
                    u64::try_from(ticks.end - ticks.start).unwrap_or(u64::MAX)
                }
            };
            count = count.saturating_add(n);
        });
        count
    }

    /// Bar position of every judgment counted by [`Score::combo_count`], in order.
    /// Hold ticks whose grid index does not fit in `i64` are left out.
    pub fn combo_bars(&self) -> Vec<Fraction> {
        let mut bars = Vec::new();
        self.for_each_judgment(|judgment| match judgment {
            Judgment::Note(bar) => bars.push(bar),
            Judgment::HoldTicks(ticks) => bars.extend(
                ticks
                    .map_while(|tick| i64::try_from(tick).ok())
                    .map(|tick| Fraction::new(tick, HOLD_TICK_GRID as i64)),
            ),
        });
        bars.sort_unstable();
        bars
    }

    /// Combo reached once every judgment at or before `bar` has been hit, given
    /// the sorted output of [`Score::combo_bars`].
    pub fn combo_at(combo_bars: &[Fraction], bar: Fraction) -> usize {
        combo_bars.partition_point(|&judged| judged <= bar)
    }

    fn for_each_judgment(&self, mut judge: impl FnMut(Judgment)) {
        for &idx in &self.active_notes {
            let note = &self.notes[idx];
            if let Some(slide) = note.as_slide() {
                if slide.decoration || note.note_type() == SlideType::Invisible as i32 {
                    continue;
                }
                if note.note_type() == SlideType::End as i32
                    && let Some(head) = self.notes.get(slide.head_idx)
                {
                    // A relay on a grid point scores separately from its automatic tick.
                    judge(Judgment::HoldTicks(hold_tick_range(head.bar(), note.bar())));
                }
            }
            if !note.is_none(&self.notes) {
                judge(Judgment::Note(note.bar()));
            }
        }
    }

    /// Dedup fully-identical consecutive events (matches Python's `_init_events`,
    /// which uses dataclass-generated `__eq__` comparing all fields).
    /// Events at the same bar with DIFFERENT fields are kept as separate entries.
    pub fn init_events(&mut self) {
        self.events.sort_by(|a, b| {
            a.bar
                .partial_cmp(&b.bar)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let mut merged: Vec<Event> = Vec::new();
        for event in &self.events {
            if let Some(last) = merged.last_mut()
                && events_equal(last, event)
            {
                continue;
            }
            merged.push(event.clone());
        }
        self.events = merged;
        self.timed_events_cache = None;
        self.time_cache.clear();
        self.time_f64_cache.clear();
    }

    /// Compute timed events: (elapsed_time_fraction, merged_event) list
    /// Uses Fraction for exact arithmetic matching Python's Fraction accumulation
    pub fn timed_events(&mut self) -> &[(Fraction, Event)] {
        if let Some(ref cached) = self.timed_events_cache {
            return cached;
        }

        let mut timed: Vec<(Fraction, Event)> = Vec::new();
        let mut t = Fraction::zero();
        let mut e = Event::new(Fraction::zero());
        e.bpm = Some(Fraction::from_integer(120));
        e.bar_length = Some(Fraction::from_integer(4));
        e.sentence_length = Some(4);

        for event in &self.events {
            let bpm = e.bpm.unwrap_or(Fraction::from_integer(120));
            let bar_length = e.bar_length.unwrap_or(Fraction::from_integer(4));
            let delta_bar = event.bar - e.bar;
            t = (t + delta_bar * bar_length * Fraction::from_integer(60) / bpm)
                .limit_denominator(1_000_000_000);
            e = e.merge(event);
            timed.push((t, e.clone()));
        }

        if timed.is_empty() {
            timed.push((Fraction::zero(), e));
        }

        self.timed_events_cache.insert(timed)
    }

    /// Get time and event at a given bar position (binary search).
    /// Matches Python's `bisect.bisect(...) - 1`: picks the LAST entry whose
    /// bar <= target, so duplicate-bar events resolve to the most-merged state.
    pub fn get_timed_event(&mut self, bar: Fraction) -> (Fraction, Event) {
        let timed = self.timed_events();
        let idx = Self::timed_event_index(timed, bar);
        let (ref t, ref e) = timed[idx];
        (Self::time_from_timed_event(*t, e, bar), e.clone())
    }

    pub fn get_time(&mut self, bar: Fraction) -> Fraction {
        if let Some(time) = self.time_cache.get(&bar) {
            return *time;
        }
        let time = {
            let timed = self.timed_events();
            Self::time_at(timed, bar)
        };
        self.time_cache.insert(bar, time);
        time
    }

    pub fn get_event(&mut self, bar: Fraction) -> Event {
        self.get_timed_event(bar).1
    }

    pub fn get_time_delta(&mut self, bar_from: Fraction, bar_to: Fraction) -> Fraction {
        self.get_time(bar_to) - self.get_time(bar_from)
    }

    pub fn get_time_f64(&mut self, bar: Fraction) -> f64 {
        self.get_time(bar).to_f64()
    }

    pub fn get_time_delta_f64(&mut self, bar_from: Fraction, bar_to: Fraction) -> f64 {
        // Limit each operand's denominator before subtraction to keep
        // Ratio<i64> arithmetic within range (raw subtraction of two timed
        // fractions with 10^9 denominators overflows i64 in num * den).
        self.get_limited_time_f64(bar_to) - self.get_limited_time_f64(bar_from)
    }

    fn get_limited_time_f64(&mut self, bar: Fraction) -> f64 {
        if let Some(time) = self.time_f64_cache.get(&bar) {
            return *time;
        }
        let time = self.get_time(bar).limit_denominator(1_000_000).to_f64();
        self.time_f64_cache.insert(bar, time);
        time
    }

    fn time_at(timed: &[(Fraction, Event)], bar: Fraction) -> Fraction {
        let idx = Self::timed_event_index(timed, bar);
        let (ref t, ref e) = timed[idx];
        Self::time_from_timed_event(*t, e, bar)
    }

    fn timed_event_index(timed: &[(Fraction, Event)], bar: Fraction) -> usize {
        let after = timed.partition_point(|probe| probe.1.bar <= bar);
        if after == 0 { 0 } else { after - 1 }
    }

    fn time_from_timed_event(t: Fraction, event: &Event, bar: Fraction) -> Fraction {
        let bpm = event.bpm.unwrap_or(Fraction::from_integer(120));
        let bar_length = event.bar_length.unwrap_or(Fraction::from_integer(4));
        let delta = bar - event.bar;
        (t + bar_length * Fraction::from_integer(60) / bpm * delta).limit_denominator(1_000_000_000)
    }

    /// Inverse: get bar position from elapsed time
    pub fn get_bar_by_time(&mut self, time: f64) -> Fraction {
        let mut t: f64 = 0.0;
        let mut event = Event::new(Fraction::zero());
        event.bpm = Some(Fraction::from_integer(120));
        event.bar_length = Some(Fraction::from_integer(4));
        event.sentence_length = Some(4);

        let events = self.events.clone();
        for i in 0..events.len() {
            event = event.merge(&events[i]);
            if i + 1 == events.len() {
                break;
            }

            let bpm = event.bpm.unwrap_or(Fraction::from_integer(120));
            let bar_length = event.bar_length.unwrap_or(Fraction::from_integer(4));
            let event_time = (bar_length * Fraction::from_integer(60) / bpm
                * (events[i + 1].bar - event.bar))
                .to_f64();

            if t + event_time > time {
                break;
            } else {
                t += event_time;
            }
        }

        let bpm = event.bpm.unwrap_or(Fraction::from_integer(120));
        let bar_length = event.bar_length.unwrap_or(Fraction::from_integer(4));
        let beats_per_second = bpm / (bar_length * Fraction::from_integer(60));
        let delta_time = time - t;
        let bar = event.bar + Fraction::from_f64(delta_time) * beats_per_second;

        bar.limit_denominator(1000000)
    }
}

impl std::str::FromStr for Score {
    type Err = std::convert::Infallible;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Score::parse(s))
    }
}

impl Default for Score {
    fn default() -> Self {
        Score::new()
    }
}

/// Automatic hold ticks per bar.
const HOLD_TICK_GRID: i128 = 8;

/// One scored judgment, or a run of automatic hold ticks given as grid indices.
enum Judgment {
    Note(Fraction),
    HoldTicks(std::ops::Range<i128>),
}

/// Eighth-bar grid indices strictly inside a hold. Widen before scaling
/// because even a representable JSON bar can exceed i64 on the grid.
fn hold_tick_range(start: Fraction, end: Fraction) -> std::ops::Range<i128> {
    let first = div_floor(
        i128::from(*start.numer()) * HOLD_TICK_GRID,
        i128::from(*start.denom()),
    ) + 1;
    let stop = div_ceil(
        i128::from(*end.numer()) * HOLD_TICK_GRID,
        i128::from(*end.denom()),
    );
    first..stop.max(first)
}

fn events_equal(a: &Event, b: &Event) -> bool {
    a.bar == b.bar
        && a.bpm == b.bpm
        && a.bar_length == b.bar_length
        && a.sentence_length == b.sentence_length
        && a.speed == b.speed
        && a.section == b.section
        && a.text == b.text
}

fn path_looks_json(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

fn content_looks_json(content: &str) -> bool {
    content
        .trim_start()
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '{' | '['))
}

fn invalid_json_data(error: ScoreJsonError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}
