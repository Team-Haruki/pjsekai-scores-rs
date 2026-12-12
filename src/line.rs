use regex::Regex;
use std::sync::LazyLock;

use crate::fraction::Fraction;
use crate::meta::Meta;
use crate::notes::directional::Directional;
use crate::notes::event::Event;
use crate::notes::slide::Slide;
use crate::notes::tap::{Tap, TapType};
use crate::notes::{NoteBase, NoteData};

// Pre-compiled regex patterns
static RE_META: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#(\w+)\s+(.*)$").unwrap());
static RE_SCORE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#(\w+):\s*(.*)$").unwrap());
static RE_EVENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]{3})02$").unwrap());
static RE_BPM_DEF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^BPM(..)$").unwrap());
static RE_BPM_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]{3})08$").unwrap());
static RE_TIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^TIL(..)$").unwrap());
static RE_SPEED_ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+)'(\d+):([^\s,]+)").unwrap());
static RE_TAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]{3})1([0-9a-z])$").unwrap());
static RE_SLIDE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]{3})3([0-9a-z])([0-9a-fA-F])$").unwrap());
static RE_DIRECTIONAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]{3})5([0-9a-z])$").unwrap());
static RE_DECO_SLIDE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]{3})9([0-9a-z])([0-9a-fA-F])$").unwrap());
static RE_TICKS_PER_BEAT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^"ticks_per_beat\s+(\d+)"$"#).unwrap());

/// BPM definition from the score file
#[derive(Debug, Clone)]
pub struct BpmDefinition {
    pub id: i32,
    pub bpm: Fraction,
}

/// BPM reference at a bar position
#[derive(Debug, Clone)]
pub struct BpmReference {
    pub bar: Fraction,
    pub id: i32,
}

/// Speed definition item
#[derive(Debug, Clone)]
pub struct SpeedDefinitionItem {
    pub bar: i32,
    pub tick: i32,
    pub speed: f64,
}

/// Speed definition
#[derive(Debug, Clone)]
pub struct SpeedDefinition {
    pub id: i32,
    pub items: Vec<SpeedDefinitionItem>,
}

/// Speed control toggle
#[derive(Debug, Clone)]
pub struct SpeedControl {
    pub id: Option<i32>,
}

/// Ticks per beat (usually 480)
#[derive(Debug, Clone, Copy)]
pub struct TicksPerBeat(pub i32);

impl Default for TicksPerBeat {
    fn default() -> Self {
        TicksPerBeat(480)
    }
}

/// Items that can be parsed from a line
pub enum ParsedItem {
    Meta(Box<Meta>),
    TicksPerBeat(TicksPerBeat),
    SpeedControl(SpeedControl),
    SpeedDefinition(SpeedDefinition),
    Event(Event),
    BpmDefinition(BpmDefinition),
    BpmReference(BpmReference),
    Note(NoteData),
}

/// Parse base36 character to integer
fn base36_char(c: char) -> i32 {
    if c.is_ascii_digit() {
        (c as i32) - ('0' as i32)
    } else if c.is_ascii_uppercase() {
        (c as i32) - ('A' as i32) + 10
    } else if c.is_ascii_lowercase() {
        (c as i32) - ('a' as i32) + 10
    } else {
        0
    }
}

/// Parse a two-character base36 string to integer
fn base36_two(s: &str) -> i32 {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() >= 2 {
        base36_char(chars[0]) * 36 + base36_char(chars[1])
    } else if chars.len() == 1 {
        base36_char(chars[0])
    } else {
        0
    }
}

/// Parse score data into (beat_fraction, two-char data) pairs
fn parse_score_data(data: &str) -> Vec<(Fraction, [char; 2])> {
    fn pairs<T: Copy + Into<char>>(items: &[T]) -> Vec<(Fraction, [char; 2])> {
        let cells = items.len().div_ceil(2) as i64;
        items
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .map(|(i, pair)| (i, [pair[0].into(), pair[1].into()]))
            .filter(|(_, pair)| *pair != ['0', '0'])
            .map(|(i, pair)| (Fraction::new(i as i64, cells), pair))
            .collect()
    }

    let data = data.trim_matches('"');
    if data.is_ascii() {
        pairs(data.as_bytes())
    } else {
        pairs(&data.chars().collect::<Vec<char>>())
    }
}

