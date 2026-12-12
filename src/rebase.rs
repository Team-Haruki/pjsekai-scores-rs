use serde_json::Value;

use crate::fraction::Fraction;
use crate::meta::Meta;
use crate::notes::event::Event;
use crate::score::Score;

/// Rebase transformation: applies custom timing/BPM adjustments to a score
pub struct Rebase {
    pub offset: f64,
    pub events: Vec<Event>,
    pub meta: Meta,
}

impl Rebase {
    /// Load from a JSON string
    pub fn from_json(json_str: &str) -> Result<Rebase, serde_json::Error> {
        let v: Value = serde_json::from_str(json_str)?;
        Ok(Self::from_value(&v))
    }

    /// Load from a serde_json::Value
    pub fn from_value(v: &Value) -> Rebase {
        let offset = v.get("offset").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let events = v
            .get("events")
            .and_then(|v| v.as_array())
            .map(|events| events.iter().map(rebase_event_from_value).collect())
            .unwrap_or_default();

        Rebase {
            offset,
            events,
            meta: rebase_meta_from_value(v),
        }
    }

    /// Apply rebase transformation to a score, producing a new score
    pub fn apply(&self, source: &mut Score) -> Score {
        let mut score = Score::new();
        score.meta = source.meta.merge(&self.meta);
        score.events = self.events.clone();

        // Preserve the linked arena, including JSON connections and SUS
        // attachments whose original file order is lost.
        let mut notes = source.notes.clone();
        let mut bars = std::collections::HashMap::new();
        for note in &mut notes {
            let base = note.base_mut();
            let bar = base.bar;
            base.bar = *bars
                .entry(bar)
                .or_insert_with(|| score.get_bar_by_time(source.get_time_f64(bar) - self.offset));
            // Rebase has always kept speed events and reset per-note speeds.
            base.speed = None;
        }
        score.notes = notes;
        score.active_notes = source.active_notes.clone();
        // A negative BPM can reverse the order of bar positions.
        score.sort_active_notes();

        push_rebased_source_events(source, self.offset, &mut score);
        score.init_events();

        score
    }
}

fn rebase_event_from_value(value: &Value) -> Event {
    let mut event = Event::new(Fraction::from_f64(
        value.get("bar").and_then(Value::as_f64).unwrap_or(0.0),
    ));
    event.bpm = value
        .get("bpm")
        .and_then(Value::as_f64)
        .map(Fraction::from_f64);
    event.bar_length = value
        .get("barLength")
        .and_then(Value::as_f64)
        .map(Fraction::from_f64);
    event.sentence_length = value
        .get("sentenceLength")
        .and_then(Value::as_i64)
        .map(|length| length as i32);
    event.section = value
        .get("section")
        .and_then(Value::as_str)
        .map(str::to_owned);
    event.text = value.get("text").and_then(Value::as_str).map(str::to_owned);
    event
}

fn rebase_meta_from_value(value: &Value) -> Meta {
    let mut meta = Meta::new();
    let Some(fields) = value.get("meta").and_then(Value::as_object) else {
        return meta;
    };
    for (name, value) in fields {
        if let Some(text) = value.as_str() {
            meta.set_field(name, text);
        } else if let Some(number) = value.as_f64() {
            meta.set_field(name, &number.to_string());
        }
    }
    meta
}

fn push_rebased_source_events(source: &mut Score, offset: f64, score: &mut Score) {
    let mut rebased_events = Vec::new();
    for event in source.events.clone() {
        if event.speed.is_none() && event.text.is_none() {
            continue;
        }
        let source_time = source.get_time(event.bar).to_f64();
        let mut event = event;
        event.bar = score.get_bar_by_time(source_time - offset);
        rebased_events.push(event);
    }
    score.events.extend(rebased_events);
}
