use crate::common;
use hawk_scope::core::{Control, Library, query::Limits};
#[test]
fn retained_faithful_duplicate_and_reopen() {
    let (dir, library, robot) = common::setup();
    let path = dir.path().join("input.wpilog");
    common::fixture(&path, false);
    let c = Control::default();
    let imported = library.import(&path, &robot, &c).unwrap();
    assert_eq!(imported.observations, 6);
    let retained = dir
        .path()
        .join(format!("originals/{}.wpilog", imported.source_id));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        std::fs::read(retained).unwrap()
    );
    let fields = library.discover("fields", Some(&robot), &c).unwrap();
    assert!(fields.complete);
    assert_eq!(fields.rows.len(), 5);
    let int_column = fields.rows.iter().find(|r| r[5] == "/value").unwrap()[7]
        .as_str()
        .unwrap();
    let data=library.query(&format!("SELECT _hs_source_sequence,_hs_source_time_us,{int_column} FROM lake.raw.robot_{robot} WHERE {int_column} IS NOT NULL ORDER BY _hs_source_sequence"),Limits::default(),&c).unwrap();
    assert_eq!(
        data.rows[0],
        vec![
            serde_json::json!("0"),
            serde_json::json!("10"),
            serde_json::json!("9007199254740993")
        ]
    );
    assert_eq!(data.rows[1][2], "42");
    for (name, expected) in [
        (
            "/array",
            serde_json::json!([["2", "11", ["1", "9223372036854775807"]]]),
        ),
        ("/opaque", serde_json::json!([["3", "12", "AP8B"]])),
        (
            "/.schema/Example",
            serde_json::json!([["4", "12", "aW50NjQgdmFsdWU7"]]),
        ),
        ("/reused", serde_json::json!([["5", "14", 1.5]])),
    ] {
        let column = fields.rows.iter().find(|r| r[5] == name).unwrap()[7]
            .as_str()
            .unwrap();
        let actual = library.query(&format!("SELECT _hs_source_sequence,_hs_source_time_us,{column} FROM lake.raw.robot_{robot} WHERE {column} IS NOT NULL ORDER BY _hs_source_sequence"), Limits::default(), &c).unwrap();
        assert!(actual.complete);
        assert_eq!(serde_json::json!(actual.rows), expected);
    }
    let renamed = dir.path().join("renamed.wpilog");
    std::fs::copy(&path, &renamed).unwrap();
    assert_eq!(
        library.import(&renamed, &robot, &c).unwrap().status,
        "duplicate_skipped"
    );
    let other = library.create_robot("Other", 2025, None, &c).unwrap();
    assert_eq!(
        library.import(&path, &other, &c).unwrap_err().code,
        "required_choice"
    );
    common::fixture(&path, true);
    assert_eq!(
        library.import(&path, &robot, &c).unwrap().status,
        "imported"
    );
    let reopened = Library::open(dir.path()).unwrap();
    assert_eq!(
        reopened.discover("sources", None, &c).unwrap().rows.len(),
        2
    );
    assert_eq!(
        reopened.discover("robots", None, &c).unwrap().rows[0][0],
        other
    );
}
#[test]
fn query_mutations_rejected_and_exact_values() {
    let (_dir, library, _) = common::setup();
    let c = Control::default();
    for sql in [
        "DELETE FROM catalog.robots",
        "SELECT 1; DROP TABLE catalog.robots",
        "COPY (SELECT 1) TO 'oops.csv'",
        "SELECT * FROM sqlite_query('__ducklake_metadata_lake','DELETE FROM ducklake_snapshot')",
        "SELECT * FROM query('DELETE FROM catalog.robots')",
        "WITH x AS (SELECT nextval('s')) SELECT * FROM x",
        "CALL ducklake_expire_snapshots('lake')",
        "SELECT 1 INTO danger",
        "SET enable_external_access=true",
    ] {
        assert!(library.query(sql, Limits::default(), &c).is_err(), "{sql}");
    }
    assert_eq!(library.discover("robots", None, &c).unwrap().rows.len(), 1);
    let result = library
        .query(
            "WITH x AS (SELECT 1 n UNION ALL SELECT 2) SELECT n, sum(n) OVER () FROM x ORDER BY n",
            Limits::default(),
            &c,
        )
        .unwrap();
    assert_eq!(result.rows.len(), 2);
    let result=library.query("SELECT 9007199254740993::BIGINT AS x, NULL::BIGINT AS x, from_base64('AP8=') b, [1::BIGINT,9223372036854775807] a",Limits::default(),&c).unwrap();
    assert_eq!(result.columns[0].name, result.columns[1].name);
    assert_eq!(result.rows[0][0], "9007199254740993");
    assert!(result.rows[0][1].is_null());
    assert_eq!(result.rows[0][2], "AP8=");
    assert_eq!(
        result.rows[0][3],
        serde_json::json!(["1", "9223372036854775807"])
    );
    let result = library
        .query(
            "SELECT * FROM range(4)",
            Limits {
                rows: 2,
                bytes: 1024,
            },
            &c,
        )
        .unwrap();
    assert!(!result.complete);
    assert_eq!(result.rows.len(), 2);
    let cancelled = Control::default();
    cancelled.cancel();
    assert_eq!(
        library
            .query("SELECT 1", Limits::default(), &cancelled)
            .unwrap_err()
            .code,
        "cancelled"
    );
}
#[test]
fn failed_decode_preserves_existing() {
    let (dir, l, r) = common::setup();
    let p = dir.path().join("input.wpilog");
    common::fixture(&p, false);
    l.import(&p, &r, &Default::default()).unwrap();
    std::fs::write(&p, b"bad").unwrap();
    assert!(l.import(&p, &r, &Default::default()).is_err());
    assert_eq!(
        l.discover("sources", None, &Default::default())
            .unwrap()
            .rows
            .len(),
        1
    );
}
#[test]
fn injected_failures_and_cancellation_are_atomic() {
    use hawk_scope::core::{Error, import::ImportPhase};
    let (dir, l, r) = common::setup();
    let p = dir.path().join("input.wpilog");
    common::fixture(&p, false);
    l.import(&p, &r, &Default::default()).unwrap();
    common::fixture(&p, true);
    for phase in [
        ImportPhase::Reading,
        ImportPhase::Prepared,
        ImportPhase::Writing,
        ImportPhase::BeforeCommit,
    ] {
        let outcome = l.import_with_progress(&p, &r, &Default::default(), |at| {
            if at == phase {
                Err(Error::new("injected_io", "Injected read/write failure"))
            } else {
                Ok(())
            }
        });
        assert_eq!(outcome.unwrap_err().code, "injected_io");
        assert_eq!(
            l.discover("sources", None, &Default::default())
                .unwrap()
                .rows
                .len(),
            1
        );
    }
    let old = l
        .query(
            &format!("SELECT * FROM lake.raw.robot_{r} ORDER BY _hs_source_sequence"),
            Limits::default(),
            &Control::default(),
        )
        .unwrap()
        .rows;
    for phase in [ImportPhase::Writing, ImportPhase::BeforeCommit] {
        let c = Control::default();
        let outcome = l.import_with_progress(&p, &r, &c, |at| {
            if at == phase {
                c.cancel()
            }
            Ok(())
        });
        assert_eq!(outcome.unwrap_err().code, "cancelled");
        assert_eq!(
            l.discover("sources", None, &Default::default())
                .unwrap()
                .rows
                .len(),
            1
        );
        assert_eq!(
            l.query(
                &format!("SELECT * FROM lake.raw.robot_{r} ORDER BY _hs_source_sequence"),
                Limits::default(),
                &Control::default()
            )
            .unwrap()
            .rows,
            old
        );
    }
}