/// `[A-Za-z0-9_]`, the ASCII characters of the regex class `\w`.
fn is_ascii_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// What `RE_META` and `RE_SCORE` make of a trimmed line whose header and the
/// character after it are ASCII: the line type with the header and data, or
/// `Some(None)` for a comment. `None` when the regexes have to decide: a
/// non-ASCII character is in the way, or the data holds a line feed, which
/// their `.` does not match.
fn split_ascii_line(line: &str) -> Option<Option<(LineType, &str, &str)>> {
    let Some(rest) = line.strip_prefix('#') else {
        return Some(None);
    };
    let bytes = rest.as_bytes();
    let end = bytes
        .iter()
        .position(|byte| !is_ascii_word(*byte))
        .unwrap_or(bytes.len());
    let Some(&delimiter) = bytes.get(end) else {
        // A bare `#HEADER`.
        return Some(None);
    };
    if !delimiter.is_ascii() {
        return None;
    }
    if end == 0 {
        return Some(None);
    }
    let header = &rest[..end];
    let (line_type, data) = if delimiter == b':' {
        // `^#(\w+):\s*(.*)$`
        (LineType::Score, rest[end + 1..].trim_start())
    } else if char::from(delimiter).is_whitespace() {
        // `^#(\w+)\s+(.*)$`
        (LineType::Meta, rest[end..].trim_start())
    } else {
        return Some(None);
    };
    if data.contains('\n') {
        return None;
    }
    Some(Some((line_type, header, data)))
}

/// The bar of a score header: three ASCII digits.
fn header_bar(digits: &[u8]) -> Option<i64> {
    digits.iter().try_fold(0, |bar, digit| {
        digit
            .is_ascii_digit()
            .then(|| bar * 10 + i64::from(digit - b'0'))
    })
}

