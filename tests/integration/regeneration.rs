use crate::common;
use hawk_scope::core::{
    Control, Library,
    import::{ImportDestination, ImportOptions, ImportPhase, ImportSelection},
    query::Limits,
};
use std::process::Command;
fn rows(l: &Library, sql: &str) -> Vec<Vec<serde_json::Value>> {
    l.query(sql, Limits::default(), &Control::default())
        .unwrap()
        .rows
}
#[test]
fn mixed_formats_regenerate_with_stable_identity_and_cross_process_snapshot() {
    let (dir, l, robot) = common::setup();
    let wp = dir.path().join("a.wpilog");
    common::fixture(&wp, false);
    let first = l.import(&wp, &robot, &Control::default()).unwrap();
    let hp = dir.path().join("a.hoot");
    std::fs::copy("tests/fixtures/synthetic-two-double.hoot", &hp).unwrap();
    let batch = l
        .import_selection_with_progress(
            &[hp.clone()],
            &robot,
            ImportOptions::default(),
            &ImportSelection {
                destination: ImportDestination::CreateSession {
                    label: "Practice".into(),
                },
                run_directory: None,
            },
            &Control::default(),
            |_, _| Ok(()),
        )
        .unwrap();
    assert!(batch.complete);
    let sources = rows(
        &l,
        "SELECT id,retained_path FROM catalog.sources JOIN catalog.files USING(sha256) ORDER BY id",
    );
    let practice = rows(&l, "SELECT id FROM catalog.sessions WHERE name='Practice'");
    l.update_practice(
        &robot,
        practice[0][0].as_str().unwrap(),
        "Reviewed practice",
        &["tag".into()],
        &Control::default(),
    )
    .unwrap();
    let practice_metadata = rows(
        &l,
        "SELECT * FROM catalog.practice_metadata ORDER BY session_id",
    );
    let metadata_sql = "SELECT * FROM catalog.fields ORDER BY id";
    let fields = rows(&l, metadata_sql);
    let provenance = rows(
        &l,
        "SELECT * FROM catalog.source_provenance ORDER BY source_id",
    );
    let sessions = rows(&l, "SELECT * FROM catalog.sessions ORDER BY id");
    let recordings = rows(&l, "SELECT * FROM catalog.recordings ORDER BY id");
    let query =
        format!("SELECT * FROM lake.raw.robot_{robot} ORDER BY _hs_source_id,_hs_source_sequence");
    let expected = rows(&l, &query);
    let controls = rows(
        &l,
        "SELECT * FROM catalog.controls ORDER BY source_id,record_sequence",
    );
    std::fs::remove_file(wp).unwrap();
    std::fs::remove_file(hp).unwrap();
    let snapshot = l.snapshot(&Control::default()).unwrap();
    assert_eq!(
        snapshot
            .execute(&query, Limits::default(), &Control::default())
            .unwrap()
            .rows,
        expected
    );
    for row in sources {
        let source = row[0].as_str().unwrap();
        let retained = l.root.join(row[1].as_str().unwrap());
        let bytes = std::fs::read(&retained).unwrap();
        if source == first.source_id {
            let output = Command::new(env!("CARGO_BIN_EXE_hawk-scope"))
                .arg("--library")
                .arg(dir.path())
                .args(["regenerate", "--source", source])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
        } else {
            assert_eq!(
                l.regenerate(source, &Control::default()).unwrap().revision,
                2
            );
        }
        assert_eq!(std::fs::read(retained).unwrap(), bytes);
    }
    assert_eq!(
        snapshot
            .execute(&query, Limits::default(), &Control::default())
            .unwrap()
            .rows,
        expected
    );
    let held_revisions = snapshot
        .execute(
            "SELECT revision FROM catalog.sources ORDER BY id",
            Limits::default(),
            &Control::default(),
        )
        .unwrap();
    assert!(held_revisions.rows.iter().all(|row| row[0] == "1"));
    assert!(
        rows(&l, "SELECT revision FROM catalog.sources")
            .iter()
            .all(|row| row[0] == "2")
    );
    let l = Library::open(dir.path()).unwrap();
    assert_eq!(rows(&l, &query), expected);
    assert_eq!(rows(&l, metadata_sql), fields);
    assert_eq!(
        rows(
            &l,
            "SELECT * FROM catalog.practice_metadata ORDER BY session_id"
        ),
        practice_metadata
    );
    assert_eq!(
        rows(
            &l,
            "SELECT * FROM catalog.source_provenance ORDER BY source_id"
        ),
        provenance
    );
    assert_eq!(
        rows(&l, "SELECT * FROM catalog.sessions ORDER BY id"),
        sessions
    );
    assert_eq!(
        rows(&l, "SELECT * FROM catalog.recordings ORDER BY id"),
        recordings
    );
    assert_eq!(
        rows(
            &l,
            "SELECT * FROM catalog.controls ORDER BY source_id,record_sequence"
        ),
        controls
    );
}
#[test]
fn cancellation_corruption_and_stale_preparation_preserve_publication() {
    let (dir, l, robot) = common::setup();
    let p = dir.path().join("a.wpilog");
    common::fixture(&p, false);
    let source = l.import(&p, &robot, &Control::default()).unwrap().source_id;
    let query = format!("SELECT * FROM lake.raw.robot_{robot} ORDER BY _hs_source_sequence");
    let expected = rows(&l, &query);
    for stop in [ImportPhase::Writing, ImportPhase::BeforeCommit] {
        let c = Control::default();
        let snapshot = l.snapshot(&c).unwrap();
        let prior = rows(&l, "SELECT * FROM catalog.sources");
        assert_eq!(
            l.regenerate_with_progress(&source, &c, |phase| {
                if phase == stop {
                    c.cancel();
                }
                Ok(())
            })
            .unwrap_err()
            .code,
            "cancelled"
        );
        assert_eq!(rows(&l, "SELECT * FROM catalog.sources"), prior);
        assert_eq!(rows(&l, &query), expected);
        assert_eq!(
            snapshot
                .execute(&query, Limits::default(), &Control::default())
                .unwrap()
                .rows,
            expected
        );
    }
    let mut competing = false;
    assert_eq!(
        l.regenerate_with_progress(&source, &Control::default(), |phase| {
            if phase == ImportPhase::Prepared && !competing {
                competing = true;
                l.regenerate(&source, &Control::default())?;
            }
            Ok(())
        })
        .unwrap_err()
        .code,
        "conflict"
    );
    assert_eq!(rows(&l, &query), expected);
    let retained = l.root.join(format!("originals/{source}.wpilog"));
    std::fs::write(&retained, b"corrupt").unwrap();
    assert_eq!(
        l.regenerate(&source, &Control::default()).unwrap_err().code,
        "invalid_retained_original"
    );
    std::fs::remove_file(retained).unwrap();
    assert!(l.regenerate(&source, &Control::default()).is_err());
    assert_eq!(rows(&l, &query), expected);
}
