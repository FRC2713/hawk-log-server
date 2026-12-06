//! The skill's SQL recipes and field search, run against literal fixture values.
use crate::common::interpretation_fixture as fixture;
use hawk_scope::core::{Library, import::ImportDestination};
use serde_json::{Value, json};

/// A recipe's documented text with placeholders filled in.
fn recipe(name: &str, fill: &[(&str, &str)]) -> String {
    let guide = include_str!("../../skills/hawk-scope/sql-recipes.md").replace("\r\n", "\n");
    let start = guide.find(&format!("<!-- recipe: {name} -->")).unwrap();
    let block = &guide[start..];
    let block = &block[block.find("```sql\n").unwrap() + 7..];
    let mut sql = block[..block.find("```").unwrap()].to_owned();
    for (key, value) in fill {
        sql = sql.replace(&format!("{{{key}}}"), value);
    }
    assert!(!sql.contains('{'), "unfilled placeholder in {name}: {sql}");
    sql
}

fn rows(lib: &Library, sql: &str) -> Vec<Vec<Value>> {
    lib.query(sql, Default::default(), &fixture::control())
        .unwrap()
        .rows
}

#[test]
fn recipes_give_the_documented_answers() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(dir.path().join("lib")).unwrap();
    let robot = lib
        .create_robot("Test", 2026, None, &fixture::control())
        .unwrap();
    // x: 5 at 3, then 9007199254740993 and 42 at 10. y: 9 at 2, 7 at 15, 8 at 20.
    fixture::session_a(&dir.path().join("a.wpilog"));
    fixture::import(
        &lib,
        &dir.path().join("a.wpilog"),
        &robot,
        ImportDestination::CreateSession {
            label: "Practice A".into(),
        },
    );
    let names = lib
        .readable_names(Some(&robot), &fixture::control())
        .unwrap();
    let session = names.sessions[0].key.clone();
    let source = names.sources[0].key.clone();
    let signal = names
        .analytical
        .iter()
        .find(|a| a.column.ends_with('x'))
        .unwrap()
        .column
        .clone();
    let fill = |extra: &[(&'static str, &'static str)]| {
        let mut all = vec![
            ("robot", "Test".to_owned()),
            ("signal", signal.replace('"', "\"\"")),
            ("session", session.replace('\'', "''")),
            ("source", source.replace('\'', "''")),
        ];
        all.extend(extra.iter().map(|(k, v)| (*k, (*v).to_owned())));
        all
    };
    let run = |name: &str, extra: &[(&'static str, &'static str)]| {
        let filled = fill(extra);
        let pairs: Vec<(&str, &str)> = filled.iter().map(|(k, v)| (*k, v.as_str())).collect();
        rows(&lib, &recipe(name, &pairs))
    };
    // Epochs at 2, 3, 10, 15 and 20; x is filled as 5, 42, 42, 42 from time 3.
    let summary = run("summary", &[]);
    assert_eq!(summary[0][1..4], [json!("4"), json!("5"), json!("42")]);
    assert_eq!(summary[0][4].as_f64(), Some(32.75));
    // 42 lasts 10→15 and 15→20; 5 lasts 3→10; the last epoch has no duration.
    let time = run("time_above", &[("threshold", "10")]);
    assert_eq!(time[0][0].as_f64(), Some(10e-6));
    assert_eq!(time[0][1].as_f64(), Some(17e-6));
    let changes = run("changes", &[]);
    let values: Vec<_> = changes
        .iter()
        .map(|r| (r[0].clone(), r[2].clone()))
        .collect();
    assert_eq!(
        values,
        [
            (json!("3"), json!("5")),
            (json!("10"), json!("9007199254740993")),
            (json!("10"), json!("42")),
        ]
    );
    let at = run("value_at", &[("time_us", "12")]);
    assert_eq!(at, [[json!("10"), json!("42"), json!("10")]]);

    // Field search finds the column from its recorded name.
    let found = lib
        .find_fields(&robot, "x", 5, &fixture::control())
        .unwrap();
    assert_eq!(found.matches[0].column, signal);
    assert_eq!(found.matches[0].matched["x"], "exact");
    let missing = lib
        .find_fields(
            "00000000000000000000000000000000",
            "x",
            5,
            &fixture::control(),
        )
        .unwrap_err();
    assert_eq!(missing.code, "missing_entity");
}
