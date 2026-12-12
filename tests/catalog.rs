use std::env;
use std::path::PathBuf;

use pjsekai_scores_rs::Score;
use serde_json::Value;

#[test]
#[ignore = "requires the JP SUS catalog and musicDifficulties.json"]
fn catalog_combo_counts() {
    let charts = PathBuf::from(
        env::var_os("PJSEKAI_SCORES_CHARTS_DIR").expect("set PJSEKAI_SCORES_CHARTS_DIR"),
    );
    let master = env::var_os("PJSEKAI_SCORES_MUSIC_DIFFICULTIES")
        .expect("set PJSEKAI_SCORES_MUSIC_DIFFICULTIES");
    let rows: Vec<Value> = serde_json::from_slice(&std::fs::read(master).unwrap()).unwrap();
    assert!(!rows.is_empty(), "empty difficulty list");
    let mut matched = 0;
    for row in &rows {
        let id = row["musicId"].as_u64().unwrap();
        let difficulty = row["musicDifficulty"].as_str().unwrap();
        let expected = row["totalNoteCount"].as_u64().unwrap();
        let path = charts.join(format!("{id:04}_01/{difficulty}.txt"));
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let actual = Score::parse(&text).combo_count();
                if actual as u64 == expected {
                    matched += 1;
                } else {
                    eprintln!("{} expected {expected}, got {actual}", path.display());
                }
            }
            Err(err) => eprintln!("{} {err}", path.display()),
        }
    }
    println!("{matched}/{} charts matched totalNoteCount", rows.len());
    assert_eq!(matched, rows.len());
}