#[test]
fn nested_unsigned_huge_integers_do_not_silently_wrap() {
    let (_d, library, _r) = common::setup();
    let error = library
        .query(
            "SELECT [340282366920938463463374607431768211455::UHUGEINT]",
            Limits::default(),
            &Control::default(),
        )
        .unwrap_err();
    assert_eq!(error.code, "unsupported_result_type");
}

#[test]
fn last_authoritative_metadata_identifies_matches() {
    let (dir, library, robot) = common::setup();
    let path = dir.path().join("metadata.wpilog");
    let c = Control::default();
    common::fixture::metadata_fixture(
        &path,
        &[
            ("/Subsystem/EventName", "string", b"MAREA".to_vec()),
            (
                "/Subsystem/MatchNumber",
                "int64",
                5i64.to_le_bytes().to_vec(),
            ),
        ],
    );
    library.import(&path, &robot, &c).unwrap();
    assert_eq!(
        library.discover("sessions", Some(&robot), &c).unwrap().rows[0][2],
        "practice"
    );
    common::fixture::metadata_fixture(
        &path,
        &[
            ("/DriverStation/EventName", "string", b"MAREA".to_vec()),
            ("/FMSInfo/MatchNumber", "int64", 5i64.to_le_bytes().to_vec()),
            ("/FMSInfo/MatchType", "int64", 2i64.to_le_bytes().to_vec()),
        ],
    );
    library.import(&path, &robot, &c).unwrap();
    let sessions = library.discover("sessions", Some(&robot), &c).unwrap();
    let combined = sessions.rows.iter().find(|row| row[2] == "match").unwrap();
    assert_eq!(combined[3], "MAREA");
    assert_eq!(combined[4], "5");
    assert_eq!(combined[5], "2");
    common::fixture::metadata_fixture(
        &path,
        &[
            ("/DriverStation/EventName", "string", b"MAREA".to_vec()),
            (
                "/DriverStation/MatchNumber",
                "int64",
                5i64.to_le_bytes().to_vec(),
            ),
            ("NT:/FMSInfo/EventName", "string", b"OTHER".to_vec()),
            (
                "NT:/FMSInfo/MatchNumber",
                "int64",
                5i64.to_le_bytes().to_vec(),
            ),
        ],
    );
    library.import(&path, &robot, &c).unwrap();
    let sessions = library.discover("sessions", Some(&robot), &c).unwrap();
    assert!(
        sessions
            .rows
            .iter()
            .any(|row| row[3] == "OTHER" && row[4] == "5")
    );
    assert_eq!(library.discover("sources", None, &c).unwrap().rows.len(), 3);
    common::fixture::metadata_fixture(
        &path,
        &[
            ("/DriverStation/EventName", "string", Vec::new()),
            ("/DriverStation/EventName", "string", b"MAREA".to_vec()),
            (
                "/DriverStation/MatchNumber",
                "int64",
                0i64.to_le_bytes().to_vec(),
            ),
            (
                "/DriverStation/MatchNumber",
                "int64",
                5i64.to_le_bytes().to_vec(),
            ),
        ],
    );
    library.import(&path, &robot, &c).unwrap();
    let sessions = library.discover("sessions", Some(&robot), &c).unwrap();
    let matched = sessions
        .rows
        .iter()
        .find(|r| r[2] == "match" && r[3] == "MAREA")
        .unwrap();
    assert_eq!(matched[3], "MAREA");
    assert_eq!(matched[4], "5");
}

