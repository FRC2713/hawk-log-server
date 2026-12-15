use crate::common::interpretation_fixture as fixture;
use hawk_scope::core::{
    Library,
    import::ImportDestination,
    knowledge::{Evidence, EvidenceKind, NoteInput, SaveRequest, Scope, Status},
    mappings::SignalInput,
    sync::OperationStatus,
};
use std::path::Path;

/// Push every pending edit of `copy` to `shared`, then pull. Returns the outcomes in order.
fn sync(shared: &Library, copy: &Library, scratch: &Path) -> Vec<OperationStatus> {
    let mut outcomes = Vec::new();
    for pending in copy.pending_operations(&fixture::control()).unwrap() {
        let outcome = shared
            .apply_operation(
                &pending.operation_id,
                &pending.operation,
                pending.original.as_deref(),
                &fixture::control(),
            )
            .unwrap();
        copy.mark_operation(&pending.operation_id, &outcome, &fixture::control())
            .unwrap();
        outcomes.push(outcome.status);
    }
    pull(shared, copy, scratch);
    outcomes
}

fn pull(shared: &Library, copy: &Library, scratch: &Path) {
    let cursor = copy.sync_status(&fixture::control()).unwrap().cursor;
    let directory = scratch.join(format!("changes-{}", uuid::Uuid::new_v4().simple()));
    shared
        .export_changes(cursor, &directory, &fixture::control())
        .unwrap();
    copy.apply_changes(&directory, &fixture::control()).unwrap();
}

fn rows(library: &Library, sql: &str) -> Vec<Vec<serde_json::Value>> {
    library
        .query(sql, Default::default(), &fixture::control())
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .rows
}

/// Everything a reader can observe: shared catalog rows, telemetry, names and views.
pub(crate) fn observable(library: &Library) -> serde_json::Value {
    let snapshot = library.snapshot(&fixture::control()).unwrap();
    let rows = |_: &Library, sql: &str| {
        snapshot
            .execute(sql, Default::default(), &fixture::control())
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
            .rows
    };
    let mut state = serde_json::Map::new();
    for table in [
        "robots",
        "sessions",
        "practice_metadata",
        "session_references",
        "alignments",
        "recordings",
        "files",
        "sources",
        "fields",
        "signals",
        "signal_fields",
        "signal_aliases",
        "recorded_signals",
        "signal_columns",
        "raw_columns",
        "source_provenance",
        "knowledge",
        "knowledge_operations",
        "controls",
        "name_bindings",
        "name_aliases",
        "signal_name_reservations",
    ] {
        state.insert(
            table.into(),
            rows(
                library,
                &format!("SELECT * FROM catalog.{table} ORDER BY ALL"),
            )
            .into(),
        );
    }
    let mut names =
        serde_json::to_value(snapshot.readable_names(None, &fixture::control()).unwrap()).unwrap();
    names["snapshot_id"] = serde_json::Value::Null;
    state.insert("names".into(), names.clone());
    for relation in names["analytical_relations"].as_array().unwrap() {
        let relation = relation["relation"].as_str().unwrap();
        state.insert(
            relation.into(),
            rows(library, &format!("SELECT * FROM {relation} ORDER BY ALL")).into(),
        );
    }
    serde_json::Value::Object(state)
}

pub(crate) fn note(robot: &str, claim: &str) -> SaveRequest {
    SaveRequest {
        operation_id: uuid::Uuid::new_v4().simple().to_string(),
        id: None,
        expected_revision: None,
        note: NoteInput {
            title: "Battery".into(),
            claim: claim.into(),
            limits: "Fixture only".into(),
            scope: Scope::Robot {
                robot_id: robot.into(),
            },
            applicability_basis: "Stated for this robot".into(),
            status: Status::Inferred,
            evidence: vec![Evidence {
                kind: EvidenceKind::UserStatement,
                excerpt: "The battery sags under load.".into(),
                attribution: "Fixture user".into(),
                captured_at: "2026-11-23T00:00:00Z".into(),
                limits: "Fixture only".into(),
                telemetry: None,
                reference: None,
            }],
            confirmation: None,
        },
    }
}

