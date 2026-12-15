use crate::common;
use common::interpretation_fixture as fixture;
use hawk_scope::core::{
    Library,
    import::{ImportDestination, ImportOptions, ImportPhase, ImportSelection},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
};

#[test]
fn held_external_process_observes_atomic_columns_labels_and_rows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    let library = Library::open(&root).unwrap();
    let robot = library
        .create_robot("Robot", 2026, None, &fixture::control())
        .unwrap();
    let path = dir.path().join("one.wpilog");
    fixture::integers(&path, &[(1, 10, 7)]);
    fixture::import(
        &library,
        &path,
        &robot,
        ImportDestination::CreateSession {
            label: "First".into(),
        },
    );
    let names = library
        .readable_names(Some(&robot), &fixture::control())
        .unwrap();
    let mut process = Command::new("python")
        .args([
            "scripts/probe_external_raw.py",
            "--session",
            root.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut input = process.stdin.take().unwrap();
    let mut output = BufReader::new(process.stdout.take().unwrap());
    let mut request = |sql: &str| -> Value {
        writeln!(input, "{}", serde_json::to_string(sql).unwrap()).unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        assert!(output.read_line(&mut line).unwrap() > 0);
        serde_json::from_str(&line).unwrap()
    };
    request("BEGIN");
    assert_eq!(
        request("SELECT session_name,source_time_us FROM observations.robot"),
        json!([["First", 10]])
    );
    request("PREPARE held AS SELECT count(*) FROM observations.robot");
    let start = std::time::Instant::now();
    let second = dir.path().join("two.wpilog");
    fixture::write(
        &second,
        &[("new field", "double")],
        &[(1, 20, 1.5f64.to_le_bytes().to_vec())],
    );
    fixture::import(
        &library,
        &second,
        &robot,
        ImportDestination::CreateSession {
            label: "Second".into(),
        },
    );
    library
        .update_practice(
            &robot,
            &names.sessions[0].entity_id,
            "Changed",
            &[],
            &fixture::control(),
        )
        .unwrap();
    library
        .set_query_name("robot", &robot, 1, "new_robot", &fixture::control())
        .unwrap();
    println!(
        "affected robot import plus label/name publication: {:?}",
        start.elapsed()
    );
    assert_eq!(request("EXECUTE held"), json!([[1]]));
    assert_eq!(
        request("SELECT session_name,source_time_us FROM observations.robot"),
        json!([["First", 10]])
    );
    assert_eq!(
        request(
            "SELECT count(*) FROM discovery.columns WHERE relation_name LIKE 'observations.%' AND field_name='new field'"
        ),
        json!([[0]])
    );
    request("COMMIT");
    assert_eq!(request("EXECUTE held"), json!([[2]]));
    assert_eq!(
        request(
            "SELECT session_name,source_time_us FROM observations.new_robot ORDER BY source_time_us"
        ),
        json!([["Changed", 10], ["Second", 20]])
    );
    assert_eq!(
        request(
            "SELECT count(*) FROM discovery.columns WHERE relation_name LIKE 'observations.%' AND field_name='new field'"
        ),
        json!([[2]])
    );
    drop(request);
    drop(input);
    assert!(process.wait().unwrap().success());
    let bind = std::time::Instant::now();
    assert_eq!(
        external(
            &root,
            "other_reader",
            "SELECT count(*) FROM observations.new_robot"
        )["rows"],
        json!([[2]])
    );
    println!("fresh process attach, bind and query: {:?}", bind.elapsed());
    for line in hawk_scope::diagnostics::snapshot()
        .entries
        .iter()
        .filter(|line| line.contains("raw_publication_generated"))
    {
        println!("{line}");
    }
}

fn external(root: &Path, alias: &str, sql: &str) -> Value {
    let mut process = Command::new("python")
        .args([
            "scripts/probe_external_raw.py",
            "--query",
            root.to_str().unwrap(),
            alias,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    process
        .stdin
        .take()
        .unwrap()
        .write_all(sql.as_bytes())
        .unwrap();
    let output = process.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn ordinary_readers_exact_rows_types_aliases_and_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    let library = Library::open(&root).unwrap();
    let robot = library
        .create_robot("Competition Robot", 2026, None, &fixture::control())
        .unwrap();
    let _other = library
        .create_robot("Other", 2026, None, &fixture::control())
        .unwrap();
    let empty = external(
        &root,
        "first_reader",
        "SELECT * FROM observations.\"Competition Robot\"",
    );
    assert_eq!(empty["rows"], json!([]));
    assert_eq!(
        empty["types"],
        json!([
            "VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR", "BIGINT", "BIGINT"
        ])
    );
    let unrelated = external(
        &root,
        "first_reader",
        "SELECT sql FROM duckdb_views() WHERE database_name='first_reader' AND schema_name='observations' AND view_name='other'",
    );
    let path = dir.path().join("sensor-samples.wpilog");
    fixture::write(
        &path,
        &[
            ("Drive/Speed", "int64"),
            ("source_key", "int64[]"),
            ("opaque", "custom"),
        ],
        &[
            (1, 10, 9007199254740993i64.to_le_bytes().to_vec()),
            (1, 10, 42i64.to_le_bytes().to_vec()),
            (1, 10, 42i64.to_le_bytes().to_vec()),
            (
                2,
                15,
                [9007199254740993i64.to_le_bytes(), (-2i64).to_le_bytes()].concat(),
            ),
            (3, 20, vec![0, 255, 17]),
        ],
    );
    let imported_source = fixture::import(
        &library,
        &path,
        &robot,
        ImportDestination::CreateSession {
            label: "Qualification test".into(),
        },
    );
    let names = library
        .readable_names(Some(&robot), &fixture::control())
        .unwrap();
    assert_eq!(
        external(
            &root,
            "identity_reader",
            "SELECT DISTINCT robot_key,session_key,source_key FROM observations.\"Competition Robot\""
        )["rows"],
        json!([["Competition Robot", "Qualification test", "sensor-samples"]])
    );
    assert_eq!(
        external(
            &root,
            "identity_reader",
            &format!("SELECT DISTINCT _hs_source_id FROM raw.robot_{robot}")
        )["rows"],
        json!([[imported_source]])
    );
    let fields = names
        .fields
        .iter()
        .map(|f| hawk_scope::core::names::quote_identifier(&f.preferred))
        .collect::<Vec<_>>();
    let sql = format!(
        "SELECT source_sequence,source_time_us,{} FROM observations.\"Competition Robot\" ORDER BY source_sequence",
        fields.join(",")
    );
    let expected = json!([[0,10,9007199254740993i64,null,null],[1,10,42,null,null],[2,10,42,null,null],[3,15,null,[9007199254740993i64,-2],null],[4,20,null,null,{"hex":"00ff11"}]]);
    for alias in ["first_reader", "second_reader"] {
        let actual = external(&root, alias, &sql);
        assert_eq!(
            actual["types"],
            json!(["BIGINT", "BIGINT", "BIGINT", "BIGINT[]", "BLOB"])
        );
        assert_eq!(actual["rows"], expected);
    }
    assert_eq!(
        external(
            &root,
            "first_reader",
            "SELECT sql FROM duckdb_views() WHERE database_name='first_reader' AND schema_name='observations' AND view_name='other'"
        ),
        unrelated
    );
    assert_eq!(
        external(
            &root,
            "first_reader",
            "SELECT count(*) FROM observations.other"
        )["rows"],
        json!([[0]])
    );
    let field = names.fields[0].entity_id.clone();
    library
        .set_query_name("field", &field, 1, "new speed", &fixture::control())
        .unwrap();
    library
        .set_query_name("robot", &robot, 1, "renamed", &fixture::control())
        .unwrap();
    assert_eq!(
        external(
            &root,
            "first_reader",
            "SELECT \"new speed\" FROM observations.renamed ORDER BY source_sequence"
        )["rows"],
        json!([[9007199254740993i64], [42], [42], [null], [null]])
    );
    assert_eq!(external(&root, "second_reader", &sql)["rows"], expected);
    assert_eq!(
        external(
            &root,
            "first_reader",
            "SELECT contract_version,generator_version,metadata_version FROM discovery.contract"
        )["rows"],
        json!([[4, 4, 18]])
    );
    assert_eq!(
        external(
            &root,
            "first_reader",
            "SELECT count(*) FROM discovery.columns WHERE relation_name LIKE 'observations.%' AND field_name='Drive/Speed' AND column_name='new speed'"
        )["rows"],
        json!([[2]])
    );
    let second = dir.path().join("more.wpilog");
    fixture::integers(&second, &[(1, 1, 5)]);
    let result = library
        .import_selection_with_progress(
            &[second],
            &robot,
            ImportOptions::default(),
            &ImportSelection {
                destination: ImportDestination::CreateSession {
                    label: "Cancelled".into(),
                },
                run_directory: None,
            },
            &fixture::control(),
            |_, phase| {
                if matches!(phase, ImportPhase::BeforeCommit) {
                    return Err(hawk_scope::core::Error::new("cancelled", "test rollback"));
                }
                Ok(())
            },
        )
        .unwrap();
    assert!(
        matches!(&result.files[0].outcome, hawk_scope::core::import::ImportFileOutcome::Failed{error} if error.code=="cancelled")
    );
    assert_eq!(external(&root, "second_reader", &sql)["rows"], expected);
    assert_eq!(
        external(
            &root,
            "first_reader",
            "SELECT count(*) FROM discovery.columns WHERE relation_name LIKE 'observations.%' AND field_name='x'"
        )["rows"],
        json!([[0]])
    );
    assert!(
        library
            .regenerate(&names.sources[0].entity_id, &fixture::control())
            .is_ok()
    );
}

#[test]
fn wider_publication_keeps_unrelated_robots_stable() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    let library = Library::open(&root).unwrap();
    let robots = (0..4)
        .map(|i| {
            library
                .create_robot(&format!("Robot {i}"), 2026, None, &fixture::control())
                .unwrap()
        })
        .collect::<Vec<_>>();
    let stable = external(
        &root,
        "reader_a",
        "SELECT robot_id,definition_hash,stored_hash FROM discovery.publications ORDER BY robot_id",
    );
    let labels = (0..24).map(|i| format!("field {i}")).collect::<Vec<_>>();
    let fields = labels
        .iter()
        .map(|name| (name.as_str(), "int64"))
        .collect::<Vec<_>>();
    let path = dir.path().join("wide.wpilog");
    fixture::write(
        &path,
        &fields,
        &[
            (1, 1, 7i64.to_le_bytes().to_vec()),
            (24, 2, 9i64.to_le_bytes().to_vec()),
        ],
    );
    fixture::import(
        &library,
        &path,
        &robots[0],
        ImportDestination::CreateSession {
            label: "Wide".into(),
        },
    );
    let after = external(
        &root,
        "reader_b",
        "SELECT robot_id,definition_hash,stored_hash FROM discovery.publications ORDER BY robot_id",
    );
    for row in stable["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row[0] != robots[0])
    {
        assert!(after["rows"].as_array().unwrap().contains(row));
    }
    let start = std::time::Instant::now();
    let result = external(
        &root,
        "reader_c",
        "SELECT \"field 0\",\"field 23\" FROM observations.\"Robot 0\" ORDER BY source_sequence",
    );
    assert_eq!(result["rows"], json!([[7, null], [null, 9]]));
    println!(
        "24 fields / 4 robots fresh attach, bind, query: {:?}",
        start.elapsed()
    );
    let sql = "SELECT \"field 0\",\"field 23\" FROM signals.\"Robot 0\" ORDER BY source_time_us";
    let start = std::time::Instant::now();
    assert_eq!(
        external(&root, "analytical_reader", sql)["rows"],
        json!([[7, null], [7, 9]])
    );
    println!(
        "24 fields / 4 robots external analytical attach/bind/query: {:?}",
        start.elapsed()
    );
    let start = std::time::Instant::now();
    let snapshot = library.snapshot(&fixture::control()).unwrap();
    println!(
        "24 fields / 4 robots adapter preparation: {:?}",
        start.elapsed()
    );
    let start = std::time::Instant::now();
    let application = snapshot.execute(sql, Default::default(), &fixture::control());
    for entry in hawk_scope::diagnostics::snapshot()
        .entries
        .iter()
        .filter(|entry| entry.contains("query_bind") || entry.contains("query_native_execute"))
    {
        println!("{entry}");
    }
    let application = application.unwrap();
    assert_eq!(json!(application.rows), json!([["7", null], ["7", "9"]]));
    println!(
        "24 fields / 4 robots adapter analytical bind/query: {:?}",
        start.elapsed()
    );
    for line in hawk_scope::diagnostics::snapshot()
        .entries
        .iter()
        .filter(|line| line.contains("raw_publication_generated"))
    {
        println!("{line}");
    }
}

#[test]
fn native_runtime_gate() {
    let output = Command::new("python")
        .arg("scripts/probe_external_raw.py")
        .output()
        .unwrap();
    println!("{}", String::from_utf8_lossy(&output.stdout));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