#[test]
fn match_metadata_transitions_use_last_values() {
    let (dir, library, robot) = common::setup();
    let path = dir.path().join("transition.wpilog");
    let c = Control::default();
    for reset in [false, true] {
        let mut entries = vec![
            (
                "/DriverStation/MatchType",
                "int64",
                1i64.to_le_bytes().to_vec(),
            ),
            ("/DriverStation/EventName", "string", b"OLD".to_vec()),
            (
                "/DriverStation/MatchNumber",
                "int64",
                3i64.to_le_bytes().to_vec(),
            ),
            (
                "/DriverStation/MatchType",
                "int64",
                2i64.to_le_bytes().to_vec(),
            ),
            (
                "/DriverStation/MatchNumber",
                "int64",
                4i64.to_le_bytes().to_vec(),
            ),
            ("/DriverStation/EventName", "string", b"TXFOR".to_vec()),
        ];
        if reset {
            entries.extend([
                ("/NT/FMSInfo/EventName", "string", Vec::new()),
                ("/FMSInfo/MatchNumber", "int64", 0i64.to_le_bytes().to_vec()),
                (
                    "NT:/FMSInfo/MatchType",
                    "int64",
                    0i64.to_le_bytes().to_vec(),
                ),
            ]);
        }
        common::fixture::metadata_fixture(&path, &entries);
        library.import(&path, &robot, &c).unwrap();
        let sessions = library.discover("sessions", Some(&robot), &c).unwrap();
        if reset {
            assert!(sessions.rows.iter().any(|row| row[2] == "practice"));
        } else {
            assert_eq!(sessions.rows.len(), 1);
            assert_eq!(&sessions.rows[0][3..6], &["TXFOR", "4", "2"]);
        }
    }
}