struct Setup {
    dir: tempfile::TempDir,
    shared: Library,
    copy: Library,
    robot: String,
}
fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let shared = Library::open(dir.path().join("shared")).unwrap();
    let robot = shared
        .create_robot("Test", 2026, Some(2713), &fixture::control())
        .unwrap();
    let copy = Library::open(dir.path().join("copy")).unwrap();
    copy.initialize_replica(
        &shared.sync_status(&fixture::control()).unwrap().library_id,
        "https://scope.test",
        &fixture::control(),
    )
    .unwrap();
    pull(&shared, &copy, dir.path());
    Setup {
        dir,
        shared,
        copy,
        robot,
    }
}

#[test]
fn offline_edits_replay_on_the_shared_library_and_both_end_identical() {
    let Setup {
        dir,
        shared,
        copy,
        robot,
    } = setup();
    let path = |name: &str| dir.path().join(name);
    fixture::session_a(&path("a.wpilog"));
    let a = fixture::import(
        &shared,
        &path("a.wpilog"),
        &robot,
        ImportDestination::CreateSession {
            label: "Practice A".into(),
        },
    );
    pull(&shared, &copy, dir.path());
    assert_eq!(observable(&shared), observable(&copy));

    // Offline on the copy: import, map across both logs, rename, note, practice edit.
    fixture::session_b(&path("b.wpilog"));
    let b = fixture::import(
        &copy,
        &path("b.wpilog"),
        &robot,
        ImportDestination::CreateSession {
            label: "Practice B".into(),
        },
    );
    let input = SignalInput {
        name: "speed".into(),
        aliases: vec![],
        field_ids: vec![
            fixture::declaration(&copy, &a, "x"),
            fixture::declaration(&copy, &b, "x"),
        ],
    };
    let signal = copy
        .create_signal(&robot, &input, &fixture::control())
        .unwrap();
    copy.knowledge_save(&note(&robot, "The battery sags"), &fixture::control())
        .unwrap();
    let session_a = rows(
        &copy,
        &format!("SELECT session_id FROM catalog.recordings r JOIN catalog.sources s ON s.recording_id=r.id WHERE s.id='{a}'"),
    )[0][0]
        .as_str()
        .unwrap()
        .to_owned();
    copy.update_practice(
        &robot,
        &session_a,
        "Practice A, tuned",
        &["drive".into()],
        &fixture::control(),
    )
    .unwrap();
    let revision: i64 = copy
        .snapshot(&fixture::control())
        .unwrap()
        .execute("SELECT 1", Default::default(), &fixture::control())
        .unwrap()
        .snapshot_id
        .parse()
        .unwrap();
    copy.establish_alignment(&session_a, Some(&a), revision, &fixture::control())
        .unwrap();
    copy.set_query_name("robot", &robot, 1, "Hawk", &fixture::control())
        .unwrap();
    let hoot = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/synthetic-two-double.hoot");
    fixture::import(
        &copy,
        &hoot,
        &robot,
        ImportDestination::CreateSession {
            label: "Bench".into(),
        },
    );
    let spare = copy
        .create_robot("Spare", 2026, None, &fixture::control())
        .unwrap();
    fixture::integers(&path("d.wpilog"), &[(2, 4, 3)]);
    copy.import(&path("d.wpilog"), &spare, &fixture::control())
        .unwrap();
    let status = copy.sync_status(&fixture::control()).unwrap();
    assert_eq!((status.pending, status.conflicts), (9, 0));

    // Meanwhile the shared library takes another import.
    fixture::integers(&path("c.wpilog"), &[(1, 5, 7)]);
    fixture::import(
        &shared,
        &path("c.wpilog"),
        &robot,
        ImportDestination::CreateSession {
            label: "Practice C".into(),
        },
    );

    let outcomes = sync(&shared, &copy, dir.path());
    assert_eq!(outcomes, vec![OperationStatus::Applied; 9]);
    assert_eq!(observable(&shared), observable(&copy));
    let status = copy.sync_status(&fixture::control()).unwrap();
    assert_eq!(
        (status.pending, status.conflicts, status.rejected),
        (0, 0, 0)
    );
    // The same identities on both sides, including the content-derived source.
    assert_eq!(
        shared.signals(&robot, &fixture::control()).unwrap()[0].id,
        signal.id,
        "signal keeps the copy's ID"
    );
    assert_eq!(
        rows(
            &shared,
            &format!("SELECT count(*) FROM catalog.sources WHERE id='{b}'")
        ),
        vec![vec![serde_json::json!("1")]]
    );

    // A replayed push changes nothing.
    let replayed = copy.pending_operations(&fixture::control()).unwrap();
    assert!(replayed.is_empty());
}

