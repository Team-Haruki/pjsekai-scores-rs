use pjsekai_scores_rs::notes::NO_NOTE;
use pjsekai_scores_rs::{DirectionalType, Drawing, Fraction, NoteData, Rebase, Score, SlideType};

fn active(score: &Score, index: usize) -> &NoteData {
    &score.notes[score.active_notes[index]]
}

fn svg(content: &str) -> String {
    Drawing::new(None, None, false, None, None, None).svg(&mut Score::parse(content), None)
}

#[test]
fn merge_preserves_first_width_and_nonzero_attributes() {
    let score = Score::parse(include_str!("fixtures/tap_two_widths_sameline.sus"));
    assert_eq!(score.active_notes.len(), 1);
    assert_eq!(active(&score, 0).width(), 3);
    assert_eq!(score.combo_count(), 1);

    // Same position at different subdivisions. An up flick has direction
    // zero and does not clear the previous right direction or critical flag.
    let score = Score::parse("#00114:0024\n#00154:00004300\n#00154:0012");
    assert_eq!(score.active_notes.len(), 1);
    let note = active(&score, 0);
    assert_eq!(note.width(), 4);
    assert!(note.is_directional() && note.is_critical(&score.notes));
    assert_eq!(note.note_type(), DirectionalType::UpperRight as i32);
}

#[test]
fn active_order_uses_exact_bars_after_float_key_merging() {
    // 999 + 1/32768 rounds down to 999 in the client's float32 time key.
    let chart = format!("#99912:0011{}\n#99913:11", "00".repeat(32768 - 2));
    let score = Score::parse(&chart);
    assert_eq!(score.active_notes, [1, 0]);
    assert_eq!(active(&score, 0).bar(), Fraction::from_integer(999));
    assert_eq!(
        active(&score, 1).bar(),
        Fraction::from_integer(999) + Fraction::new(1, 32768)
    );

    // The same lane still merges by the float key and retains its first width.
    let score = Score::parse(&format!("{chart}\n#99912:12"));
    assert_eq!(score.active_notes, [1, 0]);
    assert_eq!(active(&score, 1).width(), 1);
}

#[test]
fn last_channel_wins_before_chaining_and_orphans_are_handled() {
    let chart = include_str!("fixtures/two_slides.sus");
    let score = Score::parse(chart);
    assert_eq!(score.active_notes.len(), 3);
    let head = active(&score, 0).as_slide().unwrap();
    assert_eq!(head.channel, 1);
    assert_eq!(head.next_idx, score.active_notes[2]);
    assert!(active(&score, 1).is_tap());
    assert_eq!(score.combo_count(), 10); // one full bar plus a standalone end

    let score = Score::parse("#001341:13\n#001340:12\n#002361:33\n#002371:53\n#002380:23");
    assert_eq!(score.active_notes.len(), 2);
    assert_eq!(active(&score, 0).as_slide().unwrap().channel, 0);
    assert_eq!(active(&score, 0).width(), 3);
    assert_eq!(score.combo_count(), 9);
}

#[test]
fn promotions_follow_file_order() {
    let score = Score::parse("#00112:62\n#00132a:13\n#00234a:24\n#00312:53\n#00352:34");
    assert_eq!(score.active_notes.len(), 3);
    let head = active(&score, 0);
    assert!(head.is_slide() && head.is_trend(&score.notes) && head.is_critical(&score.notes));
    assert_eq!(head.width(), 2);
    assert!(active(&score, 1).is_critical(&score.notes));
    let flick = active(&score, 2);
    assert!(flick.is_directional() && flick.is_trend(&score.notes));
    assert_eq!(score.combo_count(), 10);

    // A trace arriving last replaces a long head. The end is now a tap.
    let score = Score::parse("#001320:12\n#00112:53\n#002340:22");
    assert!(active(&score, 0).is_tap() && active(&score, 0).is_trend(&score.notes));
    assert!(active(&score, 1).is_tap());
    assert_eq!(score.combo_count(), 2);
}

#[test]
fn markers_do_not_add_taps_or_flick_bodies() {
    let plain = svg(include_str!("fixtures/tap_only.sus"));
    assert_eq!(svg(include_str!("fixtures/skip_alone.sus")), plain);
    assert_eq!(svg(include_str!("fixtures/tap_dir2.sus")), plain);
    for code in [2, 5, 6] {
        // Even on its own a line marker has category 0.
        let chart = format!("#00154:{code}3");
        let score = Score::parse(&chart);
        assert_eq!(score.combo_count(), 1);
        assert!(active(&score, 0).is_tap());
        assert_eq!(svg(&chart), svg("#00114:13"));
        let end = format!("#000340:13\n#001340:23\n{chart}");
        assert_eq!(svg(&end), svg("#000340:13\n#001340:23"));
    }
}