#[test]
fn additional_robot_preserves_owners_and_retries_own_source() {
    use hawk_scope::core::import::ImportOptions;
    let (dir, library, a) = common::setup();
    let c = Control::default();
    let b = library.create_robot("B", 2026, None, &c).unwrap();
    let path = dir.path().join("same.wpilog");
    common::fixture(&path, false);
    let first = library.import(&path, &a, &c).unwrap();
    // A batch can permit additional assignments and still include new files.
    let other = hawk_scope::core::Library::open(dir.path().join("other")).unwrap();
    let robot = other.create_robot("Another", 2026, None, &c).unwrap();
    let independent = other
        .import_with_options(
            &path,
            &robot,
            ImportOptions {
                allow_additional_robot: true,
            },
            &c,
        )
        .unwrap();
    assert_eq!(independent.source_id, first.source_id);
    let before = library.discover("sources", Some(&a), &c).unwrap().rows;
    let choice = library.import(&path, &b, &c).unwrap_err();
    assert_eq!(choice.code, "required_choice");
    assert_eq!(
        choice.details.unwrap()["owners"],
        serde_json::json!([{"robot_id": a, "source_id": first.source_id}])
    );
    // A writer can proceed immediately after unresolved choice.
    let second = library
        .import_with_options(
            &path,
            &b,
            ImportOptions {
                allow_additional_robot: true,
            },
            &c,
        )
        .unwrap();
    assert_ne!(first.source_id, second.source_id);
    assert_eq!(library.discover("files", None, &c).unwrap().rows.len(), 1);
    assert_eq!(
        std::fs::read_dir(library.root.join("originals"))
            .unwrap()
            .count(),
        1
    );
    library.regenerate(&second.source_id, &c).unwrap();
    assert_eq!(
        library.discover("sources", Some(&a), &c).unwrap().rows,
        before
    );
    for (robot, source) in [(&a, &first.source_id), (&b, &second.source_id)] {
        let retry = library.import(&path, robot, &c).unwrap();
        assert_eq!(&retry.source_id, source);
        assert_eq!(retry.status, "duplicate_skipped");
    }
    let third = library.create_robot("C", 2026, None, &c).unwrap();
    assert_eq!(
        library
            .import(&path, &third, &c)
            .unwrap_err()
            .details
            .unwrap()["owners"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn batch_cancellation_and_injected_disk_full_preserve_commits() {
    use hawk_scope::core::{
        Error,
        import::{ImportFileOutcome, ImportOptions, ImportPhase},
    };
    for disk_full in [false, true] {
        let (dir, library, robot) = common::setup();
        let a = dir.path().join("a.wpilog");
        let b = dir.path().join("b.wpilog");
        common::fixture(&a, false);
        common::fixture(&b, true);
        let paths = vec![a.clone(), b.clone(), b];
        let c = Control::default();
        let batch = library.import_batch_with_progress(
            &paths,
            &robot,
            ImportOptions::default(),
            &c,
            |index, phase| {
                if index == 1 && phase == ImportPhase::BeforeCommit {
                    if disk_full {
                        // Inject an OS-classified storage error at the transaction boundary;
                        // this does not claim to exhaust the actual volume.
                        return Err(Error::from(std::io::Error::from(
                            std::io::ErrorKind::StorageFull,
                        )));
                    }
                    c.cancel();
                }
                Ok(())
            },
        );
        assert!(!batch.complete);
        let ImportFileOutcome::Completed { data } = &batch.files[0].outcome else {
            panic!("first file must commit")
        };
        let ImportFileOutcome::Failed { error } = &batch.files[1].outcome else {
            panic!("second file must fail")
        };
        assert_eq!(
            error.code,
            if disk_full { "disk_full" } else { "cancelled" }
        );
        assert!(matches!(
            batch.files[2].outcome,
            ImportFileOutcome::NotAttempted { .. }
        ));
        let reopened = Library::open(dir.path()).unwrap();
        let fresh = Control::default();
        assert_eq!(
            reopened
                .discover("sources", None, &fresh)
                .unwrap()
                .rows
                .len(),
            1
        );
        assert_eq!(
            std::fs::read(
                dir.path()
                    .join(format!("originals/{}.wpilog", data.source_id))
            )
            .unwrap(),
            std::fs::read(a).unwrap()
        );
        assert_eq!(
            reopened
                .query(
                    &format!("SELECT count(*) FROM lake.raw.robot_{robot}"),
                    Limits::default(),
                    &fresh
                )
                .unwrap()
                .rows[0][0],
            "6"
        );
        let retry = reopened.import_batch(&paths, &robot, ImportOptions::default(), &fresh);
        assert!(retry.complete);
        let statuses: Vec<_> = retry
            .files
            .iter()
            .map(|file| match &file.outcome {
                ImportFileOutcome::Completed { data } => data.status.as_str(),
                _ => panic!("retry failed"),
            })
            .collect();
        assert_eq!(
            statuses,
            ["duplicate_skipped", "imported", "duplicate_skipped"]
        );
    }
}

#[test]
fn practice_metadata_preserves_identity_observations_and_provenance() {
    let (dir, library, robot) = common::setup();
    let c = Control::default();
    let input = dir.path().join("practice.wpilog");
    common::fixture(&input, false);
    let imported = library.import(&input, &robot, &c).unwrap();
    let session = library.discover("sessions", Some(&robot), &c).unwrap().rows[0][0]
        .as_str()
        .unwrap()
        .to_owned();
    let capture = |library: &Library| {
        ["sources", "source_provenance", "fields", "recordings"]
            .map(|kind| library.discover(kind, Some(&robot), &c).unwrap().rows)
    };
    let before = capture(&library);
    let sql =
        format!("SELECT * FROM lake.raw.robot_{robot} ORDER BY _hs_source_id,_hs_source_sequence");
    let raw = library.query(&sql, Limits::default(), &c).unwrap();
    let retained = std::fs::read(
        library
            .root
            .join(format!("originals/{}.wpilog", imported.source_id)),
    )
    .unwrap();
    library
        .update_practice(
            &robot,
            &session,
            "  Tuning.wpilog  ",
            &[" Drive ".into(), "drive".into(), "PID".into()],
            &c,
        )
        .unwrap();
    let reopened = Library::open(dir.path()).unwrap();
    let found = reopened
        .search_sessions(" DRIVE ", Some(&robot), &c)
        .unwrap();
    assert_eq!(found.rows.len(), 1);
    assert_eq!(found.rows[0][0], session);
    assert_eq!(found.rows[0][6], "Tuning.wpilog");
    assert_eq!(found.rows[0][8], "[\"drive\",\"pid\"]");
    assert_ne!(raw.snapshot_id, found.snapshot_id);
    assert_eq!(capture(&reopened), before);
    assert_eq!(
        reopened.query(&sql, Limits::default(), &c).unwrap().rows,
        raw.rows
    );
    assert_eq!(
        std::fs::read(
            library
                .root
                .join(format!("originals/{}.wpilog", imported.source_id))
        )
        .unwrap(),
        retained
    );
    let other = library.create_robot("Test", 2026, Some(2713), &c).unwrap();
    assert_eq!(
        library
            .update_practice(&other, &session, "Wrong", &[], &c)
            .unwrap_err()
            .code,
        "ownership_mismatch"
    );
    let unchanged = library.discover("sessions", None, &c).unwrap();
    for (name, tags) in [
        ("", vec![]),
        ("Valid", vec!["".into()]),
        ("Valid", vec!["x".repeat(65)]),
    ] {
        assert_eq!(
            library
                .update_practice(&robot, &session, name, &tags, &c)
                .unwrap_err()
                .code,
            "invalid_arguments"
        );
    }
    assert_eq!(
        library.discover("sessions", None, &c).unwrap().snapshot_id,
        unchanged.snapshot_id
    );
    assert!(
        library
            .search_sessions("drive", Some(&other), &c)
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(
        library
            .search_sessions("", Some("missing"), &c)
            .unwrap_err()
            .code,
        "missing_entity"
    );
    let competition = dir.path().join("competition.wpilog");
    common::fixture::metadata_fixture(
        &competition,
        &[
            ("/DriverStation/EventName", "string", b"MAREA".to_vec()),
            ("/FMSInfo/MatchNumber", "int64", 5i64.to_le_bytes().to_vec()),
            ("/FMSInfo/MatchType", "int64", 2i64.to_le_bytes().to_vec()),
        ],
    );
    library.import(&competition, &robot, &c).unwrap();
    let match_session = library
        .search_sessions("MAREA", Some(&robot), &c)
        .unwrap()
        .rows[0][0]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        library
            .update_practice(&robot, &match_session, "Not practice", &[], &c)
            .unwrap_err()
            .code,
        "protected_session"
    );
    for search in ["MAREA", "Qualification 5", "2713", "Test"] {
        assert!(
            library
                .search_sessions(search, Some(&robot), &c)
                .unwrap()
                .rows
                .iter()
                .any(|r| r[0] == match_session)
        );
    }
}

#[test]
fn managed_storage_counts_all_files_and_propagates_errors_and_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path().join("library")).unwrap();
    std::fs::create_dir(library.root.join("originals")).unwrap();
    std::fs::write(library.root.join("originals/log"), [0; 7]).unwrap();
    std::fs::write(library.root.join("other.bin"), [0; 11]).unwrap();
    let usage = library.managed_storage(&Control::default()).unwrap();
    assert_eq!(usage.total_bytes, 18);
    assert_eq!(usage.path, library.root);
    let cancelled = Control::default();
    cancelled.cancel();
    assert_eq!(
        library.managed_storage(&cancelled).unwrap_err().code,
        "cancelled"
    );
    std::fs::remove_dir_all(&library.root).unwrap();
    assert_eq!(
        library
            .managed_storage(&Control::default())
            .unwrap_err()
            .code,
        "io"
    );
}

#[cfg(unix)]
#[test]
fn managed_storage_excludes_external_and_looping_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path().join("library")).unwrap();
    std::fs::write(dir.path().join("outside"), [0; 17]).unwrap();
    std::os::unix::fs::symlink(dir.path().join("outside"), library.root.join("external")).unwrap();
    std::os::unix::fs::symlink(&library.root, library.root.join("loop")).unwrap();
    let usage = library.managed_storage(&Control::default()).unwrap();
    assert_eq!(usage.total_bytes, 0);
    assert_eq!(usage.skipped_links, 2);
}

#[cfg(windows)]
#[test]
fn managed_storage_excludes_windows_junctions() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path().join("library")).unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("data"), [0; 17]).unwrap();
    // Junction creation needs no elevation, unlike symbolic links on some hosts.
    for (name, target) in [("external", outside), ("loop", library.root.clone())] {
        assert!(
            std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(library.root.join(name))
                .arg(target)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    let usage = library.managed_storage(&Control::default()).unwrap();
    assert_eq!(usage.total_bytes, 0);
    assert_eq!(usage.skipped_links, 2);
    std::fs::remove_dir(library.root.join("external")).unwrap();
    std::fs::remove_dir(library.root.join("loop")).unwrap();
}

#[test]
fn managed_storage_depth_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let mut nested = library.root.clone();
    for _ in 0..130 {
        nested.push("d");
    }
    std::fs::create_dir_all(nested).unwrap();
    assert_eq!(
        library
            .managed_storage(&Control::default())
            .unwrap_err()
            .code,
        "storage_limit"
    );
}