#[test]
fn stale_edits_become_conflicts_and_the_copy_takes_the_shared_version() {
    let Setup {
        dir,
        shared,
        copy,
        robot,
    } = setup();
    let path = dir.path().join("a.wpilog");
    fixture::session_a(&path);
    let a = fixture::import(
        &shared,
        &path,
        &robot,
        ImportDestination::CreateSession {
            label: "Practice A".into(),
        },
    );
    let field = fixture::declaration(&shared, &a, "x");
    let signal = shared
        .create_signal(
            &robot,
            &SignalInput {
                name: "speed".into(),
                aliases: vec![],
                field_ids: vec![field.clone()],
            },
            &fixture::control(),
        )
        .unwrap();
    pull(&shared, &copy, dir.path());

    let edit = |name: &str| SignalInput {
        name: name.into(),
        aliases: vec![],
        field_ids: vec![field.clone()],
    };
    shared
        .update_signal(
            &robot,
            &signal.id,
            1,
            &edit("velocity"),
            &fixture::control(),
        )
        .unwrap();
    copy.update_signal(&robot, &signal.id, 1, &edit("pace"), &fixture::control())
        .unwrap();

    let outcomes = sync(&shared, &copy, dir.path());
    assert_eq!(outcomes, vec![OperationStatus::Conflict]);
    assert_eq!(observable(&shared), observable(&copy));
    assert_eq!(
        copy.signals(&robot, &fixture::control()).unwrap()[0].name,
        "velocity"
    );
    let status = copy.sync_status(&fixture::control()).unwrap();
    assert_eq!((status.pending, status.conflicts), (0, 1));

    // The conflict is listed in words until someone dismisses it, once.
    let problems = copy.sync_problems(&fixture::control()).unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].edit, "Save signal pace");
    assert_eq!(problems[0].status, OperationStatus::Conflict);
    assert!(problems[0].error.is_some());
    copy.dismiss_problem(&problems[0].operation_id, &fixture::control())
        .unwrap();
    assert!(copy.sync_problems(&fixture::control()).unwrap().is_empty());
    assert_eq!(copy.sync_status(&fixture::control()).unwrap().conflicts, 0);
    assert_eq!(
        copy.dismiss_problem(&problems[0].operation_id, &fixture::control())
            .unwrap_err()
            .code,
        "missing_entity"
    );
}

#[test]
fn the_same_log_imported_on_two_copies_becomes_one_source() {
    let Setup {
        dir,
        shared,
        copy,
        robot,
    } = setup();
    let other = Library::open(dir.path().join("other")).unwrap();
    other
        .initialize_replica(
            &shared.sync_status(&fixture::control()).unwrap().library_id,
            "https://scope.test",
            &fixture::control(),
        )
        .unwrap();
    pull(&shared, &other, dir.path());
    let path = dir.path().join("a.wpilog");
    fixture::session_a(&path);
    let first = copy
        .import(&path, &robot, &fixture::control())
        .unwrap()
        .source_id;
    let second = other
        .import(&path, &robot, &fixture::control())
        .unwrap()
        .source_id;
    assert_eq!(first, second);

    assert_eq!(
        sync(&shared, &copy, dir.path()),
        vec![OperationStatus::Applied]
    );
    assert_eq!(
        sync(&shared, &other, dir.path()),
        vec![OperationStatus::Applied]
    );
    pull(&shared, &copy, dir.path());
    let shared_state = observable(&shared);
    assert_eq!(shared_state, observable(&copy));
    assert_eq!(shared_state, observable(&other));
    assert_eq!(
        rows(&shared, "SELECT count(*) FROM catalog.sources"),
        vec![vec![serde_json::json!("1")]]
    );
    let cursor = copy.sync_status(&fixture::control()).unwrap().cursor;
    shared.regenerate(&first, &fixture::control()).unwrap();
    let delta = shared
        .export_changes(cursor, &dir.path().join("regenerated"), &fixture::control())
        .unwrap();
    assert_eq!(delta.sources.len(), 1);
    assert!(delta.originals.is_empty());
}