/// Strip surrounding quotes from a string (matching Python's eval for simple strings)
fn strip_quotes(s: &str) -> String {
    let s = s.trim();
    if (s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')) {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

/// A parsed line from a .sus file
pub struct Line {
    pub line_type: LineType,
    pub header: String,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LineType {
    Meta,
    Score,
    Comment,
}

impl Line {
    pub fn new(raw: &str) -> Self {
        let line = raw.trim();

        match split_ascii_line(line) {
            Some(Some((line_type, header, data))) => Line {
                line_type,
                header: header.to_string(),
                data: data.to_string(),
            },
            Some(None) => Line {
                line_type: LineType::Comment,
                header: "comment".to_string(),
                data: line.to_string(),
            },
            None => Self::new_by_regex(line),
        }
    }

    fn new_by_regex(line: &str) -> Self {
        if let Some(caps) = RE_META.captures(line) {
            Line {
                line_type: LineType::Meta,
                header: caps[1].to_string(),
                data: caps[2].to_string(),
            }
        } else if let Some(caps) = RE_SCORE.captures(line) {
            Line {
                line_type: LineType::Score,
                header: caps[1].to_string(),
                data: caps[2].to_string(),
            }
        } else {
            Line {
                line_type: LineType::Comment,
                header: "comment".to_string(),
                data: line.to_string(),
            }
        }
    }

    /// Parse this line into zero or more items
    pub fn parse(&self) -> Vec<ParsedItem> {
        match self.line_type {
            LineType::Meta => self.parse_meta(),
            LineType::Score => self.parse_score(),
            LineType::Comment => Vec::new(),
        }
    }

    fn parse_meta(&self) -> Vec<ParsedItem> {
        let field_name = self.header.to_lowercase();
        if Meta::has_field(&field_name) {
            let data = strip_quotes(&self.data);
            let mut meta = Meta::new();
            meta.set_field(&field_name, &data);
            return vec![ParsedItem::Meta(Box::new(meta))];
        }

        if self.header == "REQUEST" {
            if let Some(caps) = RE_TICKS_PER_BEAT.captures(&self.data)
                && let Ok(tpb) = caps[1].parse::<i32>()
                && tpb > 0
            {
                return vec![ParsedItem::TicksPerBeat(TicksPerBeat(tpb))];
            }
        } else if self.header == "HISPEED" {
            let id = i32::from_str_radix(&self.data, 36).unwrap_or(0);
            return vec![ParsedItem::SpeedControl(SpeedControl { id: Some(id) })];
        } else if self.header == "NOSPEED" {
            return vec![ParsedItem::SpeedControl(SpeedControl { id: None })];
        }

        Vec::new()
    }

    fn parse_score(&self) -> Vec<ParsedItem> {
        if !self.header.is_ascii() {
            return self.parse_score_by_regex();
        }
        // The header patterns of `parse_score_by_regex`, for an ASCII header.
        match self.header.as_bytes() {
            [b'B', b'P', b'M', high, low] => {
                let id = base36_char(char::from(*high)) * 36 + base36_char(char::from(*low));
                match Fraction::parse(&self.data) {
                    Some(bpm) => vec![ParsedItem::BpmDefinition(BpmDefinition { id, bpm })],
                    None => Vec::new(),
                }
            }
            [b'T', b'I', b'L', high, low] => {
                let id = base36_char(char::from(*high)) * 36 + base36_char(char::from(*low));
                vec![ParsedItem::SpeedDefinition(parse_speed_definition(
                    id, &self.data,
                ))]
            }
            [d0, d1, d2, kind @ ..] => {
                let Some(bar_num) = header_bar(&[*d0, *d1, *d2]) else {
                    return Vec::new();
                };
                match kind {
                    [b'0', b'2'] => parse_bar_length(bar_num, &self.data),
                    [b'0', b'8'] => parse_bpm_references(bar_num, &self.data),
                    [b'1', x @ (b'0'..=b'9' | b'a'..=b'z')] => parse_note_items(
                        bar_num,
                        base36_char(char::from(*x)),
                        &self.data,
                        ScoreNoteKind::Tap,
                    ),
                    [b'5', x @ (b'0'..=b'9' | b'a'..=b'z')] => parse_note_items(
                        bar_num,
                        base36_char(char::from(*x)),
                        &self.data,
                        ScoreNoteKind::Directional,
                    ),
                    [
                        slide @ (b'3' | b'9'),
                        x @ (b'0'..=b'9' | b'a'..=b'z'),
                        channel @ (b'0'..=b'9' | b'a'..=b'f' | b'A'..=b'F'),
                    ] => parse_note_items(
                        bar_num,
                        base36_char(char::from(*x)),
                        &self.data,
                        ScoreNoteKind::Slide {
                            channel: base36_char(char::from(*channel)),
                            decoration: *slide == b'9',
                        },
                    ),
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    fn parse_score_by_regex(&self) -> Vec<ParsedItem> {
        if let Some(caps) = RE_EVENT.captures(&self.header) {
            let bar: i64 = caps[1].parse().unwrap_or(0);
            return parse_bar_length(bar, &self.data);
        }

        if let Some(caps) = RE_BPM_DEF.captures(&self.header) {
            let id = base36_two(&caps[1]);
            if let Some(bpm) = Fraction::parse(&self.data) {
                return vec![ParsedItem::BpmDefinition(BpmDefinition { id, bpm })];
            }
        }

        if let Some(caps) = RE_BPM_REF.captures(&self.header) {
            let bar_num: i64 = caps[1].parse().unwrap_or(0);
            return parse_bpm_references(bar_num, &self.data);
        }

        if let Some(caps) = RE_TIL.captures(&self.header) {
            let id = base36_two(&caps[1]);
            return vec![ParsedItem::SpeedDefinition(parse_speed_definition(
                id, &self.data,
            ))];
        }

        if let Some(caps) = RE_TAP.captures(&self.header) {
            let bar_num: i64 = caps[1].parse().unwrap_or(0);
            let lane = base36_char(caps[2].chars().next().unwrap_or('0'));
            return parse_note_items(bar_num, lane, &self.data, ScoreNoteKind::Tap);
        }

        if let Some(caps) = RE_SLIDE.captures(&self.header) {
            let bar_num: i64 = caps[1].parse().unwrap_or(0);
            let lane = base36_char(caps[2].chars().next().unwrap_or('0'));
            let channel = base36_char(caps[3].chars().next().unwrap_or('0'));
            return parse_note_items(
                bar_num,
                lane,
                &self.data,
                ScoreNoteKind::Slide {
                    channel,
                    decoration: false,
                },
            );
        }

        if let Some(caps) = RE_DIRECTIONAL.captures(&self.header) {
            let bar_num: i64 = caps[1].parse().unwrap_or(0);
            let lane = base36_char(caps[2].chars().next().unwrap_or('0'));
            return parse_note_items(bar_num, lane, &self.data, ScoreNoteKind::Directional);
        }

        if let Some(caps) = RE_DECO_SLIDE.captures(&self.header) {
            let bar_num: i64 = caps[1].parse().unwrap_or(0);
            let lane = base36_char(caps[2].chars().next().unwrap_or('0'));
            let channel = base36_char(caps[3].chars().next().unwrap_or('0'));
            return parse_note_items(
                bar_num,
                lane,
                &self.data,
                ScoreNoteKind::Slide {
                    channel,
                    decoration: true,
                },
            );
        }

        Vec::new()
    }
}

#[derive(Clone, Copy)]
enum ScoreNoteKind {
    Tap,
    Slide { channel: i32, decoration: bool },
    Directional,
}

fn parse_bar_length(bar: i64, data: &str) -> Vec<ParsedItem> {
    // Bound both beats per bar and its reciprocal (used by TIL). Limiting
    // decimal precision also keeps the numerator below 2^30, leaving room
    // for the 60 seconds/minute factor and all 1000 numbered SUS bars.
    let length = data
        .trim_matches('"')
        .parse::<f64>()
        .ok()
        .filter(|v| (1.0 / 1024.0..=1024.0).contains(v))
        .map(|v| Fraction::from_f64(v).limit_denominator(1_000_000))
        .unwrap_or_else(|| Fraction::from_integer(4));
    vec![ParsedItem::Event(
        Event::new(Fraction::from_integer(bar)).with_bar_length(length),
    )]
}

fn parse_bpm_references(bar_num: i64, data: &str) -> Vec<ParsedItem> {
    parse_score_data(data)
        .into_iter()
        .map(|(beat, data)| {
            ParsedItem::BpmReference(BpmReference {
                bar: Fraction::from_integer(bar_num) + beat,
                id: base36_char(data[0]) * 36 + base36_char(data[1]),
            })
        })
        .collect()
}

fn parse_speed_definition(id: i32, raw_data: &str) -> SpeedDefinition {
    let data = strip_quotes(raw_data);
    let mut items = RE_SPEED_ITEM
        .captures_iter(&data)
        .map(|item_match| SpeedDefinitionItem {
            bar: item_match[1].parse().unwrap_or(0),
            tick: item_match[2].parse().unwrap_or(0),
            speed: item_match[3].parse().unwrap_or(1.0),
        })
        .collect::<Vec<_>>();
    items.sort_by_key(|item| (item.bar, item.tick));
    SpeedDefinition { id, items }
}

fn parse_note_items(bar_num: i64, lane: i32, data: &str, kind: ScoreNoteKind) -> Vec<ParsedItem> {
    parse_score_data(data)
        .into_iter()
        .filter_map(|(beat, [code, width])| {
            let note_type = code.to_digit(10)? as i32;
            let bar = Fraction::from_integer(bar_num) + beat;
            // Event channels are dispatched before note geometry is checked.
            if matches!(kind, ScoreNoteKind::Tap) {
                let text = match (lane, TapType::from_i32(note_type)?) {
                    (15, TapType::Tap) => Some("FEVER CHANCE!"),
                    (15, TapType::Critical) => Some("SUPER FEVER!!"),
                    (15, _) => return None,
                    (_, TapType::Skill) => Some("SKILL"),
                    _ => None,
                };
                if let Some(text) = text {
                    return Some(ParsedItem::Event(Event::new(bar).with_text(text.into())));
                }
            }
            if !matches!(width, '1'..='9' | 'a'..='e') {
                return None;
            }
            let width = base36_char(width);
            // Arena lanes retain the SUS offset of two.
            if !(2..=13).contains(&lane) || lane + width > 14 {
                return None;
            }
            let base = NoteBase::new(bar, lane, width, note_type);
            let note = match kind {
                ScoreNoteKind::Tap => NoteData::Tap(base, Tap),
                ScoreNoteKind::Slide {
                    channel,
                    decoration,
                } => NoteData::Slide(base, Slide::new(channel, decoration)),
                ScoreNoteKind::Directional => NoteData::Directional(base, Directional::new()),
            };
            Some(ParsedItem::Note(note))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn describe(items: Vec<ParsedItem>) -> Vec<String> {
        items
            .into_iter()
            .map(|item| match item {
                ParsedItem::Meta(meta) => format!("{meta:?}"),
                ParsedItem::TicksPerBeat(ticks) => format!("{ticks:?}"),
                ParsedItem::SpeedControl(control) => format!("{control:?}"),
                ParsedItem::SpeedDefinition(definition) => format!("{definition:?}"),
                ParsedItem::Event(event) => format!("{event:?}"),
                ParsedItem::BpmDefinition(definition) => format!("{definition:?}"),
                ParsedItem::BpmReference(reference) => format!("{reference:?}"),
                ParsedItem::Note(note) => format!("{note:?}"),
            })
            .collect()
    }

    /// Lines that take the ASCII paths, lines that fall back to the regexes,
    /// and malformed ones of both kinds.
    const LINES: &[&str] = &[
        "",
        "   ",
        "This is a comment",
        "#",
        "#:",
        "# TITLE x",
        "#TITLE",
        "#TITLE \"Song\"",
        "#TITLE\t\"Song\"   ",
        "#TITLE\u{b}x",
        "#TITLE\u{3000}\"全角\"",
        "#TITLE \u{3000} x",
        "#ARTIST 'someone: else'",
        "#タイトル \"x\"",
        "#TITLEタ x",
        "#TITLE-x y",
        "#TITLE: x",
        "#REQUEST \"ticks_per_beat 480\"",
        "#HISPEED 01",
        "#NOSPEED",
        "#NOSPEED ",
        "#MEASUREHS 00",
        "#00002: 4",
        "#00002:4",
        "#00002:3.5",
        "#00002:4.000",
        "#00002:0.25",
        "#00002:1e300",
        "#00002:20000000000000000",
        "#0011f:112141",
        "#00212:31405100",
        "#0031d:1112",
        "#0041a:1A1e",
        "#0053a0:1222",
        "#0053aA:1222",
        "#0059bf:12325222",
        "#0059bF:1222",
        "#0053aG:1222",
        "#0059bH:1222",
        "#0053Aa:1222",
        "#0059BF:1222",
        "#0065a:112131415161",
        "#0071A:41",
        "#00002:   ",
        "#00002:\u{3000}3",
        "#0000２: 4",
        "#BPM01: 120",
        "#BPM01: 187.5",
        "#BPM0Z: 3/2",
        "#BPM01: fast",
        "#BPMあい: 120",
        "#BPM1: 120",
        "#00008: 01",
        "#00108: 0001",
        "#TIL00: \"0'0:1.0, 2'240:0.5, 1'0:2\"",
        "#TIL0x: \"\"",
        "#00012: 1400",
        "#00015: 00130000",
        "#0011a:14",
        "#00113: 0014",
        "#001_3: 14",
        "#00130: 14002400",
        "#00139:0000000034",
        "#00190: 1424",
        "#0019Zz: 1424",
        "#00013: 1",
        "#00013: 14a",
        "#00013: １４",
        "#00013: 1４2４",
        "#00013: ４124",
        "#00013: 1414 ",
        "#0001: 14",
        "#000130x: 14",
        "#00023: 14",
        "#00043: 1414",
        "#000135: 14",
        "#٠٠٠13: 14",
        "#a0013: 14",
        "#00013 14",
        "\u{feff}#00013: 14",
        "#TITLE alpha\nbeta",
        "#TITLE \n beta",
        "#TITLE alpha\rbeta",
        "#00013: 14\n24",
        "#00013:\n14",
        "#BPM01: 120\n",
    ];

    #[test]
    fn ascii_line_split_matches_the_regexes() {
        for raw in LINES {
            let fast = Line::new(raw);
            let regex = Line::new_by_regex(raw.trim());
            assert_eq!(fast.line_type, regex.line_type, "{raw:?}");
            assert_eq!(fast.header, regex.header, "{raw:?}");
            assert_eq!(fast.data, regex.data, "{raw:?}");
        }
    }

    #[test]
    fn ascii_score_headers_match_the_regexes() {
        for raw in LINES {
            let line = Line::new(raw);
            if line.line_type != LineType::Score {
                continue;
            }
            assert_eq!(
                describe(line.parse_score()),
                describe(line.parse_score_by_regex()),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn score_data_pairs_skip_rests_and_count_characters() {
        let pairs = |data| {
            parse_score_data(data)
                .into_iter()
                .map(|(beat, pair)| (beat, pair.iter().collect::<String>()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            pairs("001400a"),
            vec![(Fraction::new(1, 4), "14".to_string())]
        );
        assert_eq!(
            pairs("1４00２2"),
            vec![
                (Fraction::new(0, 6), "1４".to_string()),
                (Fraction::new(4, 6), "２2".to_string())
            ]
        );
        assert!(pairs("0").is_empty());
    }
}
