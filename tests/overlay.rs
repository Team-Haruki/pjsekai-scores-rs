//! Combo labels on bar lines and the condensed speed overlay.

use pjsekai_scores_rs::{Drawing, Fraction, Score};

/// A tap at bar 0 and a hold from bar 1 to bar 2: the hold has seven
/// automatic ticks strictly inside it on the eighth-bar grid.
const HOLD: &str = "#00002: 4\n#BPM01: 120\n#00008: 01\n#00012:11\n#00133a:11\n#00233a:21\n";

/// Six speed changes 30 ticks (about 11 px) apart, then one far away.
const DENSE_SPEEDS: &str = r#"#00002: 4
#BPM01: 120
#00008: 01
#TIL00: "0'0:1.0, 0'30:2.0, 0'60:3.0, 0'90:4.0, 0'120:5.0, 0'150:6.0, 2'0:0.5"
#HISPEED 00
#00012:11
#00312:11
"#;

fn drawing() -> Drawing {
    Drawing::new(None, None, false, None, None, None)
}

fn count(svg: &str, needle: &str) -> usize {
    svg.matches(needle).count()
}

#[test]
fn combo_bars_match_the_count_and_include_hold_ticks() {
    let score = Score::parse(HOLD);
    let bars = score.combo_bars();
    assert_eq!(bars.len() as u64, score.combo_count());
    assert_eq!(bars.len(), 10);
    assert!(bars.is_sorted());
    // A judgment exactly on the bar line is already counted there.
    let at = |bar| Score::combo_at(&bars, Fraction::from_integer(bar));
    assert_eq!((at(0), at(1), at(2), at(3)), (1, 2, 10, 10));
    assert_eq!(Score::combo_at(&bars, Fraction::new(3, 2)), 6);
}

#[test]
fn bar_lines_show_the_combo_unless_disabled() {
    let svg = drawing().svg(&mut Score::parse(HOLD), None);
    let combo = |n: u64| format!(r#"class="combo-text">{n}</text>"#);
    assert!(svg.contains(&combo(2)) && svg.contains(&combo(10)), "{svg}");
    // The bar number keeps its own short label.
    assert!(svg.contains(">#2<"));

    let mut plain = drawing();
    plain.config.combo_labels = false;
    let svg = plain.svg(&mut Score::parse(HOLD), None);
    assert!(svg.contains(">#2<"));
    assert!(!svg.contains(r#"class="combo-text""#));
}

#[test]
fn dense_speed_changes_become_an_arrow_between_their_ends() {
    let svg = drawing().svg(&mut Score::parse(DENSE_SPEEDS), None);
    assert_eq!(count(&svg, r#"class="speed-trend-head""#), 1, "{svg}");
    assert_eq!(count(&svg, r#"class="speed-trend-line""#), 1);
    assert_eq!(count(&svg, r#"class="speed-line-condensed""#), 2);
    assert!(svg.contains(">1x<") && svg.contains(">6x<"));
    assert!(!svg.contains(">3x<"));
    // The isolated change keeps its own solid line.
    assert_eq!(count(&svg, r#"class="speed-line""#), 1);
    assert!(svg.contains(">0.5x<"));

    let mut full = drawing();
    full.config.condense_speed_trend = false;
    let svg = full.svg(&mut Score::parse(DENSE_SPEEDS), None);
    assert_eq!(count(&svg, r#"class="speed-line""#), 7);
    assert!(!svg.contains(r#"class="speed-trend"#));
}

#[test]
fn speed_arrow_points_from_the_first_change_to_the_last() {
    let svg = drawing().svg(&mut Score::parse(DENSE_SPEEDS), None);
    let head = svg.split(r#"<polygon points=""#).nth(1).unwrap();
    let points: Vec<(i64, i64)> = head
        .split('"')
        .next()
        .unwrap()
        .split(' ')
        .map(|p| {
            let (x, y) = p.split_once(',').unwrap();
            (x.parse().unwrap(), y.parse().unwrap())
        })
        .collect();
    // Later changes are higher up, so the tip is above the base.
    assert!(points[0].1 < points[1].1 && points[1].1 == points[2].1);
}