#[test]
fn a_copy_refuses_to_pull_before_pushing_and_only_copies_pull() {
    let Setup {
        dir,
        shared,
        copy,
        robot,
    } = setup();
    copy.knowledge_save(&note(&robot, "Unpushed"), &fixture::control())
        .unwrap();
    let directory = dir.path().join("changes");
    let cursor = copy.sync_status(&fixture::control()).unwrap().cursor;
    shared
        .export_changes(cursor, &directory, &fixture::control())
        .unwrap();
    assert_eq!(
        copy.apply_changes(&directory, &fixture::control())
            .unwrap_err()
            .code,
        "push_required"
    );
    assert_eq!(
        shared
            .apply_changes(&directory, &fixture::control())
            .unwrap_err()
            .code,
        "invalid_destination"
    );
    assert_eq!(
        copy.export_changes(None, &dir.path().join("from-copy"), &fixture::control())
            .unwrap_err()
            .code,
        "invalid_destination"
    );
}

#[test]
fn refused_import_keeps_the_only_original_after_linking() {
    use hawk_scope::core::sync::{Operation, OperationOutcome};
    let dir = tempfile::tempdir().unwrap();
    let shared = Library::open(dir.path().join("shared")).unwrap();
    shared.initialize(&fixture::control()).unwrap();
    let local = Library::open(dir.path().join("local")).unwrap();
    let robot = local
        .create_robot("Bench", 2026, None, &fixture::control())
        .unwrap();
    let path = dir.path().join("bench.wpilog");
    fixture::session_a(&path);
    local.import(&path, &robot, &fixture::control()).unwrap();
    let id = shared.sync_status(&fixture::control()).unwrap().library_id;
    local
        .link_replica(&id, "https://scope.test", true, &fixture::control())
        .unwrap();
    let mut retained = None;
    for pending in local.pending_operations(&fixture::control()).unwrap() {
        let outcome = if matches!(pending.operation, Operation::Import(_)) {
            retained = pending.original;
            OperationOutcome {
                status: OperationStatus::Rejected,
                error: None,
            }
        } else {
            shared
                .apply_operation(
                    &pending.operation_id,
                    &pending.operation,
                    None,
                    &fixture::control(),
                )
                .unwrap()
        };
        local
            .mark_operation(&pending.operation_id, &outcome, &fixture::control())
            .unwrap();
    }
    pull(&shared, &local, dir.path());
    assert_eq!(local.sync_status(&fixture::control()).unwrap().rejected, 1);
    assert_eq!(
        std::fs::read(retained.unwrap()).unwrap(),
        std::fs::read(path).unwrap()
    );
}