#[test]
fn skip_relay_is_judged_on_the_curve_and_rebase_keeps_links() {
    let chart = "#00052:22\n#000320:12\n#00114:33\n#001340:32\n#002380:22";
    let mut score = Score::parse(chart);
    assert_eq!(score.active_notes.len(), 3);
    assert_eq!(score.combo_count(), 18); // three judgments and 15 automatic ticks
    let relay = active(&score, 1);
    assert!(!relay.as_slide().unwrap().is_path(relay.note_type()));
    // Moving a skip cell does not move its diamond or bend the path.
    assert_eq!(
        svg(chart),
        svg(&chart.replace("00114", "00117").replace("001340", "001370"))
    );
    assert!(svg(chart).contains("notes_long_among.png"));
    let rebase = Rebase::from_json(r#"{"events":[{"bar":0,"bpm":60}]}"#).unwrap();
    let result = rebase.apply(&mut score);
    assert_eq!(result.combo_count(), 10);
    assert_eq!(result.active_notes, score.active_notes);
    let relay = active(&result, 1);
    assert_eq!(relay.bar(), Fraction::new(1, 2));
    let slide = relay.as_slide().unwrap();
    assert!(!slide.is_path(relay.note_type()));
    assert_eq!(slide.head_idx, result.active_notes[0]);
    assert_eq!(slide.next_idx, result.active_notes[2]);
}

#[test]
fn guides_merge_separately_and_both_relay_codes_are_hidden() {
    let d3 = include_str!("fixtures/guide_d3.sus");
    let d5 = include_str!("fixtures/guide_d5.sus");
    // Original repro cells all have width 0. Exercise validation, then
    // repeat with valid widths to ensure the path really gets drawn.
    assert!(Score::parse(d3).active_notes.is_empty());
    assert!(Score::parse(d5).active_notes.is_empty());
    let valid = |s: &str| {
        s.replace("10\n", "12\n")
            .replace(":20", ":22")
            .replace(":30", ":32")
            .replace(":50", ":52")
    };
    let d3 = valid(d3);
    let d5 = valid(d5);
    let rendered = svg(&d3);
    assert_eq!(rendered, svg(&d5));
    assert!(rendered.contains(r#"class="decoration""#));
    assert!(!rendered.contains("notes_long_among"));
    let score = Score::parse(&d3);
    assert_eq!(score.combo_count(), 1);
    assert_eq!(active(&score, 2).note_type(), SlideType::Invisible as i32);

    let score = Score::parse("#001921:14\n#001920:13\n#001320:12\n#002940:22\n#002340:23");
    assert_eq!(score.active_notes.len(), 4);
    assert_eq!(score.combo_count(), 9);
    let guide = active(&score, 0).as_slide().unwrap();
    assert!(guide.decoration);
    assert_eq!(guide.channel, 0);
    assert_eq!(active(&score, 0).width(), 4);
    assert_eq!(guide.next_idx, score.active_notes[2]);
    assert_eq!(
        active(&score, 1).as_slide().unwrap().next_idx,
        score.active_notes[3]
    );
}

#[test]
fn only_real_event_cells_produce_text() {
    let score = Score::parse(
        "#00010:41\n#00116:40\n#0021f:10204131\n#00310:11\n#00411:21\n#0051e:21\n#0065f:11\n#0073f0:11",
    );
    assert!(score.active_notes.is_empty());
    let events: Vec<_> = score
        .events
        .iter()
        .map(|e| (e.bar, e.text.as_deref().unwrap()))
        .collect();
    assert_eq!(
        events,
        [
            (Fraction::zero(), "SKILL"),
            (Fraction::one(), "SKILL"),
            (Fraction::from_integer(2), "FEVER CHANCE!"),
            (Fraction::new(9, 4), "SUPER FEVER!!"),
        ]
    );
}

#[test]
fn hex_channels_link_across_letter_case_for_slides_and_guides() {
    for upper in 'A'..='F' {
        let lower = upper.to_ascii_lowercase();
        let chart =
            format!("#00132{upper}:12\n#00192{lower}:12\n#00234{lower}:22\n#00294{upper}:22");
        let score = Score::parse(&chart);
        assert_eq!(score.active_notes.len(), 4);
        assert_eq!(score.combo_count(), 9);
        for i in 0..2 {
            let head = active(&score, i).as_slide().unwrap();
            assert_eq!(head.channel, upper.to_digit(16).unwrap() as i32);
            assert_eq!(head.decoration, i == 1);
            assert_eq!(head.next_idx, score.active_notes[i + 2]);
        }
    }
}

#[test]
fn invalid_cells_uppercase_lanes_and_non_hex_channels_are_ignored() {
    let score = Score::parse(
        "#00112:101f1A1d1e91\n#0021d:12\n#0031A:11\n#0033Aa:12\n#0039BF:12\n#00332G:12\n#00392H:12\n#004520:14\n#00552:71\n#006320:41\n#00712:1c\n#0081d:11",
    );
    assert!(score.events.is_empty());
    assert_eq!(score.active_notes.len(), 2);
    assert_eq!(active(&score, 0).width(), 12);
    assert_eq!(active(&score, 1).lane(), 13);
}

#[test]
fn bar_lengths_are_bounded_before_timing() {
    for (input, beats) in [
        ("3.5", Fraction::new(7, 2)),
        ("4.000", Fraction::from_integer(4)),
        ("0.25", Fraction::new(1, 4)),
        ("0.0009765625", Fraction::new(1, 1024)),
        ("0.0009", Fraction::from_integer(4)),
        ("1024", Fraction::from_integer(1024)),
        ("1025", Fraction::from_integer(4)),
        ("1e300", Fraction::from_integer(4)),
        ("1e-300", Fraction::from_integer(4)),
    ] {
        let mut score = Score::parse(&format!("#00002:{input}"));
        assert_eq!(score.get_time(Fraction::one()), beats / 2, "{input}");
        assert_eq!(score.events[0].bar_length, Some(beats), "{input}");
    }
}

#[test]
fn timeline_uses_fallback_length_and_skips_unrepresentable_positions() {
    let mut score = Score::parse("#00002:20000000000000000\n#TIL00: \"0'1:1.5\"");
    assert_eq!(score.events[1].bar, Fraction::new(1, 1920));
    assert_eq!(score.events[1].speed, Some(1.5));
    assert_eq!(score.get_time(Fraction::one()), Fraction::from_integer(2));

    // The offset fits, but adding the integer bar would overflow its numerator.
    let score = Score::parse(
        r#"#REQUEST "ticks_per_beat 2147483647"
#00002:1024
#TIL00: "2147483647'1:1.5, 2147483647'0:2.0""#,
    );
    assert_eq!(score.events.len(), 2);
    assert_eq!(score.events[1].bar, Fraction::from_integer(i32::MAX.into()));
    assert_eq!(score.events[1].speed, Some(2.0));
}

#[test]
fn timeline_ticks_use_the_signature_in_effect_at_each_bar() {
    let mut score = Score::parse(
        r#"#TIL00: "0'192:1.5, 1'120:2.0, 2'120:2.5, 3'144:3.0"
#HISPEED 00
#REQUEST "ticks_per_beat 96"
#00302:3
#00102:2.5
#00002:4.000"#,
    );
    let bars: Vec<_> = score
        .events
        .iter()
        .filter_map(|e| e.speed.map(|_| e.bar))
        .collect();
    assert_eq!(
        bars,
        [
            Fraction::new(1, 2),
            Fraction::new(3, 2),
            Fraction::new(5, 2),
            Fraction::new(7, 2)
        ]
    );
    assert_eq!(
        score.get_event(Fraction::one()).bar_length,
        Some(Fraction::new(5, 2))
    );
    assert_eq!(
        score.get_time(Fraction::from_integer(3)),
        Fraction::new(9, 2)
    );
}

#[test]
fn relay_critical_comes_from_the_head_but_end_keeps_its_own_critical() {
    let chart = "#000320:12\n#00114:22\n#001340:32\n#00216:22\n#002360:22";
    let score = Score::parse(chart);
    let relay = active(&score, 1);
    assert!(!relay.is_critical(&score.notes));
    assert!(relay.as_slide().unwrap().is_path(relay.note_type()));
    assert!(active(&score, 2).is_critical(&score.notes));
    assert!(svg(chart).contains("notes_long_among.png"));
    let critical = format!("#00012:22\n{chart}");
    assert!(svg(&critical).contains("notes_long_among_crtcl.png"));
}

#[test]
fn combo_grid_excludes_endpoints_and_counts_through_hidden_nodes() {
    // Starts and ends at 1/8 and 5/8. A visible relay at 3/8 also scores.
    let score = Score::parse("#000320:0012523200220000");
    assert_eq!(score.active_notes.len(), 4);
    assert_eq!(score.combo_count(), 6);
    // Off-grid 1/3 .. 2/3 includes 3/8, 4/8, and 5/8.
    assert_eq!(Score::parse("#000320:001222").combo_count(), 5);
    // A hidden trace head and end still generate hold ticks.
    let score = Score::parse("#00012:82\n#000320:12\n#00112:72\n#001320:22\n#00212:7282");
    assert_eq!(score.active_notes.len(), 4);
    assert!(
        score
            .active_notes
            .iter()
            .all(|&i| score.notes[i].is_none(&score.notes))
    );
    assert_eq!(score.combo_count(), 7);
    // An open chain gets no automatic ticks. A repeated head starts afresh.
    let score = Score::parse("#000320:12\n#001340:12\n#002320:22");
    assert_eq!(active(&score, 0).as_slide().unwrap().next_idx, NO_NOTE);
    assert_eq!(score.combo_count(), 10);
}

#[test]
fn combo_count_handles_large_json_holds_and_saturates() {
    for (start, end, expected) in [
        (0, 2_147_483_648, 4_294_967_297),
        (0, 4_611_686_018_427_387_905, 9_223_372_036_854_775_811),
        // At one tick per beat, the hold scores 2 * (end - start) + 1.
        (0, i64::MAX - 1, u64::MAX - 2),
        (-1, i64::MAX, u64::MAX),
        (-2, i64::MAX, u64::MAX),
    ] {
        let score = Score::parse_json(&json_hold(start, end)).unwrap();
        assert_eq!(score.combo_count(), expected, "{start}..{end}");
    }
}

fn json_hold(start: i64, end: i64) -> String {
    serde_json::json!({
        "ticksPerBeat": 1,
        "NoteList": [
            {"id":1,"ticks":start,"laneStart":0,"laneEnd":1,"noteBaseType":2,"nextConnectionId":2},
            {"id":2,"ticks":end,"laneStart":4,"laneEnd":5,"noteBaseType":1,"previousConnectionId":1}
        ]
    })
    .to_string()
}

#[test]
fn guide_style_uses_the_normal_slot_without_consuming_it() {
    let guide = "#000920:12\n#001980:22";
    let chart = format!("{guide}\n#00012:23\n#00052:23");
    let score = Score::parse(&chart);
    assert_eq!(score.active_notes.len(), 3);
    assert_eq!(score.combo_count(), 1);
    assert_eq!(active(&score, 0).width(), 2);
    assert_eq!(active(&score, 1).width(), 3);
    assert_eq!(active(&score, 0).is_tick(&score.notes), None);
    let rendered = svg(&chart);
    assert!(rendered.contains(r#"class="decoration-critical""#));
    assert_eq!(rendered.matches(r##"<use href="#notes-0-3""##).count(), 1);
    assert_eq!(rendered, svg(&format!("#00012:23\n#00052:23\n{guide}")));
}

#[test]
fn hidden_skip_does_not_bend_the_path_or_count_as_a_relay() {
    let chart = "#000320:12\n#00114:33\n#001340:52\n#002380:22";
    let score = Score::parse(chart);
    assert_eq!(score.combo_count(), 17);
    assert_eq!(svg(chart), svg("#000320:12\n#002380:22"));
}

#[test]
fn rebase_sorts_active_indices_after_negative_bpm_reverses_time() {
    let mut score = Score::parse("#00012:11\n#00113:11");
    let result = Rebase::from_json(r#"{"events":[{"bar":4,"bpm":-120}]}"#)
        .unwrap()
        .apply(&mut score);
    assert_eq!(result.active_notes, [1, 0]);
    assert_eq!(active(&result, 0).bar(), Fraction::from_integer(3));
    assert_eq!(active(&result, 1).bar(), Fraction::from_integer(4));
}

#[test]
fn rebase_keeps_explicit_json_connections_at_shared_positions() {
    let mut score = Score::parse_json(r#"{
        "NoteList": [
            {"id":1,"ticks":0,"laneStart":0,"laneEnd":1,"noteBaseType":2,"nextConnectionId":3},
            {"id":2,"ticks":0,"laneStart":0,"laneEnd":2,"noteBaseType":2,"nextConnectionId":4},
            {"id":3,"ticks":960,"laneStart":4,"laneEnd":5,"noteBaseType":1,"previousConnectionId":1},
            {"id":4,"ticks":1920,"laneStart":6,"laneEnd":7,"noteBaseType":1,"previousConnectionId":2}
        ]
    }"#).unwrap();
    assert_eq!(score.combo_count(), 14);
    let result = Rebase::from_json("{}").unwrap().apply(&mut score);
    assert_eq!(result.active_notes.len(), 4);
    assert_eq!(result.combo_count(), score.combo_count());
    for i in 0..2 {
        let head = active(&result, i).as_slide().unwrap();
        assert_eq!(head.next_idx, result.active_notes[i + 2]);
    }
}

#[cfg(feature = "wasm")]
#[test]
fn wasm_counts_use_the_linked_score() {
    let score =
        pjsekai_scores_rs::wasm::WasmScore::from_sus(include_str!("fixtures/two_slides.sus"));
    assert_eq!(score.note_count(), 3);
    assert_eq!(score.combo_count().ok(), Some(10.0));
    let score =
        pjsekai_scores_rs::wasm::WasmScore::from_json(&json_hold(0, 2_147_483_648)).unwrap();
    assert_eq!(score.combo_count().ok(), Some(4_294_967_297.0));
}