#[test]
fn a_linked_library_sends_its_whole_history_to_an_empty_shared_library() {
    use hawk_scope::core::alignment_candidates::{CandidateRequest, Proposal};
    let dir = tempfile::tempdir().unwrap();
    let shared = Library::open(dir.path().join("shared")).unwrap();
    shared.initialize(&fixture::control()).unwrap();
    let local = Library::open(dir.path().join("local")).unwrap();
    let robot = local
        .create_robot("Test", 2026, Some(2713), &fixture::control())
        .unwrap();
    let reference_path = dir.path().join("reference.wpilog");
    let target_path = dir.path().join("target.wpilog");
    for (path, time) in [(&reference_path, 10), (&target_path, 110)] {
        fixture::write(
            path,
            &[("speed", "int64")],
            &[(1, time, 42i64.to_le_bytes().to_vec())],
        );
    }
    let reference = fixture::import(
        &local,
        &reference_path,
        &robot,
        ImportDestination::CreateSession {
            label: "Bench".into(),
        },
    );
    let session = rows(&local, "SELECT id FROM catalog.sessions")[0][0]
        .as_str()
        .unwrap()
        .to_owned();
    let target = fixture::import(
        &local,
        &target_path,
        &robot,
        ImportDestination::AttachSession {
            session_id: session.clone(),
        },
    );
    let report = local
        .preview_alignment_candidate(
            &CandidateRequest {
                session,
                source: target.clone(),
                field: fixture::declaration(&local, &target, "speed"),
                reference_source: reference.clone(),
                reference_field: fixture::declaration(&local, &reference, "speed"),
                proposal: Proposal::ManualOffset { offset_us: -100 },
            },
            &fixture::control(),
        )
        .unwrap();
    local
        .apply_alignment_candidate(&report.html, &report.digest, &fixture::control())
        .unwrap();
    local
        .knowledge_save(&note(&robot, "The battery sags"), &fixture::control())
        .unwrap();
    // A stray file has neither an assignment nor an outstanding conflict.
    std::fs::write(local.root.join("originals/stray.wpilog"), b"stray").unwrap();

    let shared_id = shared.sync_status(&fixture::control()).unwrap().library_id;
    let pending = local
        .link_replica(&shared_id, "https://scope.test", true, &fixture::control())
        .unwrap();
    assert_eq!(pending, 5);
    assert_eq!(
        local
            .link_replica(&shared_id, "https://scope.test", true, &fixture::control())
            .unwrap_err()
            .code,
        "invalid_destination",
        "a copy can't link again"
    );
    assert_eq!(
        sync(&shared, &local, dir.path()),
        vec![OperationStatus::Applied; 5]
    );
    assert_eq!(observable(&shared), observable(&local));
    let status = local.sync_status(&fixture::control()).unwrap();
    assert_eq!(status.library_id, shared_id);
    assert_eq!(
        (status.pending, status.conflicts, status.rejected),
        (0, 0, 0)
    );
    assert_eq!(
        rows(
            &shared,
            &format!("SELECT offset_us FROM catalog.alignments WHERE source_id='{target}'")
        ),
        vec![vec![serde_json::json!("-100")]]
    );
    assert!(!local.root.join("originals/stray.wpilog").exists());
    assert_eq!(
        std::fs::read_dir(local.root.join("originals"))
            .unwrap()
            .count(),
        2
    );

    // The linked copy keeps syncing like any other.
    local
        .knowledge_save(&note(&robot, "After linking"), &fixture::control())
        .unwrap();
    assert_eq!(
        sync(&shared, &local, dir.path()),
        vec![OperationStatus::Applied]
    );
    assert_eq!(observable(&shared), observable(&local));
}

#[test]
fn an_alignment_reviewed_on_a_copy_is_derived_again_and_applied_on_the_shared_library() {
    use hawk_scope::core::alignment_candidates::{CandidateRequest, Proposal};
    let Setup {
        dir,
        shared,
        copy,
        robot,
    } = setup();
    let reference_path = dir.path().join("reference.wpilog");
    let target_path = dir.path().join("target.wpilog");
    for (path, time) in [(&reference_path, 10), (&target_path, 110)] {
        fixture::write(
            path,
            &[("speed", "int64")],
            &[(1, time, 42i64.to_le_bytes().to_vec())],
        );
    }
    let reference = fixture::import(
        &shared,
        &reference_path,
        &robot,
        ImportDestination::CreateSession {
            label: "Bench".into(),
        },
    );
    let session = rows(&shared, "SELECT id FROM catalog.sessions")[0][0]
        .as_str()
        .unwrap()
        .to_owned();
    let target = fixture::import(
        &shared,
        &target_path,
        &robot,
        ImportDestination::AttachSession {
            session_id: session.clone(),
        },
    );
    pull(&shared, &copy, dir.path());

    let report = copy
        .preview_alignment_candidate(
            &CandidateRequest {
                session,
                source: target.clone(),
                field: fixture::declaration(&copy, &target, "speed"),
                reference_source: reference.clone(),
                reference_field: fixture::declaration(&copy, &reference, "speed"),
                proposal: Proposal::ManualOffset { offset_us: -100 },
            },
            &fixture::control(),
        )
        .unwrap();
    copy.apply_alignment_candidate(&report.html, &report.digest, &fixture::control())
        .unwrap();
    assert_eq!(
        sync(&shared, &copy, dir.path()),
        vec![OperationStatus::Applied]
    );
    assert_eq!(
        rows(
            &shared,
            &format!("SELECT offset_us,method FROM catalog.alignments WHERE source_id='{target}'")
        ),
        vec![vec![
            serde_json::json!("-100"),
            serde_json::json!("manual_offset")
        ]]
    );
    assert_eq!(observable(&shared), observable(&copy));
}
