use super::*;

#[test]
fn incompatible_library_interrupted_reset_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    std::fs::write(library.root.join("reset-in-progress"), "").unwrap();
    assert_eq!(
        Catalog::load(&library, &Control::default())
            .err()
            .unwrap()
            .code,
        "reset_failed"
    );
    // Even a corrupt remaining catalog must not be attached before reset can resume.
    std::fs::write(library.root.join("catalog.sqlite"), "partial").unwrap();
    assert_eq!(
        Catalog::load(&library, &Control::default())
            .err()
            .unwrap()
            .code,
        "reset_failed"
    );
    library.reset_library(&Control::default()).unwrap();
    assert!(
        Catalog::load(&library, &Control::default())
            .unwrap()
            .sources
            .is_empty()
    );
}

#[test]
fn incompatible_library_delete_click_requires_confirmation_and_reopens() {
    let (_dir, mut app) = app();
    app.loaded = false;
    let catalog = app.library.root.join("catalog.sqlite");
    std::fs::write(&catalog, "legacy").unwrap();
    app.catalog_error = Some(Error::new("unsupported_schema", "Old library"));
    let ctx = egui::Context::default();
    let output = frame(&ctx, vec![], |ui| app.startup_view(ui));
    click(
        &ctx,
        text_rect(&output, "Delete library…").center(),
        |ui| app.startup_view(ui),
    );
    let output = frame(&ctx, vec![], |ui| app.startup_view(ui));
    assert!(catalog.exists());
    click(&ctx, text_rect(&output, "Cancel").center(), |ui| {
        app.startup_view(ui)
    });
    assert!(!app.confirm_delete_library);
    assert!(catalog.exists());
    let output = frame(&ctx, vec![], |ui| app.startup_view(ui));
    click(
        &ctx,
        text_rect(&output, "Delete library…").center(),
        |ui| app.startup_view(ui),
    );
    let output = frame(&ctx, vec![], |ui| app.startup_view(ui));
    click(&ctx, text_rect(&output, "Delete library").center(), |ui| {
        app.startup_view(ui)
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.catalog_job.is_some() {
        app.poll();
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.loaded);
    assert!(app.catalog_error.is_none());
    assert!(app.catalog.sources.is_empty());
    assert!(!catalog.exists());
}

#[test]
fn incompatible_library_offers_confirmed_deletion_only() {
    let (dir, mut app) = app();
    app.loaded = false;
    for code in ["unsupported_schema", "unsupported_layout", "reset_failed"] {
        app.catalog_error = Some(Error::new(code, "Incompatible library"));
        assert!(rendered_text(|ui| app.startup_view(ui)).contains("Delete library…"));
    }
    app.confirm_delete_library = true;
    let ctx = egui::Context::default();
    frame(&ctx, vec![], |ui| app.startup_view(ui));
    let text = output_text(&frame(&ctx, vec![], |ui| app.startup_view(ui)));
    assert!(text.contains("Delete library?"));
    assert!(text.contains("This cannot be undone."));
    assert!(text.contains("Original logs outside this folder will not be deleted."));
    assert!(dir.path().exists());
    app.confirm_delete_library = false;
    app.catalog_error = Some(Error::new("runtime_missing", "Missing runtime"));
    assert!(!rendered_text(|ui| app.startup_view(ui)).contains("Delete library"));
}
use serde_json::json;

#[test]
fn unavailable_review_can_recheck_without_top_level_error() {
    let (_directory, mut app) = app();
    let group = ImportGroupRequest {
        inputs: vec!["missing.hoot".into()],
        ..Default::default()
    };
    app.intake.request.groups.push(group.clone());
    app.intake.review = Some(ImportBatchReview {
        groups: vec![crate::core::import::review::ImportGroupReview {
            request: group,
            state: ReviewState::Excluded,
            files: vec![],
            reasons: vec!["File unavailable".into()],
        }],
    });
    assert!(app.intake.review_error.is_none());
    assert!(render_batch_text(&mut app).contains("Recheck files"));
    app.intake.review.as_mut().unwrap().groups[0]
        .request
        .excluded = true;
    assert!(!render_batch_text(&mut app).contains("Recheck files"));
}

#[test]
fn completed_groups_leave_pending_queue_but_partial_runs_keep_membership() {
    let (_directory, mut app) = app();
    let completed = ImportOutcome {
        status: "imported".into(),
        robot_id: "robot".into(),
        source_id: "source".into(),
        observations: 1,
    };
    let single = ImportGroupRequest {
        inputs: vec!["done.wpilog".into()],
        ..Default::default()
    };
    let run = ImportGroupRequest {
        inputs: vec!["bus1.hoot".into(), "bus2.hoot".into()],
        run_directory: Some("run".into()),
        run_expanded: true,
        ..Default::default()
    };
    app.intake.request.groups = vec![single.clone(), run.clone()];
    app.intake.executing_context = vec![(0, single), (1, run.clone()), (1, run)];
    let failure = crate::core::import::ImportFileResult {
        path: "bus2.hoot".into(),
        outcome: ImportFileOutcome::Failed {
            error: Error::new("decode", "Bad log"),
        },
    };
    let mut batch = single_batch(completed.clone());
    batch.files.push(single_batch(completed).files.remove(0));
    batch.files.push(failure);
    app.remove_completed_groups(&batch);
    assert_eq!(app.intake.request.groups.len(), 1);
    assert_eq!(app.intake.request.groups[0].inputs.len(), 2);
    assert!(app.intake.request.groups[0].run_expanded);
    app.intake.history.push(batch);
    app.dismiss_import();
    assert_eq!(app.intake.history.len(), 1);
    // A later successful recovery removes the remaining group; close clears old failures too.
    app.intake.request.groups.clear();
    app.dismiss_import();
    assert!(app.intake.history.is_empty());
}

#[test]
fn taller_catalog_displays_more_field_rows() {
    let (_directory, mut app) = app();
    app.catalog = catalog();
    let template = app.catalog.fields[0].clone();
    app.catalog.fields = (0..100)
        .map(|index| model::Field {
            name: format!("row_{index:03}"),
            column: format!("f_{index}"),
            ..template.clone()
        })
        .collect();
    app.select_session("first".into());
    let mut rows = |height| {
        let context = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, height),
            )),
            ..Default::default()
        };
        let mut warmup = context.run_ui(input(), |ui| app.catalog_view(ui));
        warmup.textures_delta.clear();
        let mut output = context.run_ui(input(), |ui| app.catalog_view(ui));
        output.textures_delta.clear();
        output_text(&output)
            .lines()
            .filter(|line| line.starts_with("row_"))
            .count()
    };
    let short = rows(700.0);
    let tall = rows(1200.0);
    assert!(tall > short + 10, "short={short}, tall={tall}");
}

#[test]
fn event_named_practice_keeps_separate_branch_and_reveals_match() {
    let (_directory, mut app) = app();
    app.catalog = catalog();
    let session = &mut app.catalog.sessions[1];
    session.kind = "match".into();
    session.event = "Practice".into();
    session.match_type = "2".into();
    session.number = "7".into();
    app.reveal_session("second".into());
    let context = egui::Context::default();
    frame(&context, vec![], |ui| app.catalog_view(ui));
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    let text = output_text(&output);
    assert_eq!(text.lines().filter(|line| *line == "Practice").count(), 2);
    assert!(text.contains("Practice one"));
    assert!(text.contains("Qualification 7"));
    assert!(app.pending_tree_reveal.is_none());
    app.search = "Qualification 7".into();
    frame(&context, vec![], |ui| app.catalog_view(ui));
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(!output_text(&output).contains("Practice one"));
    assert!(output_text(&output).contains("Qualification 7"));
}
#[path = "../../tests/common/fixture.rs"]
mod fixture;

#[test]
fn imported_catalog_load_resolves_source_session_and_fields() {
    let (directory, mut app) = app();
    let control = Control::default();
    let robot = app
        .library
        .create_robot("Imported robot", 2026, None, &control)
        .unwrap();
    let input = directory.path().join("desktop.wpilog");
    fixture::fixture(&input, false);
    let imported = app.library.import(&input, &robot, &control).unwrap();
    let source_id = imported.source_id.clone();
    app.catalog = Catalog::load(&app.library, &control).unwrap();
    assert_eq!(app.catalog.sessions.len(), 1);
    assert_eq!(app.catalog.sources.len(), 1);
    assert_eq!(app.catalog.fields.len(), 5);
    let session = app.catalog.sessions[0].id.clone();
    assert_eq!(app.catalog.sessions[0].robot, robot);
    assert_eq!(app.catalog.sources[0].id, source_id);
    assert_eq!(app.catalog.sources[0].session, session);
    assert_eq!(app.catalog.sources_for(&session).count(), 1);
    assert!(
        app.catalog
            .fields
            .iter()
            .all(|field| field.source == source_id && field.robot == robot)
    );
    assert_eq!(app.catalog.matching_fields(&session, false, "").len(), 5);
    app.intake.history.push(single_batch(imported));
    assert_eq!(app.imported_session(), Some(session.clone()));
    app.select_session(session.clone());
    assert_eq!(app.selected_session, Some(session));
}

fn app() -> (tempfile::TempDir, Desktop) {
    let directory = tempfile::tempdir().unwrap();
    let mut app = Desktop::new(Library::open(directory.path()).unwrap());
    app.catalog_job = None;
    app.loaded = true;
    (directory, app)
}
fn catalog() -> Catalog {
    let robot = |id: &str| model::Robot {
        id: id.into(),
        name: "Competition".into(),
        season: "2026".into(),
        team: "2713".into(),
    };
    let session = |id: &str, robot: &str, name: &str| model::Session {
        id: id.into(),
        robot: robot.into(),
        kind: "practice".into(),
        event: String::new(),
        number: String::new(),
        match_type: String::new(),
        name: name.into(),
        tags: Vec::new(),
        explicit_name: false,
    };
    let source = |id: &str, session: &str| model::Source {
        id: id.into(),
        session: session.into(),
        recording: format!("rec_{id}"),
        original: format!("C:/logs/{id}.wpilog"),
        retained: format!("originals/{id}.wpilog"),
        bytes: 123,
        observations: "5".into(),
        hash: "hash".into(),
        decoder: "decoder".into(),
        provenance: Vec::new(),
    };
    let field = |source: &str, robot: &str| model::Field {
        entry: "1".into(),
        lifecycle: "0".into(),
        id: format!("field_{source}"),
        robot: robot.into(),
        source: source.into(),
        name: "Drive \"velocity\"".into(),
        declared: "double".into(),
        column: "f_velocity".into(),
        metadata: "{\"unit\":\"m/s\"}".into(),
        raw_relation: format!("lake.raw.robot_{robot}"),
        logical_type: String::new(),
    };
    Catalog {
        robots: vec![robot("new_robot"), robot("old_robot")],
        sessions: vec![
            session("first", "new_robot", "Practice one.wpilog"),
            session("second", "new_robot", "Practice two.wpilog"),
            session("other", "old_robot", "Other.wpilog"),
        ],
        sources: vec![
            source("source_one", "first"),
            source("source_two", "second"),
            source("source_other", "other"),
        ],
        fields: vec![
            field("source_one", "new_robot"),
            field("source_two", "new_robot"),
            field("source_other", "old_robot"),
        ],
        signals: vec![],
        snapshot: "2".into(),
        names: None,
        sync: None,
    }
}
fn result() -> QueryResult {
    QueryResult {
        history_save: None,
        columns: vec![crate::core::query::Column {
            name: "value".into(),
            logical_type: "BIGINT".into(),
            encoding: "decimal-string",
        }],
        rows: vec![vec![json!("9007199254740993")]],
        complete: true,
        snapshot_id: "2".into(),
        run_id: "previous".into(),
        limit_reason: None,
    }
}
fn poll_until(app: &mut Desktop, done: impl Fn(&Desktop) -> bool) {
    // Batch imports include read-only compatibility preflights and catalog refreshes.
    // Bound a stalled worker without making correctness depend on disk/runtime startup speed.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        app.poll();
        if done(app) {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}
pub(super) fn rendered_text(mut render: impl FnMut(&mut egui::Ui)) -> String {
    let context = egui::Context::default();
    let mut output = context.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 700.0),
            )),
            ..Default::default()
        },
        |ui| render(ui),
    );
    let text = output_text(&output);
    output.textures_delta.clear();
    text
}

fn output_text(output: &egui::FullOutput) -> String {
    fn collect(shape: &egui::Shape, values: &mut String) {
        match shape {
            egui::Shape::Text(text) => {
                values.push_str(&text.galley.job.text);
                values.push('\n');
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, values);
                }
            }
            _ => {}
        }
    }
    let mut text = String::new();
    for shape in &output.shapes {
        collect(&shape.shape, &mut text);
    }
    text
}

fn frame(
    context: &egui::Context,
    events: Vec<egui::Event>,
    mut render: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    context.global_style_mut(|style| style.animation_time = 0.0);
    let mut output = context.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 560.0),
            )),
            events,
            ..Default::default()
        },
        |ui| render(ui),
    );
    output.textures_delta.clear();
    output
}

fn text_rect(output: &egui::FullOutput, text: &str) -> egui::Rect {
    fn find(shape: &egui::Shape, text: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(shape) if shape.galley.job.text == text => {
                Some(egui::Rect::from_min_size(shape.pos, shape.galley.size()))
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, text)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|shape| find(&shape.shape, text))
        .unwrap_or_else(|| panic!("Text {text:?} not rendered:\n{}", output_text(output)))
}

fn click(
    context: &egui::Context,
    position: egui::Pos2,
    mut render: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    frame(
        context,
        vec![
            egui::Event::PointerMoved(position),
            egui::Event::PointerButton {
                pos: position,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ],
        &mut render,
    );
    frame(
        context,
        vec![egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }],
        render,
    )
}

fn key_event(key: egui::Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn session_fields_keep_exact_source_bindings_and_sql_is_explicit() {
    let catalog = catalog();
    let first = catalog.matching_fields("first", false, "VELOCITY");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].source, "source_one");
    let all = catalog.matching_fields("first", true, "");
    assert_eq!(all.len(), 2);
    assert_ne!(all[0].key(), all[1].key());
    assert_eq!(all[0].metadata, r#"{"unit":"m/s"}"#);
    assert!(model::session_sql(&catalog, catalog.session("first").unwrap()).is_none());
    assert!(model::field_sql(&catalog, first[0]).is_none());
}

#[test]
fn catalog_search_changes_selection_without_changing_sql() {
    let (_directory, mut app) = app();
    app.catalog = catalog();
    app.select_session("first".into());
    app.reconcile_selection();
    assert_eq!(app.selected_session.as_deref(), Some("first"));
    app.query.sql = "SELECT 42".into();
    app.search = "Other".into();
    app.reconcile_selection();
    assert_eq!(app.selected_session.as_deref(), None);
    assert!(
        app.selection_message
            .as_ref()
            .unwrap()
            .contains("outside this search")
    );
    assert_eq!(app.query.sql, "SELECT 42");
    app.search = "nothing matches".into();
    app.reconcile_selection();
    assert!(app.selected_session.is_none());
    assert_eq!(app.query.sql, "SELECT 42");
}

#[test]
fn tree_branches_have_independent_identity_and_selection_is_explicit() {
    let (_directory, mut app) = app();
    app.catalog = catalog();
    app.query.sql = "SELECT 42".into();
    let context = egui::Context::default();
    let newer = app.catalog.robot_label("new_robot");
    let older = app.catalog.robot_label("old_robot");
    assert_ne!(newer, older);
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(!output_text(&output).contains("All robots"));
    assert!(!output_text(&output).contains("Robot / event"));
    click(&context, text_rect(&output, &newer).center(), |ui| {
        app.catalog_view(ui)
    });
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(output_text(&output).contains("Practice one"));
    assert!(!output_text(&output).contains("Other"));
    click(&context, text_rect(&output, &older).center(), |ui| {
        app.catalog_view(ui)
    });
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(output_text(&output).contains("Practice one"));
    assert!(output_text(&output).contains("Other"));
    click(
        &context,
        text_rect(&output, "Practice two").center(),
        |ui| app.catalog_view(ui),
    );
    assert_eq!(app.selected_session.as_deref(), Some("second"));
    assert!(app.pending_tree_reveal.is_none());
    assert_eq!(app.query.sql, "SELECT 42");
    let session_focus = context.memory(|memory| memory.focused()).unwrap();
    app.select_session("other".into());
    context.memory_mut(|memory| memory.request_focus(session_focus));
    frame(&context, vec![key_event(egui::Key::Enter)], |ui| {
        app.catalog_view(ui)
    });
    assert_eq!(app.selected_session.as_deref(), Some("second"));
    assert_eq!(app.query.sql, "SELECT 42");
}

#[test]
fn reveal_opens_once_and_collapse_survives_view_changes_and_refresh() {
    let (_directory, mut app) = app();
    app.catalog = catalog();
    app.query.sql = "SELECT 42".into();
    app.search = "Other".into();
    app.reveal_session("second".into());
    assert!(app.search.is_empty());
    let context = egui::Context::default();
    frame(&context, vec![], |ui| app.catalog_view(ui));
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(output_text(&output).contains("Practice two"));
    assert!(output_text(&output).contains(&app.catalog.robot_label("old_robot")));
    assert!(app.pending_tree_reveal.is_none());
    let label = app.catalog.robot_label("new_robot");
    click(&context, text_rect(&output, &label).center(), |ui| {
        app.catalog_view(ui)
    });
    for _ in 0..3 {
        let output = frame(&context, vec![], |ui| app.catalog_view(ui));
        assert_eq!(
            output_text(&output)
                .lines()
                .filter(|line| *line == "Practice two")
                .count(),
            1
        );
        assert!(output_text(&output).contains("Practice two\n")); // inspector stays open
    }
    frame(&context, vec![], |ui| app.query_view(ui));
    app.catalog_job = Some(Job::start(5, |_| Ok(catalog())));
    poll_until(&mut app, |app| app.catalog_job.is_none());
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert_eq!(
        output_text(&output)
            .lines()
            .filter(|line| *line == "Practice two")
            .count(),
        1
    );
    assert_eq!(app.selected_session.as_deref(), Some("second"));
    assert_eq!(app.query.sql, "SELECT 42");
    app.search = "two".into();
    frame(&context, vec![], |ui| app.catalog_view(ui));
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(output_text(&output).contains("Practice two"));
    assert!(!output_text(&output).contains("Practice one"));
    assert!(!output_text(&output).contains(&app.catalog.robot_label("old_robot")));
}

#[test]
fn search_matches_robot_event_and_session_and_distinguishes_empty_states() {
    let (_directory, mut app) = app();
    app.catalog = catalog();
    app.catalog.sessions[1].event = "Championship".into();
    assert_eq!(app.catalog.matching_sessions("COMPETITION").len(), 3);
    assert_eq!(
        app.catalog.matching_sessions("championship")[0].id,
        "second"
    );
    assert_eq!(app.catalog.matching_sessions("two")[0].id, "second");
    app.select_session("first".into());
    app.selected_field = Some(("source_one".into(), "field_source_one".into()));
    app.query.sql = "SELECT 42".into();
    app.search = "missing".into();
    let output = rendered_text(|ui| app.catalog_view(ui));
    assert!(output.contains("No matching sessions or robots."));
    assert!(app.selected_session.is_none());
    assert!(app.selected_field.is_none());
    assert!(!output.contains("Import a log to add a session."));
    app.search.clear();
    app.select_session("first".into());
    app.catalog.sessions.retain(|session| session.id != "first");
    app.reconcile_selection();
    assert!(
        app.selection_message
            .as_ref()
            .unwrap()
            .contains("no longer available")
    );
    assert!(app.selected_session.is_none());
    assert_eq!(app.query.sql, "SELECT 42");
    app.catalog.sessions.clear();
    let context = egui::Context::default();
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(output_text(&output).contains("Import a log to add a session."));
    let label = app.catalog.robot_label("new_robot");
    click(&context, text_rect(&output, &label).center(), |ui| {
        app.catalog_view(ui)
    });
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(output_text(&output).contains("No sessions yet."));
    app.search = "new_robo".into();
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(output_text(&output).contains(&label));
    assert!(!output_text(&output).contains("No matching"));
}

#[test]
fn flat_field_and_result_cells_support_pointer_and_keyboard_selection() {
    let (_directory, mut app) = app();
    app.catalog = catalog();
    app.select_session("first".into());
    app.query.sql = "SELECT 42".into();
    let context = egui::Context::default();
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    click(
        &context,
        text_rect(&output, "Drive \"velocity\"").center(),
        |ui| app.catalog_view(ui),
    );
    assert_eq!(
        app.selected_field,
        Some(("source_one".into(), "field_source_one".into()))
    );
    let field_focus = context.memory(|memory| memory.focused()).unwrap();
    app.selected_field = None;
    context.memory_mut(|memory| memory.request_focus(field_focus));
    frame(&context, vec![key_event(egui::Key::Enter)], |ui| {
        app.catalog_view(ui)
    });
    assert_eq!(
        app.selected_field,
        Some(("source_one".into(), "field_source_one".into()))
    );
    assert_eq!(app.query.sql, "SELECT 42");

    app.query.result = Some(result());
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(
        &context,
        text_rect(&output, "9007199254740993").center(),
        |ui| app.query_view(ui),
    );
    assert_eq!(app.query.selected_cell, Some((0, 0)));
    let cell_focus = context.memory(|memory| memory.focused()).unwrap();
    app.query.selected_cell = None;
    context.memory_mut(|memory| memory.request_focus(cell_focus));
    frame(&context, vec![key_event(egui::Key::Enter)], |ui| {
        app.query_view(ui)
    });
    assert_eq!(app.query.selected_cell, Some((0, 0)));
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    assert!(output_text(&output).contains("Copy exact value"));
    let output = click(
        &context,
        text_rect(&output, "Copy exact value").center(),
        |ui| app.query_view(ui),
    );
    assert!(output.platform_output.commands.iter().any(|command| matches!(command, egui::OutputCommand::CopyText(text) if text == "9007199254740993")));
    assert_eq!(app.query.sql, "SELECT 42");
}

#[test]
fn sql_replacement_protects_edits_but_not_generated_or_exported_sql() {
    let (_directory, mut app) = app();
    app.use_sql("SELECT 1".into());
    assert!(!app.query.dirty());
    app.query.sql = "SELECT 2".into();
    app.use_sql("SELECT 3".into());
    assert_eq!(app.query.sql, "SELECT 2");
    assert_eq!(app.pending_sql.as_deref(), Some("SELECT 3"));
    app.pending_sql = None;
    app.query.safe_sql = app.query.sql.clone(); // successful Export SQL
    app.use_sql("SELECT 4".into());
    assert_eq!(app.query.sql, "SELECT 4");
    assert!(!app.query.dirty());
    let (release, gate) = mpsc::channel();
    app.query.job = Some(Job::start(5, move |_| {
        gate.recv().unwrap();
        Ok(result())
    }));
    app.use_sql("SELECT 5".into());
    assert_eq!(app.query.sql, "SELECT 4");
    release.send(()).unwrap();
    poll_until(&mut app, |app| app.query.job.is_none());
}

#[test]
fn new_intake_defaults_newest_robot_and_pending_work_survives_hiding() {
    let (_directory, mut app) = app();
    app.catalog = catalog();
    app.select_session("other".into());
    app.set_import("one.wpilog".into());
    assert_eq!(app.intake.robot, "new_robot");
    app.intake.robot = "old_robot".into();
    app.intake.visible = false;
    app.intake.visible = true;
    assert_eq!(app.intake.robot, "old_robot");
    let (release, gate) = mpsc::channel();
    app.intake.running = true;
    app.mutation = Some(Job::start(5, move |_| {
        gate.recv().unwrap();
        Ok(Mutation::Imported(single_batch(ImportOutcome {
            status: "duplicate_skipped".into(),
            source_id: "source_other".into(),
            robot_id: "old_robot".into(),
            observations: 5,
        })))
    }));
    app.set_import("replacement.wpilog".into());
    assert_eq!(
        app.intake.request.groups[0]
            .inputs
            .first()
            .map(PathBuf::as_path),
        Some(std::path::Path::new("one.wpilog"))
    );
    release.send(()).unwrap();
    poll_until(&mut app, |app| app.mutation.is_none());
    assert!(!app.intake.running);
    assert_eq!(
        match &app.intake.history.last().unwrap().files[0].outcome {
            ImportFileOutcome::Completed { data } => &data.robot_id,
            _ => panic!("Expected completed file"),
        },
        "old_robot"
    );
}

#[test]
fn import_session_resolution_never_uses_destination_as_fallback() {
    let (_directory, mut app) = app();
    app.catalog = catalog();
    app.intake.robot = "new_robot".into();
    app.intake.history.push(single_batch(ImportOutcome {
        status: "duplicate_skipped".into(),
        source_id: "source_other".into(),
        robot_id: "old_robot".into(),
        observations: 5,
    }));
    assert_eq!(app.imported_session().as_deref(), Some("other"));
    app.catalog.sources.clear();
    assert!(app.imported_session().is_none());
}

#[test]
fn older_refresh_cannot_hide_completed_mutation() {
    let (_directory, mut app) = app();
    let (release, gate) = mpsc::channel();
    app.catalog_job = Some(Job::start(5, move |_| {
        gate.recv().unwrap();
        Ok(catalog())
    }));
    app.mutation = Some(Job::start(5, |_| {
        Ok(Mutation::Created("created_robot".into()))
    }));
    poll_until(&mut app, |app| app.mutation.is_none());
    assert!(app.reload_pending);
    release.send(()).unwrap();
    poll_until(&mut app, |app| app.catalog_job.is_none());
    assert_eq!(app.catalog.snapshot, "");
    assert_eq!(app.intake.robot, "created_robot");
}

#[test]
fn failed_and_cancelled_reruns_keep_previous_result_provenance() {
    for code in ["invalid_sql", "cancelled", "timeout"] {
        let (_directory, mut app) = app();
        app.query.result = Some(result());
        app.query.result_sql = "SELECT 1".into();
        app.query.result_time = "previous time".into();
        app.query.elapsed = Some(Duration::from_millis(2));
        app.query.executed_sql = "SELECT broken".into();
        app.query.job = Some(Job::start(5, move |_| {
            Err(Error::new(code, "test outcome"))
        }));
        poll_until(&mut app, |app| app.query.job.is_none());
        assert_eq!(app.query.result_sql, "SELECT 1");
        assert_eq!(app.query.result_time, "previous time");
        assert_eq!(app.query.result.as_ref().unwrap().run_id, "previous");
        assert_eq!(app.query.error.as_ref().unwrap().code, code);
        assert!(!app.query.reset_result_scroll);
        assert_eq!(app.view, View::Catalog);
    }
}

#[test]
fn new_result_waits_for_sql_view_before_resetting_scroll_once() {
    let (_directory, mut app) = app();
    app.query.job = Some(Job::start(5, |_| Ok(result())));
    poll_until(&mut app, |app| app.query.job.is_none());
    assert!(app.query.reset_result_scroll);
    rendered_text(|ui| app.catalog_view(ui));
    assert!(app.query.reset_result_scroll);
    rendered_text(|ui| app.query_view(ui));
    assert!(!app.query.reset_result_scroll);
    app.query.sql = "SELECT edited".into();
    rendered_text(|ui| app.query_view(ui));
    assert!(!app.query.reset_result_scroll);
}

#[test]
fn worker_panic_is_an_actionable_error() {
    let mut job = Job::<()>::start(5, |_| panic!("test"));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = job.poll() {
            assert_eq!(result.unwrap_err().code, "worker_failed");
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn states_do_not_render_failure_as_empty_success() {
    let (_directory, mut app) = app();
    app.loaded = false;
    app.catalog_error = Some(Error::new("io", "Unreadable catalog"));
    let text = rendered_text(|ui| app.catalog_view(ui));
    assert!(text.contains("Unreadable catalog"));
    assert!(!text.contains("No sessions yet"));
    app.query.error = Some(Error::new("cancelled", "Operation cancelled"));
    let text = rendered_text(|ui| app.query_view(ui));
    assert!(text.contains("Query cancelled"));
    assert!(!text.contains("0 rows"));
    app.query.error = None;
    let mut empty = result();
    empty.rows.clear();
    app.query.result = Some(empty);
    let text = rendered_text(|ui| app.query_view(ui));
    assert!(text.contains("0 rows"));
    assert!(text.contains("value"));
    assert!(text.contains("BIGINT"));
    app.query.result.as_mut().unwrap().complete = false;
    app.query.result.as_mut().unwrap().limit_reason = Some(json!({"kind":"bytes","limit":16}));
    let text = rendered_text(|ui| app.query_view(ui));
    assert!(text.contains("Partial results:"));
    assert!(text.contains("bytes"));
}

#[test]
fn query_shortcut_requires_editor_focus_and_respects_confirmation() {
    let (_directory, mut app) = app();
    let context = egui::Context::default();
    let input = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1000.0, 700.0),
        )),
        events: vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        }],
        ..Default::default()
    };
    let mut output = context.run_ui(input(), |ui| app.query_view(ui));
    output.textures_delta.clear();
    assert!(app.query.job.is_none());
    context.memory_mut(|memory| memory.request_focus(egui::Id::unique("sql_text")));
    app.pending_sql = Some("SELECT 2".into());
    let mut output = context.run_ui(input(), |ui| app.query_view(ui));
    output.textures_delta.clear();
    assert!(app.query.job.is_none());
    app.pending_sql = None;
    context.memory_mut(|memory| memory.request_focus(egui::Id::unique("sql_text")));
    let mut output = context.run_ui(input(), |ui| app.query_view(ui));
    output.textures_delta.clear();
    assert!(app.query.job.is_some());
}

#[test]
fn first_refresh_reconciles_result_snapshot_without_false_staleness() {
    let (_directory, mut app) = app();
    app.loaded = false;
    app.search = "two".into();
    app.query.result = Some(result());
    app.query.stale = true;
    app.catalog_job = Some(Job::start(5, |_| Ok(catalog())));
    poll_until(&mut app, |app| app.catalog_job.is_none());
    assert!(!app.query.stale);
    assert_eq!(app.selected_session.as_deref(), Some("second"));
    assert_eq!(app.pending_tree_reveal.as_deref(), Some("second"));
    let context = egui::Context::default();
    frame(&context, vec![], |ui| app.catalog_view(ui));
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(output_text(&output).contains("Practice two"));
    assert_eq!(app.search, "two");
}

#[test]
fn catalog_pane_width_stays_stable_across_repaints() {
    let (_directory, mut app) = app();
    app.catalog.robots.push(model::Robot {
        id: "long_robot".into(),
        name: "A competition robot with a deliberately long descriptive name".into(),
        season: "2026".into(),
        team: "2713".into(),
    });
    let mut session = catalog().sessions.remove(0);
    session.robot = "long_robot".into();
    session.name =
        "A practice session with a deliberately long descriptive name and event context.wpilog"
            .into();
    let leaf = session.title();
    app.catalog.sessions.push(session);
    app.reveal_session("first".into());
    let context = egui::Context::default();
    frame(&context, vec![], |ui| app.catalog_view(ui));
    let mut positions = vec![];
    for _ in 0..8 {
        let output = frame(&context, vec![], |ui| app.catalog_view(ui));
        let inspector_x = text_rect(&output, "Fields").left();
        let header = text_rect(&output, &app.catalog.robot_label("long_robot"));
        assert!(text_rect(&output, "Refresh").top() < 30.0);
        assert!(header.top() < 70.0);
        assert!(header.right() < inspector_x);
        assert!(text_rect(&output, &leaf).right() < inspector_x);
        positions.push(inspector_x);
    }
    let smallest = positions.iter().copied().fold(f32::INFINITY, f32::min);
    let largest = positions.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    assert!(
        largest - smallest < 1.0,
        "catalog panel grew across repaints: {positions:?}"
    );
}

fn single_batch(data: ImportOutcome) -> ImportBatchOutcome {
    ImportBatchOutcome {
        complete: true,
        files: vec![crate::core::import::ImportFileResult {
            path: "input.wpilog".into(),
            outcome: ImportFileOutcome::Completed { data },
        }],
    }
}

#[test]
fn first_robot_is_selected_for_every_import_group() {
    let (directory, mut app) = app();
    let paths = ["first.wpilog", "second.wpilog"].map(|name| {
        let path = directory.path().join(name);
        fixture::fixture(&path, false);
        path
    });
    app.add_imports(paths.to_vec());
    poll_until(&mut app, |app| app.intake.review_job.is_none());
    app.intake.creating_group = Some(1);
    app.intake.name = "First robot".into();
    app.submit_robot();
    poll_until(&mut app, |app| {
        app.mutation.is_none() && app.intake.review_job.is_none() && app.catalog_job.is_none()
    });
    assert_eq!(app.catalog.robots.len(), 1);
    assert_eq!(app.intake.request.groups.len(), 2);
    for group in &app.intake.request.groups {
        assert_eq!(group.robot_id, app.catalog.robots[0].id);
    }
}

#[test]
fn mixed_batch_review_retains_groups_and_robot_form_choices() {
    let (directory, mut app) = app();
    let c = Control::default();
    let robot = app
        .library
        .create_robot("Original", 2026, None, &c)
        .unwrap();
    app.catalog = Catalog::load(&app.library, &c).unwrap();
    let wpilog = directory.path().join("input.wpilog");
    fixture::fixture(&wpilog, false);
    let hoot = directory.path().join("loose.hoot");
    std::fs::write(
        &hoot,
        include_bytes!("../../tests/fixtures/synthetic-two-double.hoot"),
    )
    .unwrap();
    let run = directory.path().join("run");
    std::fs::create_dir(&run).unwrap();
    std::fs::copy(&hoot, run.join("rio.hoot")).unwrap();
    app.add_imports(vec![
        wpilog.clone(),
        hoot.clone(),
        run.clone(),
        directory.path().join("missing.txt"),
    ]);
    poll_until(&mut app, |app| app.intake.review_job.is_none());
    assert_eq!(app.intake.request.groups.len(), 4);
    let review = app.intake.review.as_ref().unwrap();
    assert_eq!(review.groups[0].state, ReviewState::Ready);
    assert_eq!(review.groups[1].state, ReviewState::Decision);
    assert_eq!(review.groups[2].state, ReviewState::Decision);
    assert_eq!(review.groups[3].state, ReviewState::Excluded);
    assert!(
        app.library
            .discover("sources", None, &c)
            .unwrap()
            .rows
            .is_empty()
    );
    let text = render_batch_text(&mut app);
    for label in [
        "Choose robot or session",
        "Ready",
        "Unavailable",
        "Session",
        "Add Hoot folder",
    ] {
        assert!(text.contains(label), "{label}");
    }
    app.intake.request.groups[1].destination = Some(ImportDestination::CreateSession {
        label: "Practice".into(),
    });
    app.intake.request.groups[1].allow_additional_robot_for = Some(robot);
    app.intake.creating = true;
    app.intake.creating_group = Some(1);
    app.intake.name = "New robot".into();
    app.intake.team = "invalid".into();
    app.submit_robot();
    assert!(app.intake.create_error.is_some());
    assert!(app.mutation.is_none());
    app.intake.visible = false;
    app.intake.visible = true;
    assert_eq!(app.intake.request.groups[1].inputs, vec![hoot.clone()]);
    assert_eq!(app.intake.request.groups[2].run_directory, Some(run));
    assert!(
        matches!(&app.intake.request.groups[1].destination, Some(ImportDestination::CreateSession { label }) if label == "Practice")
    );
    app.cancel_robot_form();
    assert_eq!(app.intake.request.groups.len(), 4);
    assert!(
        matches!(&app.intake.request.groups[1].destination, Some(ImportDestination::CreateSession { label }) if label == "Practice")
    );
    app.intake.creating = true;
    app.intake.creating_group = Some(1);
    app.intake.team.clear();
    app.submit_robot();
    poll_until(&mut app, |app| {
        app.mutation.is_none() && app.intake.review_job.is_none() && app.catalog_job.is_none()
    });
    assert!(!app.intake.creating);
    assert_eq!(app.intake.request.groups.len(), 4);
    assert_eq!(app.intake.request.groups[1].inputs, vec![hoot]);
    assert_eq!(app.intake.request.groups[1].robot_id, app.intake.robot);
    assert_ne!(app.intake.request.groups[0].robot_id, app.intake.robot);
    assert!(
        app.intake.request.groups[1]
            .allow_additional_robot_for
            .is_none()
    );
    assert!(
        matches!(&app.intake.request.groups[1].destination, Some(ImportDestination::CreateSession { label }) if label == "Practice")
    );
    app.intake.request.groups[1].destination = Some(ImportDestination::AttachSession {
        session_id: "old-session".into(),
    });
    app.intake.request.groups[1].allow_additional_robot_for = Some(app.intake.robot.clone());
    app.change_group_robot(1, "different-robot".into());
    assert!(app.intake.request.groups[1].destination.is_none());
    assert!(
        app.intake.request.groups[1]
            .allow_additional_robot_for
            .is_none()
    );
}

#[test]
fn background_batch_retains_each_outcome_and_retry_history() {
    let (directory, mut app) = app();
    let c = Control::default();
    app.library.create_robot("Batch", 2026, None, &c).unwrap();
    app.catalog = Catalog::load(&app.library, &c).unwrap();
    let paths: Vec<_> = (0..4)
        .map(|index| directory.path().join(format!("{index}.wpilog")))
        .collect();
    fixture::fixture(&paths[0], false);
    std::fs::write(&paths[1], b"invalid").unwrap();
    fixture::fixture(&paths[2], true);
    fixture::fixture(&paths[3], true);
    app.add_imports(paths.clone());
    poll_until(&mut app, |app| app.intake.review_job.is_none());
    let library = app.library.clone();
    let request = app.intake.request.clone();
    app.intake.running = true;
    app.mutation = Some(Job::start(30, move |control| {
        Ok(Mutation::Imported(
            library.execute_reviewed_batch_with_progress(&request, &control, |index, phase| {
                if index == 2 && phase == ImportPhase::Reading {
                    control.cancel();
                }
                control.check()
            }),
        ))
    }));
    app.intake.visible = false;
    poll_until(&mut app, |app| {
        app.mutation.is_none() && app.intake.review_job.is_none() && app.catalog_job.is_none()
    });
    app.intake.visible = true;
    let batch = &app.intake.history[0];
    assert_eq!(batch.files.len(), 4);
    assert!(matches!(
        batch.files[0].outcome,
        ImportFileOutcome::Completed { .. }
    ));
    assert!(matches!(
        batch.files[1].outcome,
        ImportFileOutcome::Failed { .. }
    ));
    assert!(
        matches!(&batch.files[2].outcome, ImportFileOutcome::Failed { error } if error.code == "cancelled")
    );
    assert!(
        matches!(&batch.files[3].outcome, ImportFileOutcome::NotAttempted { error } if error.code == "cancelled")
    );
    assert_eq!(app.catalog.sources.len(), 1);
    assert!(app.imported_session().is_some());
    assert!(render_batch_text(&mut app).contains("Import"));
    fixture::fixture(&paths[1], true);
    app.refresh_review();
    poll_until(&mut app, |app| app.intake.review_job.is_none());
    app.start_batch_import();
    poll_until(&mut app, |app| {
        app.mutation.is_none() && app.intake.review_job.is_none() && app.catalog_job.is_none()
    });
    assert_eq!(app.intake.history.len(), 2);
    assert_eq!(app.intake.history[0].files.len(), 4);
    assert!(
        matches!(&app.intake.history[1].files[0].outcome, ImportFileOutcome::Completed { data } if data.status == "duplicate_skipped")
    );
    assert_eq!(app.catalog.sources.len(), 2);
}

#[test]
fn uncertain_batch_keeps_outcomes_but_does_not_offer_retry() {
    let (_directory, mut app) = app();
    app.intake.history.push(ImportBatchOutcome {
        complete: false,
        files: vec![crate::core::import::ImportFileResult {
            path: "uncertain.wpilog".into(),
            outcome: ImportFileOutcome::Failed {
                error: Error::new("indeterminate", "Could not reconcile publication"),
            },
        }],
    });
    let text = render_batch_text(&mut app);
    assert!(text.contains("Import outcome uncertain"));
    assert!(!text.lines().any(|line| line == "Import"));
    assert!(text.contains("uncertain.wpilog"));
}

fn render_batch_text(app: &mut Desktop) -> String {
    let context = egui::Context::default();
    let mut output = context.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 6000.0),
            )),
            ..Default::default()
        },
        |ui| app.import_content(ui),
    );
    let text = output_text(&output);
    output.textures_delta.clear();
    text
}

#[test]
fn editing_and_reset_never_wait_for_cancelled_review_worker() {
    let (_directory, mut app) = app();
    let (release, wait) = mpsc::channel();
    app.intake.review_job = Some(Job::start(1800, move |_| {
        wait.recv_timeout(Duration::from_secs(15)).unwrap();
        Err(Error::new("cancelled", "test review"))
    }));
    let started = Instant::now();
    app.intake.request.groups.push(ImportGroupRequest {
        inputs: vec!["pending.wpilog".into()],
        ..Default::default()
    });
    app.schedule_review();
    assert!(started.elapsed() < Duration::from_millis(100));
    assert!(app.intake.review.is_none());
    assert!(app.intake.review_due.is_some());
    assert_eq!(app.retired_reviews.len(), 1);
    app.reset_intake();
    assert_eq!(app.retired_reviews.len(), 1);
    release.send(()).unwrap();
    poll_until(&mut app, |app| app.retired_reviews.is_empty());
}

#[test]
fn publication_worker_failure_retains_uncertainty_and_blocks_retry() {
    let (directory, mut app) = app();
    let path = directory.path().join("lost.wpilog");
    app.intake.executing_paths = vec![path.clone()];
    app.intake.running = true;
    app.mutation = Some(Job::start(30, |_| panic!("lost worker")));
    poll_until(&mut app, |app| app.mutation.is_none());
    assert_eq!(app.intake.history[0].files[0].path, path);
    assert!(matches!(&app.intake.history[0].files[0].outcome,
        ImportFileOutcome::Failed { error } if error.code == "indeterminate"));
    app.start_batch_import();
    assert!(app.mutation.is_none());
    assert!(
        !render_batch_text(&mut app)
            .lines()
            .any(|line| line == "Import")
    );
}

fn batch_frame(
    context: &egui::Context,
    app: &mut Desktop,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    context.global_style_mut(|style| style.animation_time = 0.0);
    let mut output = context.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 900.0),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| app.import_content(ui));
        },
    );
    output.textures_delta.clear();
    output
}
fn batch_click(context: &egui::Context, app: &mut Desktop, label: &str) {
    let mut output = batch_frame(context, app, vec![]);
    for _ in 0..20 {
        if output_text(&output).lines().any(|line| line == label) {
            break;
        }
        output = batch_frame(
            context,
            app,
            vec![
                egui::Event::PointerMoved(egui::pos2(600.0, 450.0)),
                egui::Event::MouseWheel {
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -350.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    let pos = if label == "Create robot" {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    Some(egui::Rect::from_min_size(text.pos, text.galley.size()).center())
                }
                _ => None,
            })
            .last()
            .unwrap()
    } else {
        text_rect(&output, label).center()
    };
    for pressed in [true, false] {
        batch_frame(
            context,
            app,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
}
fn batch_top(context: &egui::Context, app: &mut Desktop) {
    batch_frame(
        context,
        app,
        vec![
            egui::Event::PointerMoved(egui::pos2(600.0, 450.0)),
            egui::Event::MouseWheel {
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 10000.0),
                modifiers: egui::Modifiers::NONE,
            },
        ],
    );
    batch_frame(context, app, vec![]);
}

#[test]
fn rendered_mixed_batch_form_cancel_recovery_and_navigation() {
    let (directory, mut app) = app();
    let c = Control::default();
    let owner = app.library.create_robot("Owner", 2026, None, &c).unwrap();
    let wpilog = directory.path().join("practice.wpilog");
    fixture::fixture(&wpilog, false);
    let committed = app.library.import(&wpilog, &owner, &c).unwrap();
    let hoot = directory.path().join("drive.hoot");
    std::fs::write(
        &hoot,
        include_bytes!("../../tests/fixtures/synthetic-two-double.hoot"),
    )
    .unwrap();
    app.library
        .import_selection_with_progress(
            &[hoot.clone()],
            &owner,
            Default::default(),
            &crate::core::import::ImportSelection {
                destination: ImportDestination::CreateSession {
                    label: "Prior Hoot".into(),
                },
                run_directory: None,
            },
            &c,
            |_, _| Ok(()),
        )
        .unwrap();
    app.catalog = Catalog::load(&app.library, &c).unwrap();
    app.add_imports(vec![hoot.clone(), wpilog.clone()]);
    poll_until(&mut app, |app| app.intake.review_job.is_none());
    let context = egui::Context::default();
    batch_frame(&context, &mut app, vec![]);
    batch_click(&context, &mut app, "Use log metadata");
    batch_click(&context, &mut app, "Existing session");
    batch_click(&context, &mut app, "Choose session");
    let session = app
        .catalog
        .sources
        .iter()
        .find(|s| s.id == committed.source_id)
        .unwrap()
        .session
        .clone();
    let title = app.catalog.session(&session).unwrap().title();
    batch_click(&context, &mut app, &title);
    assert!(
        matches!(&app.intake.request.groups[0].destination, Some(ImportDestination::AttachSession { session_id }) if session_id == &session)
    );
    let robot_label = app.catalog.robot_label(&owner);
    batch_top(&context, &mut app);
    batch_click(&context, &mut app, &robot_label);
    batch_click(&context, &mut app, "Create robot…");
    batch_click(&context, &mut app, "Cancel");
    assert!(!app.intake.creating);
    assert_eq!(app.intake.request.groups.len(), 2);
    batch_top(&context, &mut app);
    batch_click(&context, &mut app, &robot_label);
    batch_click(&context, &mut app, "Create robot…");
    // The actual form requests focus for its name field.
    batch_frame(
        &context,
        &mut app,
        vec![egui::Event::Text("New robot".into())],
    );
    batch_click(&context, &mut app, "Create robot");
    poll_until(&mut app, |app| {
        app.mutation.is_none() && app.catalog_job.is_none() && app.intake.review_job.is_none()
    });
    assert!(!app.intake.creating);
    assert_ne!(app.intake.request.groups[0].robot_id, owner);
    assert!(app.intake.request.groups[0].destination.is_none());
    batch_top(&context, &mut app);
    batch_click(&context, &mut app, "Use log metadata");
    batch_click(&context, &mut app, "New session");
    poll_until(&mut app, |app| {
        app.intake.review_due.is_none() && app.intake.review_job.is_none()
    });
    batch_top(&context, &mut app);
    batch_click(&context, &mut app, "Import under this robot too");
    poll_until(&mut app, |app| {
        app.intake.review_due.is_none() && app.intake.review_job.is_none()
    });
    assert_eq!(
        app.intake.request.groups[0].allow_additional_robot_for,
        Some(app.intake.request.groups[0].robot_id.clone())
    );
    let bad = directory.path().join("broken.wpilog");
    std::fs::write(&bad, b"invalid log").unwrap();
    let remaining = directory.path().join("remaining.wpilog");
    fixture::fixture(&remaining, true);
    app.add_imports(vec![bad.clone(), remaining]);
    poll_until(&mut app, |app| app.intake.review_job.is_none());
    // Pause the real publication pipeline after the Hoot has committed, then
    // exercise the rendered cancellation control before the remaining WPILog.
    let library = app.library.clone();
    let request = app.intake.request.clone();
    let (paused, reached) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    app.intake.running = true;
    app.mutation = Some(Job::start(30, move |control| {
        let mut wait = Some(wait);
        Ok(Mutation::Imported(
            library.execute_reviewed_batch_with_progress(&request, &control, |index, phase| {
                if index == 3
                    && phase == ImportPhase::Reading
                    && let Some(wait) = wait.take()
                {
                    paused.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(15)).unwrap();
                }
                control.check()
            }),
        ))
    }));
    reached.recv_timeout(Duration::from_secs(30)).unwrap();
    batch_click(&context, &mut app, "Cancel import");
    assert!(app.mutation.as_ref().unwrap().cancelling());
    release.send(()).unwrap();
    poll_until(&mut app, |app| {
        app.mutation.is_none() && app.catalog_job.is_none() && app.intake.review_job.is_none()
    });
    assert!(matches!(
        app.intake.history[0].files[0].outcome,
        ImportFileOutcome::Completed { .. }
    ));
    assert!(matches!(
        &app.intake.history[0].files[2].outcome,
        ImportFileOutcome::Failed { .. }
    ));
    assert!(
        matches!(&app.intake.history[0].files[3].outcome, ImportFileOutcome::Failed { error } if error.code == "cancelled")
    );
    fixture::fixture(&bad, true);
    app.refresh_review();
    poll_until(&mut app, |app| app.intake.review_job.is_none());
    batch_click(&context, &mut app, "Import");
    poll_until(&mut app, |app| {
        app.mutation.is_none() && app.catalog_job.is_none() && app.intake.review_job.is_none()
    });
    assert_eq!(app.intake.history.len(), 2);
    assert!(
        matches!(&app.intake.history[1].files[0].outcome, ImportFileOutcome::Completed { data } if data.status == "duplicate_skipped")
    );
    batch_top(&context, &mut app);
    batch_click(&context, &mut app, "Open session");
    assert!(app.selected_session.is_some());
    assert_eq!(app.view, View::Catalog);
    assert!(!app.intake.visible);
}

#[test]
fn closing_does_not_wait_for_a_debounced_review() {
    let (_directory, mut app) = app();
    poll_until(&mut app, |app| app.catalog_job.is_none());
    app.intake.request.groups.push(ImportGroupRequest {
        inputs: vec!["pending.wpilog".into()],
        ..Default::default()
    });
    app.schedule_review();
    assert!(app.any_busy());
    app.closing = true;
    app.cancel_all();
    app.poll();
    assert!(!app.any_busy());
}

#[test]
fn rendered_cancel_review_preserves_intake_and_retires_worker() {
    let (_directory, mut app) = app();
    app.intake.request.groups.push(ImportGroupRequest {
        inputs: vec!["retained.hoot".into()],
        robot_id: "chosen-robot".into(),
        destination: Some(ImportDestination::CreateSession {
            label: "Chosen session".into(),
        }),
        ..Default::default()
    });
    let original = serde_json::to_value(&app.intake.request).unwrap();
    let (release, wait) = mpsc::channel();
    app.intake.review_job = Some(Job::start(1800, move |control| {
        wait.recv_timeout(Duration::from_secs(15)).unwrap();
        control.check()?;
        unreachable!("rendered cancel must cancel the worker control")
    }));
    let control = app.intake.review_job.as_ref().unwrap().control.clone();
    let context = egui::Context::default();
    batch_click(&context, &mut app, "Cancel check");
    assert_eq!(control.check().unwrap_err().code, "cancelled");
    assert!(app.intake.review_job.is_none());
    assert_eq!(app.retired_reviews.len(), 1);
    assert_eq!(app.intake.review_error.as_ref().unwrap().code, "cancelled");
    assert_eq!(serde_json::to_value(&app.intake.request).unwrap(), original);
    assert!(app.intake.history.is_empty());
    release.send(()).unwrap();
    poll_until(&mut app, |app| app.retired_reviews.is_empty());
}

#[test]
fn desktop_poll_freezes_reviewed_run_membership_through_refresh_and_execution() {
    let (directory, mut app) = app();
    let c = Control::default();
    app.library
        .create_robot("Run robot", 2026, None, &c)
        .unwrap();
    app.catalog = Catalog::load(&app.library, &c).unwrap();
    let run = directory.path().join("declared-run");
    std::fs::create_dir(&run).unwrap();
    let initial = run.join("initial.hoot");
    let mut bytes = include_bytes!("../../tests/fixtures/synthetic-two-double.hoot").to_vec();
    std::fs::write(&initial, &bytes).unwrap();
    app.add_imports(vec![run.clone()]);
    poll_until(&mut app, |app| app.intake.review_job.is_none());
    assert_eq!(app.intake.request.groups[0].inputs, vec![initial.clone()]);
    bytes[0] = b'B';
    let added = run.join("added-later.hoot");
    std::fs::write(&added, &bytes).unwrap();
    app.intake.request.groups[0].destination = Some(ImportDestination::CreateSession {
        label: "Reviewed run".into(),
    });
    app.refresh_review();
    poll_until(&mut app, |app| app.intake.review_job.is_none());
    assert_eq!(
        app.intake.review.as_ref().unwrap().groups[0].request.inputs,
        vec![initial.clone()]
    );
    app.start_batch_import();
    poll_until(&mut app, |app| {
        app.mutation.is_none() && app.intake.review_job.is_none() && app.catalog_job.is_none()
    });
    assert!(app.intake.history[0].complete);
    assert_eq!(app.intake.history[0].files.len(), 1);
    assert_eq!(app.intake.history[0].files[0].path, initial);
    assert_eq!(app.catalog.sources.len(), 1);
    assert!(app.intake.request.groups.is_empty());
}

#[test]
fn empty_run_membership_survives_refresh_and_robot_change() {
    let (directory, mut app) = app();
    let c = Control::default();
    let first = app.library.create_robot("First", 2026, None, &c).unwrap();
    let second = app.library.create_robot("Second", 2026, None, &c).unwrap();
    app.catalog = Catalog::load(&app.library, &c).unwrap();
    let run = directory.path().join("empty-run");
    std::fs::create_dir(&run).unwrap();
    app.intake.robot = first;
    app.add_imports(vec![run.clone()]);
    poll_until(&mut app, |a| a.intake.review_job.is_none());
    assert!(app.intake.request.groups[0].run_expanded);
    std::fs::write(
        run.join("late.hoot"),
        include_bytes!("../../tests/fixtures/synthetic-two-double.hoot"),
    )
    .unwrap();
    app.change_group_robot(0, second);
    app.intake.request.groups[0].destination = Some(ImportDestination::CreateSession {
        label: "Empty".into(),
    });
    app.refresh_review();
    poll_until(&mut app, |a| a.intake.review_job.is_none());
    assert!(app.intake.request.groups[0].inputs.is_empty());
    assert!(
        app.intake.review.as_ref().unwrap().groups[0]
            .request
            .inputs
            .is_empty()
    );
    app.start_batch_import();
    poll_until(&mut app, |a| {
        a.mutation.is_none() && a.catalog_job.is_none() && a.intake.review_job.is_none()
    });
    assert!(app.catalog.sources.is_empty());
}

#[test]
fn rendered_session_label_keeps_focus_across_review_categories() {
    let (directory, mut app) = app();
    let c = Control::default();
    let robot = app.library.create_robot("Focus", 2026, None, &c).unwrap();
    app.catalog = Catalog::load(&app.library, &c).unwrap();
    let path = directory.path().join("focus.hoot");
    std::fs::write(
        &path,
        include_bytes!("../../tests/fixtures/synthetic-two-double.hoot"),
    )
    .unwrap();
    app.add_imports(vec![path]);
    poll_until(&mut app, |a| a.intake.review_job.is_none());
    app.intake.request.groups[0].robot_id = robot;
    app.intake.request.groups[0].destination = Some(ImportDestination::CreateSession {
        label: "Focus label".into(),
    });
    let context = egui::Context::default();
    batch_click(&context, &mut app, "Focus label");
    let focus = context.memory(|m| m.focused()).unwrap();
    assert_eq!(focus, egui::Id::unique(("batch_session_label", 0usize)));
    app.refresh_review();
    poll_until(&mut app, |a| a.intake.review_job.is_none());
    assert_eq!(
        app.intake.review.as_ref().unwrap().groups[0].state,
        ReviewState::Ready
    );
    batch_frame(&context, &mut app, vec![]);
    assert_eq!(context.memory(|m| m.focused()), Some(focus));
    batch_frame(&context, &mut app, vec![egui::Event::Text("x".into())]);
    assert!(
        matches!(&app.intake.request.groups[0].destination, Some(ImportDestination::CreateSession { label }) if label.contains('x'))
    );
}

#[test]
fn worker_failure_retains_exclusions_destination_context_and_reset_guard() {
    let (_directory, mut app) = app();
    let path = PathBuf::from("repeated.hoot");
    app.intake.executing_paths = vec![path.clone(), path.clone(), path];
    app.intake.executing_context = ["first", "second", "excluded"]
        .into_iter()
        .enumerate()
        .map(|(index, robot)| {
            (
                index,
                ImportGroupRequest {
                    robot_id: robot.into(),
                    excluded: index == 2,
                    destination: Some(ImportDestination::CreateSession {
                        label: format!("Session {index}"),
                    }),
                    ..Default::default()
                },
            )
        })
        .collect();
    app.intake.running = true;
    app.mutation = Some(Job::start(30, |_| panic!("lost worker")));
    poll_until(&mut app, |a| a.mutation.is_none());
    let outcomes = &app.intake.history[0].files;
    for (index, file) in outcomes[..2].iter().enumerate() {
        let ImportFileOutcome::Failed { error } = &file.outcome else {
            panic!("expected uncertainty")
        };
        assert_eq!(error.details.as_ref().unwrap()["group_index"], index);
        assert_eq!(
            error.details.as_ref().unwrap()["requested_robot"],
            ["first", "second"][index]
        );
    }
    assert!(
        matches!(&outcomes[2].outcome, ImportFileOutcome::NotAttempted { error } if error.code == "excluded")
    );
    let context = egui::Context::default();
    batch_click(&context, &mut app, "Close");
    assert!(app.has_uncertain_import());
    assert_eq!(app.intake.history.len(), 1);
    let text = render_batch_text(&mut app);
    assert!(text.contains("first") && text.contains("second") && text.contains("Session 1"));
    batch_click(&context, &mut app, "Start after checking");
    assert!(!app.has_uncertain_import());
    assert!(app.intake.history.is_empty());
}

#[test]
fn rendered_attachment_publishes_through_desktop_job_into_selected_session() {
    let (directory, mut app) = app();
    let c = Control::default();
    let robot = app.library.create_robot("Attach", 2026, None, &c).unwrap();
    let seed = directory.path().join("seed.wpilog");
    fixture::fixture(&seed, false);
    app.library.import(&seed, &robot, &c).unwrap();
    app.catalog = Catalog::load(&app.library, &c).unwrap();
    let session = app.catalog.sessions[0].id.clone();
    let title = app.catalog.sessions[0].title();
    let path = directory.path().join("attach.hoot");
    std::fs::write(
        &path,
        include_bytes!("../../tests/fixtures/synthetic-two-double.hoot"),
    )
    .unwrap();
    app.add_imports(vec![path]);
    poll_until(&mut app, |a| a.intake.review_job.is_none());
    let context = egui::Context::default();
    batch_click(&context, &mut app, "Use log metadata");
    batch_click(&context, &mut app, "Existing session");
    batch_click(&context, &mut app, "Choose session");
    batch_click(&context, &mut app, &title);
    poll_until(&mut app, |a| {
        a.intake.review_job.is_none() && a.intake.review_due.is_none()
    });
    batch_click(&context, &mut app, "Import");
    poll_until(&mut app, |a| {
        a.mutation.is_none() && a.catalog_job.is_none() && a.intake.review_job.is_none()
    });
    assert!(app.intake.history[0].complete);
    let ImportFileOutcome::Completed { data } = &app.intake.history[0].files[0].outcome else {
        panic!("expected publication")
    };
    assert_eq!(
        app.catalog
            .sources
            .iter()
            .find(|s| s.id == data.source_id)
            .unwrap()
            .session,
        session
    );
    assert_eq!(app.intake.history_context[0][0].1.robot_id, robot);
}

fn replace_editor(context: &egui::Context, app: &mut Desktop, id: egui::Id, text: &str) {
    context.memory_mut(|memory| memory.request_focus(id));
    frame(
        context,
        vec![
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    ctrl: true,
                    command: true,
                    ..Default::default()
                },
            },
            egui::Event::Text(text.into()),
        ],
        |ui| app.catalog_view(ui),
    );
}

#[test]
fn rendered_practice_edit_validation_save_search_and_reopen() {
    let (directory, mut app) = app();
    let c = Control::default();
    let robot = app
        .library
        .create_robot("Practice robot", 2026, None, &c)
        .unwrap();
    let input = directory.path().join("practice.wpilog");
    fixture::fixture(&input, false);
    app.library.import(&input, &robot, &c).unwrap();
    app.catalog = Catalog::load(&app.library, &c).unwrap();
    let session = app.catalog.sessions[0].id.clone();
    let original_source = app.catalog.sources[0].id.clone();
    app.select_session(session.clone());
    let context = egui::Context::default();
    frame(&context, vec![], |ui| app.catalog_view(ui));
    replace_editor(
        &context,
        &mut app,
        egui::Id::unique(("practice_name", &session)),
        " ",
    );
    replace_editor(
        &context,
        &mut app,
        egui::Id::unique(("practice_tags", &session)),
        " Drive, PID, drive ",
    );
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    click(
        &context,
        text_rect(&output, "Save practice").center(),
        |ui| app.catalog_view(ui),
    );
    poll_until(&mut app, |a| a.practice_job.is_none());
    assert_eq!(app.practice_drafts[&session].name, " ");
    assert_eq!(
        app.practice_drafts[&session].error.as_ref().unwrap().code,
        "invalid_arguments"
    );
    assert!(app.intake.create_error.is_none());
    assert!(rendered_text(|ui| app.catalog_view(ui)).contains("Could not save practice"));
    replace_editor(
        &context,
        &mut app,
        egui::Id::unique(("practice_name", &session)),
        "Tuning.wpilog",
    );
    app.search = "practice.wpilog".into();
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    click(
        &context,
        text_rect(&output, "Save practice").center(),
        |ui| app.catalog_view(ui),
    );
    poll_until(&mut app, |a| {
        a.practice_job.is_none() && a.catalog_job.is_none()
    });
    assert_eq!(app.selected_session.as_ref(), Some(&session));
    assert!(app.search.is_empty());
    assert_eq!(
        app.catalog.session(&session).unwrap().title(),
        "Tuning.wpilog"
    );
    frame(&context, vec![], |ui| app.catalog_view(ui));
    replace_editor(
        &context,
        &mut app,
        egui::Id::unique("catalog_search"),
        "pid",
    );
    assert_eq!(app.catalog.matching_sessions(&app.search)[0].id, session);
    let output = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(output_text(&output).contains("Tuning.wpilog"));
    assert_eq!(app.practice_drafts[&session].tags, "drive, pid");
    let reopened = Catalog::load(&Library::open(directory.path()).unwrap(), &c).unwrap();
    assert_eq!(reopened.matching_sessions("PID")[0].id, session);
    assert_eq!(reopened.sources[0].id, original_source);
    assert_eq!(reopened.fields.len(), 5);
    assert!(!reopened.sources[0].provenance.is_empty());
    app.catalog.sessions[0].kind = "match".into();
    assert!(!rendered_text(|ui| app.catalog_view(ui)).contains("Save practice"));
}

#[test]
fn rendered_library_path_copy_measurement_and_folder_retry() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
    fn opener(_path: &std::path::Path, control: &Control) -> Result<()> {
        control.check()?;
        if ATTEMPTS.fetch_add(1, Ordering::SeqCst) == 0 {
            Err(Error::new("folder_open", "Injected opener failure"))
        } else {
            Ok(())
        }
    }
    let (_directory, mut app) = app();
    std::fs::write(app.library.root.join("other-managed-file"), [0; 31]).unwrap();
    app.library_details = true;
    app.folder_opener = opener;
    let context = egui::Context::default();
    frame(&context, vec![], |ui| app.library_window(ui.ctx()));
    let output = frame(&context, vec![], |ui| app.library_window(ui.ctx()));
    let copied = click(&context, text_rect(&output, "Copy").center(), |ui| {
        app.library_window(ui.ctx())
    });
    assert!(copied.platform_output.commands.iter().any(|command| matches!(command,egui::OutputCommand::CopyText(text) if text==&app.library.root.display().to_string())));
    let output = frame(&context, vec![], |ui| app.library_window(ui.ctx()));
    click(
        &context,
        text_rect(&output, "Measure storage").center(),
        |ui| app.library_window(ui.ctx()),
    );
    poll_until(&mut app, |a| a.storage_job.is_none());
    assert_eq!(
        app.storage_result
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .total_bytes,
        31
    );
    let output = frame(&context, vec![], |ui| app.library_window(ui.ctx()));
    click(
        &context,
        text_rect(&output, "Open library folder").center(),
        |ui| app.library_window(ui.ctx()),
    );
    poll_until(&mut app, |a| a.folder_job.is_none());
    assert!(app.folder_result.as_ref().unwrap().is_err());
    let output = frame(&context, vec![], |ui| app.library_window(ui.ctx()));
    assert!(output_text(&output).contains("Injected opener failure"));
    let copied = click(&context, text_rect(&output, "Copy").center(), |ui| {
        app.library_window(ui.ctx())
    });
    assert!(copied.platform_output.commands.iter().any(|command| matches!(command,egui::OutputCommand::CopyText(text) if text==&app.library.root.display().to_string())));
    let output = frame(&context, vec![], |ui| app.library_window(ui.ctx()));
    click(
        &context,
        text_rect(&output, "Retry opening folder").center(),
        |ui| app.library_window(ui.ctx()),
    );
    poll_until(&mut app, |a| a.folder_job.is_none());
    assert!(app.folder_result.as_ref().unwrap().is_ok());
    assert_eq!(ATTEMPTS.load(Ordering::SeqCst), 2);
}

#[test]
fn catalog_load_rejects_missing_required_tables_without_mutation() {
    let (directory, app) = app();
    let c = Control::default();
    app.library.create_robot("Robot", 2026, None, &c).unwrap();
    let conn = app.library.connect(false, &c).unwrap();
    conn.execute_batch(
        "DROP TABLE catalog.source_provenance; DROP TABLE catalog.practice_metadata",
    )
    .unwrap();
    let library = Library::open(directory.path()).unwrap();
    assert!(Catalog::load(&library, &c).is_err());
    assert_eq!(conn.query_row("SELECT count(*) FROM information_schema.tables WHERE table_catalog='lake' AND table_schema='catalog' AND table_name IN ('source_provenance','practice_metadata')", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
}

#[test]
fn overlapping_refresh_preserves_saved_practice_selection_and_draft() {
    fn ready<T: Send + 'static>(value: T) -> Job<T> {
        let (sender, receiver) = mpsc::channel();
        sender.send(Ok(value)).unwrap();
        Job {
            receiver,
            control: Control::default(),
            handle: None,
            started: Instant::now(),
        }
    }
    let (_directory, mut app) = app();
    app.catalog = catalog();
    app.select_session("first".into());
    let field = ("source_one".into(), "field_source_one".into());
    app.selected_field = Some(field.clone());
    app.search = "Practice one".into();
    app.practice_drafts.insert(
        "first".into(),
        PracticeDraft {
            dirty: true,
            name: "Renamed".into(),
            tags: "tuning".into(),
            error: None,
        },
    );
    app.practice_saving = Some("first".into());
    app.practice_job = Some(ready("first".to_owned()));
    let mut refreshed = catalog();
    refreshed.sessions[0].name = "Renamed".into();
    refreshed.sessions[0].tags = vec!["tuning".into()];
    app.catalog_job = Some(ready(refreshed.clone()));
    app.poll();
    assert!(app.search.is_empty());
    assert_eq!(app.selected_session.as_deref(), Some("first"));
    assert_eq!(app.selected_field.as_ref(), Some(&field));
    assert_eq!(app.practice_saved.as_deref(), Some("first"));
    assert!(app.practice_drafts.contains_key("first"));
    assert!(app.catalog_job.is_some());
    // Deliver the final refresh deterministically instead of the empty test library.
    app.catalog_job = Some(ready(refreshed));
    app.poll();
    assert_eq!(app.selected_session.as_deref(), Some("first"));
    assert_eq!(app.selected_field.as_ref(), Some(&field));
    assert!(app.practice_saved.is_none());
    assert!(!app.practice_drafts.contains_key("first"));
}

#[test]
fn remove_pending_row_preserves_sources_destinations_and_history() {
    let (directory, mut app) = app();
    let first = directory.path().join("first.wpilog");
    let second = directory.path().join("second.wpilog");
    fixture::fixture(&first, false);
    fixture::fixture(&second, true);
    app.intake.request.groups = vec![
        ImportGroupRequest {
            inputs: vec![first.clone()],
            robot_id: "a".into(),
            ..Default::default()
        },
        ImportGroupRequest {
            inputs: vec![second.clone()],
            robot_id: "b".into(),
            destination: Some(ImportDestination::CreateSession {
                label: "Keep".into(),
            }),
            ..Default::default()
        },
    ];
    let context = egui::Context::default();
    batch_click(&context, &mut app, "🗑");
    assert_eq!(app.intake.request.groups.len(), 1);
    assert_eq!(app.intake.request.groups[0].inputs, vec![second]);
    assert_eq!(app.intake.request.groups[0].robot_id, "b");
    assert!(
        matches!(&app.intake.request.groups[0].destination, Some(ImportDestination::CreateSession {label}) if label == "Keep")
    );
    assert!(first.exists());
    app.add_imports(vec![first]);
    assert_eq!(app.intake.request.groups.len(), 2);
}

#[derive(Debug)]
struct TestDrop(PathBuf);
impl egui::DroppedFile for TestDrop {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
    fn bytes(&self) -> std::result::Result<Vec<u8>, String> {
        panic!("UI must not read dropped bytes")
    }
}

#[test]
fn native_drop_routes_both_main_views_and_preserves_busy_work() {
    for view in [View::Catalog, View::Sql] {
        let (directory, mut app) = app();
        app.view = view;
        let path = directory.path().join("dropped.wpilog");
        fixture::fixture(&path, false);
        let context = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 560.0),
            )),
            dropped_files: vec![std::sync::Arc::new(TestDrop(path.clone()))],
            ..Default::default()
        };
        let mut output = context.run_ui(input(), |ui| app.main_ui(ui));
        output.textures_delta.clear();
        assert!(app.intake.visible);
        assert_eq!(app.intake.request.groups.len(), 1);
        assert_eq!(app.intake.request.groups[0].inputs, vec![path.clone()]);
        let (release, wait) = mpsc::channel();
        app.mutation = Some(Job::start(30, move |_| {
            wait.recv_timeout(Duration::from_secs(10)).unwrap();
            Err(Error::new("cancelled", "test"))
        }));
        let mut output = context.run_ui(input(), |ui| app.main_ui(ui));
        output.textures_delta.clear();
        assert_eq!(app.intake.request.groups.len(), 1);
        assert!(app.notice.as_ref().unwrap().contains("Wait"));
        assert!(app.mutation.is_some());
        release.send(()).unwrap();
        poll_until(&mut app, |app| app.mutation.is_none());
    }
}

#[test]
fn local_robot_form_scrolls_focused_name_into_small_import_window() {
    let (_directory, mut app) = app();
    app.intake.visible = true;
    app.intake.request.groups = (0..20)
        .map(|index| ImportGroupRequest {
            inputs: vec![PathBuf::from(format!("log-{index}.wpilog"))],
            ..Default::default()
        })
        .collect();
    app.intake.creating = true;
    app.intake.creating_group = Some(19);
    app.intake.focus_name = true;
    app.intake.name = "Visible robot name".into();
    let context = egui::Context::default();
    for _ in 0..4 {
        frame(&context, vec![], |ui| app.import_window(ui.ctx()));
    }
    assert!(context.memory(|memory| memory.focused()).is_some());
    let output = frame(&context, vec![], |ui| app.import_window(ui.ctx()));
    let name = text_rect(&output, "Visible robot name");
    assert!(name.top() >= 0.0 && name.bottom() <= 560.0, "{name:?}");
    assert!(!app.intake.focus_name);
}

#[test]
fn progress_summary_stays_visible_above_long_list_and_counts_real_outcomes() {
    let (_directory, mut app) = app();
    app.intake.visible = true;
    app.intake.request.groups = (0..20)
        .map(|index| ImportGroupRequest {
            inputs: vec![PathBuf::from(format!("log-{index}.wpilog"))],
            ..Default::default()
        })
        .collect();
    app.intake.history.push(ImportBatchOutcome {
        complete: false,
        files: vec![
            crate::core::import::ImportFileResult {
                path: "failed.wpilog".into(),
                outcome: ImportFileOutcome::Failed {
                    error: Error::new("decode", "Invalid log"),
                },
            },
            crate::core::import::ImportFileResult {
                path: "waiting.wpilog".into(),
                outcome: ImportFileOutcome::NotAttempted {
                    error: Error::new("cancelled", "Cancelled"),
                },
            },
        ],
    });
    let context = egui::Context::default();
    frame(&context, vec![], |ui| app.import_window(ui.ctx()));
    let output = frame(&context, vec![], |ui| app.import_window(ui.ctx()));
    let summary = text_rect(
        &output,
        "0 imported or already present · 1 failed · 1 not attempted",
    );
    assert!(summary.bottom() < 560.0);
}

#[test]
fn removing_last_pending_file_leaves_clean_empty_intake() {
    let (_directory, mut app) = app();
    app.intake.request.groups.push(ImportGroupRequest {
        inputs: vec!["only.wpilog".into()],
        ..Default::default()
    });
    let context = egui::Context::default();
    batch_click(&context, &mut app, "🗑");
    assert!(app.intake.request.groups.is_empty());
    assert!(app.intake.review_due.is_none());
    assert!(app.intake.review_job.is_none());
    assert!(app.intake.review_error.is_none());
    assert!(!render_batch_text(&mut app).contains("Recheck files"));
    assert!(app.intake.review_job.is_none());
    assert!(render_batch_text(&mut app).contains("Add files or drop logs here to start."));
}

#[test]
fn run_progress_is_labeled_per_file_and_uses_execution_indices() {
    use crate::core::import::review::{ImportFileReview, ImportGroupReview};
    let (_directory, mut app) = app();
    let group = ImportGroupRequest {
        inputs: vec!["first.hoot".into(), "second.hoot".into()],
        run_directory: Some("run".into()),
        ..Default::default()
    };
    app.intake.request.groups = vec![group.clone()];
    app.intake.review = Some(ImportBatchReview {
        groups: vec![ImportGroupReview {
            request: group.clone(),
            state: ReviewState::Ready,
            reasons: vec![],
            files: group
                .inputs
                .iter()
                .map(|path| ImportFileReview {
                    path: path.clone(),
                    owners: vec![],
                    duplicate: false,
                    evidence: None,
                })
                .collect(),
        }],
    });
    app.intake.running = true;
    app.intake.executing_context = vec![(0, group.clone()), (0, group.clone()), (1, group)];
    app.intake.progress = std::sync::Arc::new(std::sync::Mutex::new(vec![
        Some(ImportPhase::Completed),
        Some(ImportPhase::BeforeCommit),
        Some(ImportPhase::Failed),
    ]));
    let context = egui::Context::default();
    let output = batch_frame(&context, &mut app, vec![]);
    let first = text_rect(&output, "first.hoot");
    let done = text_rect(&output, "Imported or already present");
    let second = text_rect(&output, "second.hoot");
    let saving = text_rect(&output, "Committing");
    assert!(first.top() < done.top() && done.top() < second.top() && second.top() < saving.top());
    assert!(!output_text(&output).lines().any(|line| line == "Failed"));
}

use crate::core as interpretation_core;
#[path = "../../tests/common/interpretation_fixture.rs"]
mod interpretation_fixture;

#[test]
fn analytical_comparison_uses_discovered_fields_and_preserves_sql_and_exact_inspection() {
    let (directory, mut app) = app();
    let c = interpretation_fixture::control();
    let robot = app
        .library
        .create_robot("Interpretation", 2026, None, &c)
        .unwrap();
    let a = directory.path().join("interpretation-session-a.wpilog");
    let b = directory.path().join("interpretation-session-b.wpilog");
    interpretation_fixture::session_a(&a);
    interpretation_fixture::session_b(&b);
    let first = interpretation_fixture::import(
        &app.library,
        &a,
        &robot,
        ImportDestination::CreateSession { label: "S1".into() },
    );
    let second = interpretation_fixture::import(
        &app.library,
        &b,
        &robot,
        ImportDestination::CreateSession { label: "S2".into() },
    );
    app.catalog = Catalog::load(&app.library, &c).unwrap();
    let sources = [first, second];
    let raw_sql = interpretation_fixture::raw_comparison(&app.library, &robot, &sources);
    app.query.sql = raw_sql;
    let context = egui::Context::default();
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(&context, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |app| app.query.job.is_none());
    assert_eq!(
        app.query.result.as_ref().unwrap().rows,
        interpretation_fixture::raw_expected()
    );
    // Exact integers survive inspection; only the raw rows keep the overwritten value.
    app.query.selected_cell = Some((0, 3));
    let text = rendered_text(|ui| app.query_view(ui));
    assert!(text.contains("9007199254740993"));
    assert!(text.contains("Copy exact value"));
    let sql = interpretation_fixture::comparison(&app.library, &robot, &sources);
    app.query.sql = sql.clone();
    let context = egui::Context::default();
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(&context, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |app| app.query.job.is_none());
    assert_eq!(
        app.query.result.as_ref().unwrap().rows,
        interpretation_fixture::expected()
    );
    let session = app.catalog.sessions[0].id.clone();
    app.select_session(session.clone());
    assert_eq!(app.query.sql, sql);
    let field = app.catalog.fields[0].clone();
    assert_eq!(field.raw_relation, format!("lake.raw.robot_{robot}"));
    assert_eq!(field.logical_type, "BIGINT");
    assert!(app.catalog.sources.iter().all(|source| {
        source
            .provenance
            .iter()
            .any(|(label, value)| label == "Alignment" && value.contains("Local reference"))
    }));
    let context = egui::Context::default();
    let visible = frame(&context, vec![], |ui| app.catalog_view(ui));
    assert!(output_text(&visible).contains("Local reference"));
    app.query.selected_cell = Some((0, 4));
    let text = rendered_text(|ui| app.query_view(ui));
    assert!(text.contains("42"));
    assert!(text.contains("Copy exact value"));
    let previous = app.query.result.as_ref().unwrap().run_id.clone();
    app.query.sql = "SELECT missing FROM lake.analytical.robot_missing".into();
    let context = egui::Context::default();
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(&context, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |app| app.query.job.is_none());
    assert!(app.query.error.is_some());
    assert_eq!(app.query.result.as_ref().unwrap().run_id, previous);
    assert_eq!(
        app.query.sql,
        "SELECT missing FROM lake.analytical.robot_missing"
    );
}

fn signal_frame(
    context: &egui::Context,
    app: &mut Desktop,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    context.global_style_mut(|s| s.animation_time = 0.0);
    let mut output = context.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 1000.0),
            )),
            events,
            ..Default::default()
        },
        |ui| app.signal_editor(ui),
    );
    output.textures_delta.clear();
    output
}
fn signal_click(context: &egui::Context, app: &mut Desktop, label: &str) {
    let output = signal_frame(context, app, vec![]);
    let pos = text_rect(&output, label).center();
    signal_frame(
        context,
        app,
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ],
    );
    signal_frame(
        context,
        app,
        vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
}
fn signal_text(context: &egui::Context, app: &mut Desktop, id: &str, text: &str) {
    context.memory_mut(|m| m.request_focus(egui::Id::unique(id)));
    signal_frame(
        context,
        app,
        vec![
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    ctrl: true,
                    command: true,
                    ..Default::default()
                },
            },
            egui::Event::Text(text.into()),
        ],
    );
}
#[test]
fn rendered_shared_names_create_query_conflict_and_remove() {
    let (directory, mut app) = app();
    let c = || interpretation_fixture::control();
    let robot = app
        .library
        .create_robot("Renames", 2026, None, &c())
        .unwrap();
    let mut fields = vec![];
    let mut sources = vec![];
    for (name, value) in [("old", 9007199254740993i64), ("new", 42)] {
        let path = directory.path().join(format!("{name}.wpilog"));
        interpretation_fixture::write(
            &path,
            &[(name, "int64")],
            &[(1, 10, value.to_le_bytes().to_vec())],
        );
        let source = interpretation_fixture::import(
            &app.library,
            &path,
            &robot,
            ImportDestination::CreateSession { label: name.into() },
        );
        fields.push(interpretation_fixture::field(&app.library, &source, name)[2..].to_string());
        sources.push(source);
    }
    app.catalog = Catalog::load(&app.library, &c()).unwrap();
    let first = app
        .catalog
        .fields
        .iter()
        .find(|f| f.id == fields[0])
        .unwrap()
        .clone();
    let context = egui::Context::default();
    let output = frame(&context, vec![], |ui| app.signal_actions(ui, &first));
    click(
        &context,
        text_rect(&output, "Add shared name").center(),
        |ui| app.signal_actions(ui, &first),
    );
    signal_frame(&context, &mut app, vec![]);
    signal_text(&context, &mut app, "signal_name", "speed");
    signal_text(
        &context,
        &mut app,
        "signal_aliases",
        &(0..10)
            .map(|i| format!("alias{i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let second = app
        .catalog
        .fields
        .iter()
        .find(|f| f.id == fields[1])
        .unwrap();
    let label = format!("{} · int64 · new.wpilog · new", second.name);
    signal_click(&context, &mut app, &label);
    signal_click(&context, &mut app, "Save shared names");
    poll_until(&mut app, |a| {
        a.signal_job.is_none() && a.catalog_job.is_none()
    });
    assert!(app.signal_draft.is_none());
    assert_eq!(app.catalog.signals.len(), 1);
    let signal = app.catalog.signals[0].clone();
    assert_eq!(signal.aliases.len(), 10);
    let cols = (0..10)
        .flat_map(|i| [format!("alias{i}"), format!("alias{i}_origin_time_us")])
        .collect::<Vec<_>>()
        .join(",");
    app.query.sql = format!(
        "SELECT {cols} FROM lake.signals.renames ORDER BY CASE WHEN source_key='{}' THEN 0 ELSE 1 END",
        interpretation_fixture::source_key(&app.library, &sources[0])
    );
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(&context, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |a| a.query.job.is_none());
    let result = app.query.result.as_ref().unwrap();
    assert_eq!(result.rows.len(), 2);
    for (row, value) in ["9007199254740993", "42"].iter().enumerate() {
        for alias in 0..10 {
            assert_eq!(&result.rows[row][alias * 2], value);
            assert_eq!(result.rows[row][alias * 2 + 1], "10");
        }
    }
    let run_id = result.run_id.clone();
    let output = frame(&context, vec![], |ui| app.signal_actions(ui, &first));
    click(
        &context,
        text_rect(&output, "Edit shared names").center(),
        |ui| app.signal_actions(ui, &first),
    );
    signal_frame(&context, &mut app, vec![]);
    signal_text(&context, &mut app, "signal_name", "retained draft");
    let concurrent = crate::core::mappings::SignalInput {
        name: "other client".into(),
        aliases: signal.aliases.clone(),
        field_ids: fields.clone(),
    };
    app.library
        .update_signal(&robot, &signal.id, 1, &concurrent, &c())
        .unwrap();
    signal_click(&context, &mut app, "Save shared names");
    poll_until(&mut app, |a| a.signal_job.is_none());
    assert_eq!(app.signal_draft.as_ref().unwrap().name, "retained draft");
    assert_eq!(
        app.signal_draft
            .as_ref()
            .unwrap()
            .error
            .as_ref()
            .unwrap()
            .code,
        "stale_revision"
    );
    signal_click(&context, &mut app, "Refresh catalog");
    poll_until(&mut app, |a| a.catalog_job.is_none());
    assert_eq!(app.signal_draft.as_ref().unwrap().name, "retained draft");
    assert_eq!(app.query.result.as_ref().unwrap().run_id, run_id);
    assert!(app.query.stale);
    signal_click(&context, &mut app, "Use current revision");
    signal_click(&context, &mut app, "Save shared names");
    poll_until(&mut app, |a| {
        a.signal_job.is_none() && a.catalog_job.is_none()
    });
    let output = frame(&context, vec![], |ui| app.signal_actions(ui, &first));
    click(
        &context,
        text_rect(&output, "Edit shared names").center(),
        |ui| app.signal_actions(ui, &first),
    );
    signal_frame(&context, &mut app, vec![]);
    signal_text(&context, &mut app, "signal_name", "unsaved removal name");
    signal_click(&context, &mut app, "Remove shared names…");
    let output = signal_frame(&context, &mut app, vec![]);
    assert!(output_text(&output).contains("2 source fields on Renames"));
    assert!(output_text(&output).contains("Remove 'retained draft'"));
    signal_click(&context, &mut app, "Remove shared names");
    assert!(app.signal_job.is_none());
    signal_click(&context, &mut app, "Confirm removal of this shared signal");
    signal_click(&context, &mut app, "Remove shared names");
    poll_until(&mut app, |a| {
        a.signal_job.is_none() && a.catalog_job.is_none()
    });
    assert!(app.catalog.signals.is_empty());
    assert_eq!(app.catalog.fields.len(), 2);
    assert_eq!(
        app.library
            .query(
                &format!("SELECT count(*) FROM lake.raw.robot_{robot}"),
                Limits::default(),
                &c()
            )
            .unwrap()
            .rows[0][0],
        "2"
    );
}

#[test]
fn rendered_shared_names_can_remove_but_not_readd_conflicting_field() {
    let (_directory, mut app) = app();
    app.catalog = catalog();
    for field in &mut app.catalog.fields {
        field.column = format!("f_{}", field.id);
    }
    let moved = app.catalog.fields[0].clone();
    let retained = app.catalog.fields[1].id.clone();
    app.catalog.signals.push(crate::core::mappings::Signal {
        id: "other_signal".into(),
        robot_id: moved.robot.clone(),
        name: "Other signal".into(),
        revision: 1,
        aliases: vec![],
        field_ids: vec![moved.id.clone()],
    });
    app.signal_draft = Some(SignalDraft {
        robot: moved.robot.clone(),
        signal: Some("edited_signal".into()),
        revision: 1,
        name: "Retained draft".into(),
        fields: vec![moved.id.clone(), retained.clone()],
        ..Default::default()
    });
    let context = egui::Context::default();
    let label = format!(
        "{} \u{00b7} double \u{00b7} source_one.wpilog \u{00b7} Practice one",
        moved.name
    );
    let output = signal_frame(&context, &mut app, vec![]);
    assert!(output_text(&output).contains("Already mapped"));
    signal_click(&context, &mut app, &label);
    assert_eq!(
        app.signal_draft.as_ref().unwrap().fields,
        vec![retained.clone()]
    );
    signal_click(&context, &mut app, &label);
    assert_eq!(app.signal_draft.as_ref().unwrap().fields, vec![retained]);
    assert_eq!(app.signal_draft.as_ref().unwrap().name, "Retained draft");
}

#[path = "../../tests/common/alignment_fixture.rs"]
mod alignment_fixture;
#[test]
fn rendered_alignment_status_and_ordered_query() {
    let (directory, mut app) = app();
    let c = || interpretation_fixture::control();
    let robot = app
        .library
        .create_robot("Clocks", 2026, None, &c())
        .unwrap();
    let a = directory.path().join("alignment-desktop-reference.wpilog");
    alignment_fixture::anchors(&a, 0, 0, true);
    let reference = interpretation_fixture::import(
        &app.library,
        &a,
        &robot,
        ImportDestination::CreateSession {
            label: "Clocks".into(),
        },
    );
    let session = app.library.discover("sessions", None, &c()).unwrap().rows[0][0]
        .as_str()
        .unwrap()
        .to_owned();
    let b = directory.path().join("alignment-desktop-target.wpilog");
    alignment_fixture::anchors(&b, 100, 0, true);
    let target = interpretation_fixture::import(
        &app.library,
        &b,
        &robot,
        ImportDestination::AttachSession {
            session_id: session.clone(),
        },
    );
    let cases = alignment_fixture::adapter_cases(
        &app.library,
        directory.path(),
        &robot,
        &session,
        &reference,
        &target,
    );
    app.catalog = Catalog::load(&app.library, &c()).unwrap();
    let context = egui::Context::default();
    for case in cases {
        app.select_session(case.session);
        let visible = rendered_text(|ui| app.catalog_view(ui));
        assert!(visible.contains(case.status), "{visible}");
        app.query.sql = case.sql;
        let output = frame(&context, vec![], |ui| app.query_view(ui));
        click(&context, text_rect(&output, "Run").center(), |ui| {
            app.query_view(ui)
        });
        poll_until(&mut app, |app| app.query.job.is_none());
        assert_eq!(
            app.query.result.as_ref().unwrap().rows,
            case.rows,
            "{}",
            case.status
        );
    }
    app.select_session(session.clone());
    let revision = app
        .library
        .snapshot(&c())
        .unwrap()
        .snapshot_id
        .parse()
        .unwrap();
    app.library
        .establish_alignment(&session, Some(&target), revision, &c())
        .unwrap();
    app.catalog = Catalog::load(&app.library, &c()).unwrap();
    let source = app.catalog.sources.iter().find(|s| s.id == target).unwrap();
    assert!(
        source
            .provenance
            .iter()
            .any(|(label, value)| label == "Alignment" && value.contains("Local reference"))
    );
    assert!(rendered_text(|ui| app.catalog_view(ui)).contains("Local reference"));
}

#[test]
fn rendered_accepted_alignment_methods_and_warnings() {
    let (directory, mut app) = app();
    let c = interpretation_fixture::control;
    let robot = app
        .library
        .create_robot("Corrections", 2026, None, &c())
        .unwrap();
    let requests = alignment_fixture::candidate_requests(&app.library, directory.path(), &robot);
    for (index, request) in requests.into_iter().enumerate() {
        let report = app
            .library
            .preview_alignment_candidate(&request, &c())
            .unwrap();
        app.library
            .apply_alignment_candidate(&report.html, &report.digest, &c())
            .unwrap();
        app.catalog = Catalog::load(&app.library, &c()).unwrap();
        app.select_session(request.session);
        let visible = rendered_text(|ui| app.catalog_view(ui));
        assert!(
            visible.contains(["Manual offset", "Manual event", "Correlation"][index]),
            "{visible}"
        );
        assert!(
            visible.contains("Timing uncertainty unknown; source-local carry only"),
            "{visible}"
        );
        app.query.sql = format!(
            "SELECT a.session_time_us,g.method,g.uncertainty_us FROM lake.signals.\"{}\" a JOIN catalog.alignments g ON g.source_id='{}' WHERE a.source_key='{}' ORDER BY a.source_time_us",
            interpretation_fixture::robot_name(&app.library, &robot),
            request.source,
            interpretation_fixture::source_key(&app.library, &request.source)
        );
        let context = egui::Context::default();
        let output = frame(&context, vec![], |ui| app.query_view(ui));
        click(&context, text_rect(&output, "Run").center(), |ui| {
            app.query_view(ui)
        });
        poll_until(&mut app, |app| app.query.job.is_none());
        let method = ["manual_offset", "manual_event", "correlation"][index];
        assert_eq!(
            serde_json::json!(app.query.result.as_ref().unwrap().rows),
            serde_json::json!([
                ["10", method, null],
                ["20", method, null],
                ["30", method, null],
                ["40", method, null],
                ["50", method, null],
                ["60", method, null]
            ])
        );
    }
}
#[path = "../../tests/common/query_consistency_fixture.rs"]
mod query_consistency_fixture;

#[test]
fn rendered_query_retains_snapshot_across_combined_changes_and_cancellation() {
    use crate::core::query::test_gate::Gate;
    use query_consistency_fixture::Fixture;
    let (directory, mut app) = app();
    let c = interpretation_fixture::control;
    let robot = app
        .library
        .create_robot("Consistency", 2026, None, &c())
        .unwrap();
    let mut fixture = Fixture::new(&app.library, directory.path(), &robot);
    app.catalog = Catalog::load(&app.library, &c()).unwrap();
    app.query.sql = fixture.sql();
    let context = egui::Context::default();
    let gate = Gate::install(&app.library.root);
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(&context, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    let snapshot = gate.pinned();
    fixture.publish(&app.library);
    gate.release();
    poll_until(&mut app, |a| a.query.job.is_none());
    let old = app.query.result.as_ref().unwrap().clone();
    assert_eq!(old.rows, fixture.expected(false));
    assert_eq!(old.snapshot_id, snapshot);
    // Refresh is the existing external-publication detection path.
    let catalog_context = egui::Context::default();
    let output = frame(&catalog_context, vec![], |ui| app.catalog_view(ui));
    click(
        &catalog_context,
        text_rect(&output, "Refresh").center(),
        |ui| app.catalog_view(ui),
    );
    poll_until(&mut app, |a| a.catalog_job.is_none());
    let visible = rendered_text(|ui| app.query_view(ui));
    assert!(
        visible.contains("Catalog changed. Run again to use current data."),
        "{visible}"
    );
    assert_eq!(app.query.result.as_ref().unwrap().rows, old.rows);
    assert_eq!(app.query.result.as_ref().unwrap().run_id, old.run_id);
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(&context, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |a| a.query.job.is_none());
    let new = app.query.result.as_ref().unwrap().clone();
    assert_eq!(new.rows, fixture.expected(true));
    assert_ne!(new.snapshot_id, old.snapshot_id);
    assert_ne!(new.run_id, old.run_id);
    assert!(!app.query.stale);
    let gate = Gate::install(&app.library.root);
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(&context, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    gate.pinned();
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    assert!(output_text(&output).contains("Previous result"));
    let started = Instant::now();
    click(&context, text_rect(&output, "Cancel").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |a| a.query.job.is_none());
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(app.query.error.as_ref().unwrap().code, "cancelled");
    assert_eq!(app.query.result.as_ref().unwrap().rows, new.rows);
    assert_eq!(app.query.result.as_ref().unwrap().run_id, new.run_id);
    assert!(rendered_text(|ui| app.query_view(ui)).contains("Previous result"));
    let exclusive =
        crate::core::locking::Lock::acquire(directory.path(), "lifecycle.lock", true, &c())
            .unwrap();
    // Run and Cancel only after the worker reports actual lock contention.
    let waiting = crate::core::locking::test_wait::observe(directory.path());
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(&context, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    waiting.recv_timeout(Duration::from_secs(30)).unwrap();
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    let started = Instant::now();
    click(&context, text_rect(&output, "Cancel").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |a| a.query.job.is_none());
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(app.query.error.as_ref().unwrap().code, "cancelled");
    assert_eq!(app.query.result.as_ref().unwrap().run_id, new.run_id);
    drop(exclusive);
    let _exclusive =
        crate::core::locking::Lock::acquire(directory.path(), "lifecycle.lock", true, &c())
            .unwrap();
}

#[test]
fn rendered_history_empty_filter_paging_retry_and_safe_linked_draft() {
    use crate::core::history::{Search, Submission};
    let (_dir, mut app) = app();
    let c = Control::default();
    let ctx = egui::Context::default();
    app.query.history_visible = true;
    frame(&ctx, vec![], |ui| app.history_window(ui.ctx()));
    poll_until(&mut app, |app| !app.history.busy());
    let output = frame(&ctx, vec![], |ui| app.history_window(ui.ctx()));
    assert!(output_text(&output).contains("No history"));
    for (sql, origin) in [("SELECT 'literal_%'", "cli"), ("SELECT 2", "desktop")] {
        app.library
            .submit_query(Submission::new(sql.into(), origin, Limits::default()), &c)
            .unwrap();
    }
    app.history.filter = Search {
        limit: 1,
        ..Default::default()
    };
    app.history.search(&app.library);
    poll_until(&mut app, |app| !app.history.busy());
    let output = frame(&ctx, vec![], |ui| app.history_window(ui.ctx()));
    assert!(output_text(&output).contains("Older matches"));
    click(&ctx, text_rect(&output, "Older matches").center(), |ui| {
        app.history_window(ui.ctx())
    });
    poll_until(&mut app, |app| !app.history.busy());
    let record = app.history.page.as_ref().unwrap().records[0].clone();
    assert_eq!(record.sql, "SELECT 'literal_%'");
    app.history.inspect(&app.library, record.id.clone());
    poll_until(&mut app, |app| !app.history.busy());
    app.query.sql = "SELECT 'unexported edit'".into();
    app.query.result = Some(result());
    let previous = app.query.result.as_ref().unwrap().run_id.clone();
    let output = frame(&ctx, vec![], |ui| app.history_window(ui.ctx()));
    click(&ctx, text_rect(&output, "Open in SQL").center(), |ui| {
        app.history_window(ui.ctx())
    });
    assert_eq!(app.query.sql, "SELECT 'unexported edit'");
    assert_eq!(app.pending_history_id.as_ref(), Some(&record.id));
    frame(&ctx, vec![], |ui| app.dialogs(ui.ctx()));
    let output = frame(&ctx, vec![], |ui| app.dialogs(ui.ctx()));
    click(&ctx, text_rect(&output, "Cancel").center(), |ui| {
        app.dialogs(ui.ctx())
    });
    assert!(app.query.source_history_id.is_none());
    assert!(app.pending_history_id.is_none());
    app.use_history_sql(record.sql.clone(), Some(record.id.clone()));
    frame(&ctx, vec![], |ui| app.dialogs(ui.ctx()));
    let output = frame(&ctx, vec![], |ui| app.dialogs(ui.ctx()));
    click(&ctx, text_rect(&output, "Replace SQL").center(), |ui| {
        app.dialogs(ui.ctx())
    });
    assert_eq!(app.query.sql, record.sql);
    assert_eq!(app.query.source_history_id.as_ref(), Some(&record.id));
    assert_eq!(app.query.result.as_ref().unwrap().run_id, previous);
    assert!(app.query.job.is_none());
    app.query.history_visible = false;
    let output = frame(&ctx, vec![], |ui| app.query_view(ui));
    click(&ctx, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |app| app.query.job.is_none());
    let new = app.query.result.as_ref().unwrap();
    assert_ne!(new.run_id, record.id);
    assert_eq!(
        app.library
            .history_get(&new.run_id, &c)
            .unwrap()
            .source_history_id,
        Some(record.id.clone())
    );
    assert_eq!(
        app.library.history_get(&record.id, &c).unwrap().revision,
        record.revision
    );
    app.query.history_visible = true;
    app.history.filter.text = "no matches".into();
    app.history.filter.before = None;
    app.history.search(&app.library);
    poll_until(&mut app, |app| !app.history.busy());
    let output = frame(&ctx, vec![], |ui| app.history_window(ui.ctx()));
    assert!(output_text(&output).contains("No matches"));
    app.history.error = Some(Error::new("io", "Read failed"));
    let selection = app.history.selected.clone();
    let output = frame(&ctx, vec![], |ui| app.history_window(ui.ctx()));
    assert!(output_text(&output).contains("Could not load history"));
    click(&ctx, text_rect(&output, "Retry search").center(), |ui| {
        app.history_window(ui.ctx())
    });
    poll_until(&mut app, |app| !app.history.busy());
    assert_eq!(app.history.filter.text, "no matches");
    assert_eq!(app.history.selected, selection);
    app.history
        .inspect(&app.library, "00000000000000000000000000000000".into());
    poll_until(&mut app, |app| !app.history.busy());
    let output = frame(&ctx, vec![], |ui| app.history_window(ui.ctx()));
    assert!(output_text(&output).contains("History entry missing"));
}

#[test]
fn history_open_during_active_query_preserves_draft_link_and_result() {
    let (_dir, mut app) = app();
    app.query.sql = "SELECT 123".into();
    app.query.source_history_id = Some("original".into());
    app.query.result = Some(result());
    let (release, wait) = mpsc::channel();
    app.query.job = Some(Job::start(5, move |_| {
        wait.recv().unwrap();
        Ok(result())
    }));
    app.use_history_sql("SELECT 456".into(), Some("replacement".into()));
    assert_eq!(app.query.sql, "SELECT 123");
    assert_eq!(app.query.source_history_id.as_deref(), Some("original"));
    assert!(app.pending_sql.is_none());
    release.send(()).unwrap();
    poll_until(&mut app, |app| app.query.job.is_none());
}

#[test]
fn rendered_history_save_retry_preserves_actual_result_and_failed_start_keeps_draft() {
    use crate::core::history::{Search, faults};
    let (_dir, mut app) = app();
    let c = Control::default();
    app.library.initialize(&c).unwrap();
    let ctx = egui::Context::default();
    app.query.sql = "SELECT 77".into();
    faults::set(&app.library.root, "commit", "success");
    let output = frame(&ctx, vec![], |ui| app.query_view(ui));
    click(&ctx, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |app| app.query.job.is_none());
    assert_eq!(
        app.query.result.as_ref().unwrap().rows,
        vec![vec![serde_json::json!(77)]]
    );
    assert!(!app.query.history_save.as_ref().unwrap().saved);
    let output = frame(&ctx, vec![], |ui| app.query_view(ui));
    assert!(output_text(&output).contains("History was not saved"));
    click(
        &ctx,
        text_rect(&output, "Retry history save").center(),
        |ui| app.query_view(ui),
    );
    poll_until(&mut app, |app| !app.history.busy());
    assert!(app.query.history_save.as_ref().unwrap().saved);
    assert_eq!(
        app.library
            .history_search(
                &Search {
                    limit: 20,
                    ..Default::default()
                },
                &c
            )
            .unwrap()
            .records
            .len(),
        1
    );
    let previous = app.query.result.as_ref().unwrap().run_id.clone();
    app.query.sql = "SELECT 88".into();
    faults::set(&app.library.root, "commit", "not_run");
    let output = frame(&ctx, vec![], |ui| app.query_view(ui));
    click(&ctx, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |app| app.query.job.is_none());
    assert_eq!(app.query.error.as_ref().unwrap().code, "history_not_run");
    assert_eq!(app.query.sql, "SELECT 88");
    assert_eq!(app.query.result.as_ref().unwrap().run_id, previous);
    let output = frame(&ctx, vec![], |ui| app.query_view(ui));
    assert!(output_text(&output).contains("Previous result"));
}

#[test]
fn rendered_knowledge_empty_filters_retry_revision_and_sql_preservation() {
    use crate::core::knowledge::{SaveRequest, Scope};
    let (_dir, mut app) = app();
    let c = Control::default();
    app.library.create_robot("Fixture", 2026, None, &c).unwrap();
    app.query.sql = "SELECT 42 -- unsaved".into();
    let original_sql = app.query.sql.clone();
    let ctx = egui::Context::default();
    app.knowledge.visible = true;
    frame(&ctx, vec![], |ui| app.knowledge_window(ui.ctx()));
    poll_until(&mut app, |app| !app.knowledge.busy());
    let output = frame(&ctx, vec![], |ui| app.knowledge_window(ui.ctx()));
    assert!(output_text(&output).contains("No knowledge"));
    let mut request: SaveRequest = serde_json::from_value(serde_json::json!({
        "operation_id":"viewer-create", "id":null, "expected_revision":null,
        "note": {"title":"Retained definition", "claim":"A long retained claim ".repeat(200), "limits":"Fixture assumptions", "scope":{"kind":"global"}, "applicability_basis":"User statement", "status":"inferred", "confirmation":null,
            "evidence":[{"kind":"telemetry", "excerpt":"Exact evidence", "attribution":"Fixture", "captured_at":"2026-11-15", "limits":"Historical only", "reference":"missing-report.html", "telemetry":{
                "sql":"SELECT 9007199254740993::BIGINT, NULL", "run_id":"run", "snapshot_id":"snapshot", "robot_ids":["retained-robot"], "session_ids":["retained-session"], "source_ids":["retained-source"],
                "columns":[{"name":"large", "logical_type":"BIGINT", "encoding":"decimal-string"}, {"name":"missing", "logical_type":"BIGINT", "encoding":"decimal-string"}], "rows":[["9007199254740993",null]], "is_excerpt":true, "complete":false, "outcome":"row_limit", "limits":"One retained row"}}]}
    })).unwrap();
    let first = app.library.knowledge_save(&request, &c).unwrap();
    app.knowledge.inspect(&app.library, first.id.clone());
    poll_until(&mut app, |app| !app.knowledge.busy());
    assert_eq!(
        app.knowledge.loaded.as_ref().unwrap().selected.as_ref(),
        Some(&first)
    );
    request.operation_id = "viewer-refine".into();
    request.id = Some(first.id.clone());
    request.expected_revision = Some(1);
    request.note.claim = "Revised claim".into();
    let second = app.library.knowledge_save(&request, &c).unwrap();
    app.knowledge.search(&app.library);
    poll_until(&mut app, |app| !app.knowledge.busy());
    assert_eq!(
        app.knowledge.loaded.as_ref().unwrap().selected.as_ref(),
        Some(&second)
    );
    app.knowledge.filter.text = "no match".into();
    app.knowledge.filter.scope = Some(Scope::Season { season: 2042 });
    app.knowledge.search(&app.library);
    poll_until(&mut app, |app| !app.knowledge.busy());
    assert!(app.knowledge.selected.is_none());
    let output = frame(&ctx, vec![], |ui| app.knowledge_window(ui.ctx()));
    assert!(output_text(&output).contains("No matching knowledge"));
    assert!(output_text(&output).contains("Selected note no longer matches"));
    // A real failed read retains the successful snapshot and requested filters.
    std::fs::write(app.library.root.join("reset-in-progress"), "").unwrap();
    app.knowledge.search(&app.library);
    poll_until(&mut app, |app| !app.knowledge.busy());
    let output = frame(&ctx, vec![], |ui| app.knowledge_window(ui.ctx()));
    assert!(output_text(&output).contains("Could not load knowledge"));
    assert!(output_text(&output).contains("Last loaded"));
    std::fs::remove_file(app.library.root.join("reset-in-progress")).unwrap();
    click(&ctx, text_rect(&output, "Retry").center(), |ui| {
        app.knowledge_window(ui.ctx())
    });
    poll_until(&mut app, |app| !app.knowledge.busy());
    assert!(app.knowledge.error.is_none());
    app.knowledge.visible = false;
    frame(&ctx, vec![], |ui| app.knowledge_window(ui.ctx()));
    app.knowledge.visible = true;
    frame(&ctx, vec![], |ui| app.knowledge_window(ui.ctx()));
    assert_eq!(app.knowledge.filter.text, "no match");
    assert_eq!(
        app.knowledge.filter.scope,
        Some(Scope::Season { season: 2042 })
    );
    app.knowledge.inspect(&app.library, first.id);
    poll_until(&mut app, |app| !app.knowledge.busy());
    assert!(app.knowledge.loaded.as_ref().unwrap().selected.is_none());
    assert_eq!(app.query.sql, original_sql);
    assert!(app.query.job.is_none());
    assert!(
        app.library
            .history_search(
                &crate::core::history::Search {
                    limit: 20,
                    ..Default::default()
                },
                &c
            )
            .unwrap()
            .records
            .is_empty()
    );
}

#[test]
fn rendered_knowledge_active_query_and_first_failure_remain_independent() {
    let (_dir, mut app) = app();
    let c = Control::default();
    app.library.initialize(&c).unwrap();
    app.query.sql = "SELECT 123 -- edits".into();
    app.query.result = Some(result());
    app.query.source_history_id = Some("original".into());
    let (release, wait) = mpsc::channel();
    app.query.job = Some(Job::start(120, move |c| {
        wait.recv().unwrap();
        c.check()?;
        Ok(result())
    }));
    app.knowledge.visible = true;
    std::fs::write(app.library.root.join("reset-in-progress"), "").unwrap();
    let ctx = egui::Context::default();
    frame(&ctx, vec![], |ui| app.knowledge_window(ui.ctx()));
    poll_until(&mut app, |app| !app.knowledge.busy());
    let output = frame(&ctx, vec![], |ui| app.knowledge_window(ui.ctx()));
    assert!(output_text(&output).contains("Could not load knowledge"));
    assert!(!output_text(&output).contains("No knowledge"));
    assert!(app.knowledge.loaded.is_none());
    std::fs::remove_file(app.library.root.join("reset-in-progress")).unwrap();
    click(&ctx, text_rect(&output, "Retry").center(), |ui| {
        app.knowledge_window(ui.ctx())
    });
    poll_until(&mut app, |app| !app.knowledge.busy());
    app.knowledge.filter.text = "rapid first".into();
    app.knowledge.search(&app.library);
    app.knowledge.filter.text = "rapid final".into();
    app.knowledge.search(&app.library);
    app.knowledge.inspect(&app.library, "missing first".into());
    app.knowledge.inspect(&app.library, "missing final".into());
    poll_until(&mut app, |app| !app.knowledge.busy());
    assert!(app.knowledge.loaded.as_ref().unwrap().selected.is_none());
    assert_eq!(app.knowledge.filter.text, "rapid final");
    assert_eq!(app.query.sql, "SELECT 123 -- edits");
    assert_eq!(app.query.source_history_id.as_deref(), Some("original"));
    assert_eq!(app.query.result.as_ref().unwrap().run_id, "previous");
    assert!(app.query.job.is_some());
    app.query.job.as_ref().unwrap().cancel();
    release.send(()).unwrap();
    poll_until(&mut app, |app| app.query.job.is_none());
    assert_eq!(app.query.error.as_ref().unwrap().code, "cancelled");
    assert_eq!(app.query.result.as_ref().unwrap().run_id, "previous");
}

#[test]
fn rendered_knowledge_fresh_library_is_empty_without_initialization() {
    let (_dir, mut app) = app();
    let catalog = app.library.root.join("catalog.sqlite");
    let data = app.library.root.join("data");
    assert!(!catalog.try_exists().unwrap());
    assert!(!data.try_exists().unwrap());
    app.knowledge.visible = true;
    let ctx = egui::Context::default();
    frame(&ctx, vec![], |ui| app.knowledge_window(ui.ctx()));
    poll_until(&mut app, |app| !app.knowledge.busy());
    let output = frame(&ctx, vec![], |ui| app.knowledge_window(ui.ctx()));
    assert!(output_text(&output).contains("No knowledge"));
    assert!(app.knowledge.error.is_none());
    assert!(!app.knowledge.loaded.as_ref().unwrap().has_knowledge);
    assert!(!catalog.try_exists().unwrap());
    assert!(!data.try_exists().unwrap());

    // A reset marker must remain an error even though no catalog exists.
    let marker = app.library.root.join("reset-in-progress");
    std::fs::write(&marker, "").unwrap();
    app.knowledge.search(&app.library);
    poll_until(&mut app, |app| !app.knowledge.busy());
    assert_eq!(app.knowledge.error.as_ref().unwrap().code, "reset_failed");
    let output = frame(&ctx, vec![], |ui| app.knowledge_window(ui.ctx()));
    assert!(output_text(&output).contains("Could not load knowledge"));
    assert!(output_text(&output).contains("Last loaded"));
    std::fs::remove_file(marker).unwrap();
    click(&ctx, text_rect(&output, "Retry").center(), |ui| {
        app.knowledge_window(ui.ctx())
    });
    poll_until(&mut app, |app| !app.knowledge.busy());
    assert!(app.knowledge.error.is_none());
    assert!(!catalog.try_exists().unwrap());
    assert!(!data.try_exists().unwrap());
}

#[path = "../../tests/common/readable_consumer_fixture.rs"]
mod readable_consumer_fixture;

#[test]
fn readable_consumer_rendered_drafts_copy_and_oracle() {
    let (directory, mut app) = app();
    let names = readable_consumer_fixture::setup(&app.library, directory.path());
    readable_consumer_fixture::inspect(&names);
    app.catalog = Catalog::load(&app.library, &interpretation_fixture::control()).unwrap();
    let field = app
        .catalog
        .fields
        .iter()
        .find(|f| f.name == "old speed")
        .unwrap()
        .clone();
    let session = app
        .catalog
        .sources
        .iter()
        .find(|s| s.id == field.source)
        .unwrap()
        .session
        .clone();
    app.query.sql = "SELECT 42 -- edited".into();
    app.query.result = Some(result());
    app.select_session(session.clone());
    app.selected_field = Some(field.key());
    assert_eq!(app.query.sql, "SELECT 42 -- edited");
    let sql = model::field_sql(&app.catalog, &field).unwrap();
    assert_eq!(sql, readable_consumer_fixture::examples(&names)[0]);
    // Exercise the rendered adjacent action and real replacement modal.
    let context = egui::Context::default();
    let selected = app.catalog.session(&session).unwrap().clone();
    let output = frame(&context, vec![], |ui| app.fields(ui, &selected));
    click(&context, text_rect(&output, "Raw samples").center(), |ui| {
        app.fields(ui, &selected)
    });
    assert_eq!(app.pending_sql.as_deref(), Some(sql.as_str()));
    assert_eq!(app.query.sql, "SELECT 42 -- edited");
    frame(&context, vec![], |ui| app.dialogs(ui.ctx()));
    let output = frame(&context, vec![], |ui| app.dialogs(ui.ctx()));
    click(&context, text_rect(&output, "Cancel").center(), |ui| {
        app.dialogs(ui.ctx())
    });
    assert!(app.pending_sql.is_none());
    assert_eq!(app.query.sql, "SELECT 42 -- edited");
    assert_eq!(app.query.result.as_ref().unwrap().run_id, "previous");
    app.query.safe_sql = app.query.sql.clone();
    let output = frame(&context, vec![], |ui| app.fields(ui, &selected));
    click(&context, text_rect(&output, "Raw samples").center(), |ui| {
        app.fields(ui, &selected)
    });
    assert_eq!(app.query.sql, sql);
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    assert!(output_text(&output).contains(&sql));
    let output = click(&context, text_rect(&output, "Copy SQL").center(), |ui| {
        app.query_view(ui)
    });
    assert!(
        output
            .platform_output
            .commands
            .iter()
            .any(|command| matches!(command, egui::OutputCommand::CopyText(text) if text == &sql))
    );
    let binding = names
        .analytical
        .iter()
        .find(|b| b.signal_id.is_some())
        .unwrap();
    for (label, expected_sql, expected_values) in [
        (
            "Analytical samples",
            names.analytical_sample_sql(&field.id, binding).unwrap(),
            json!(["10", "10"]),
        ),
        (
            "Compare sessions",
            binding.comparison_example.clone(),
            json!([30.0, 10.0]),
        ),
        (
            "Query field renames",
            binding.rename_example.clone(),
            json!(["30", "30", "10", "10"]),
        ),
    ] {
        app.query.safe_sql = app.query.sql.clone();
        let output = frame(&context, vec![], |ui| app.signal_actions(ui, &field));
        click(&context, text_rect(&output, label).center(), |ui| {
            app.signal_actions(ui, &field)
        });
        assert_eq!(app.query.sql, expected_sql);
        let output = frame(&context, vec![], |ui| app.query_view(ui));
        let output = click(&context, text_rect(&output, "Copy SQL").center(), |ui| {
            app.query_view(ui)
        });
        assert!(output.platform_output.commands.iter().any(|command| matches!(command, egui::OutputCommand::CopyText(text) if text == &expected_sql)));
        let result = app
            .library
            .query(
                &expected_sql,
                Limits::default(),
                &interpretation_fixture::control(),
            )
            .unwrap();
        assert_eq!(
            json!(
                result
                    .rows
                    .iter()
                    .map(|r| r.last().unwrap())
                    .collect::<Vec<_>>()
            ),
            expected_values
        );
    }
    for (sql, expected) in readable_consumer_fixture::examples(&names)
        .iter()
        .zip(readable_consumer_fixture::expected())
    {
        let result = app
            .library
            .query(sql, Limits::default(), &interpretation_fixture::control())
            .unwrap();
        assert_eq!(json!(result.rows), expected, "{sql}");
    }
    {
        let sql = model::session_sql(&app.catalog, &selected).unwrap();
        assert!(sql.contains("session_key='old speed'"));
        assert!(!sql.contains("SELECT *"));
        let result = app
            .library
            .query(&sql, Limits::default(), &interpretation_fixture::control())
            .unwrap();
        assert_eq!(result.rows.len(), 2);
        assert!(
            result
                .rows
                .iter()
                .all(|r| r[1] == "old speed" && r[2] == "old speed")
        );
        let column = result
            .columns
            .iter()
            .position(|c| c.name == "old speed")
            .unwrap();
        assert_eq!(result.rows[0][column], "10");
        assert_eq!(result.rows[1][column], json!(null));
    }
}

#[test]
fn readable_consumer_rendered_held_query_and_fresh_catalog() {
    use crate::core::query::test_gate::Gate;
    let (directory, mut app) = app();
    let c = interpretation_fixture::control;
    let robot = app
        .library
        .create_robot("Consistency", 2026, None, &c())
        .unwrap();
    let mut fixture =
        query_consistency_fixture::Fixture::new(&app.library, directory.path(), &robot);
    app.catalog = Catalog::load(&app.library, &c()).unwrap();
    let names = app.catalog.names.as_ref().unwrap().clone();
    let sql = names
        .analytical
        .iter()
        .find(|b| b.signal_id.is_some())
        .unwrap()
        .session_example
        .clone();
    app.use_sql(sql.clone());
    let context = egui::Context::default();
    let gate = Gate::install(&app.library.root);
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(&context, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    let snapshot = gate.pinned();
    app.library
        .update_practice(&robot, &fixture.session, "New label", &[], &c())
        .unwrap();
    fixture.publish(&app.library);
    gate.release();
    poll_until(&mut app, |a| a.query.job.is_none());
    let old = app.query.result.as_ref().unwrap().clone();
    assert_eq!(old.snapshot_id, snapshot);
    assert_eq!(
        json!(
            old.rows
                .iter()
                .map(|r| r.last().unwrap())
                .collect::<Vec<_>>()
        ),
        json!(["1", "1", "3", "3"])
    );
    assert_eq!(
        serde_json::to_value(app.catalog.names.as_ref().unwrap()).unwrap(),
        serde_json::to_value(&names).unwrap()
    );
    let catalog_context = egui::Context::default();
    let output = frame(&catalog_context, vec![], |ui| app.catalog_view(ui));
    click(
        &catalog_context,
        text_rect(&output, "Refresh").center(),
        |ui| app.catalog_view(ui),
    );
    poll_until(&mut app, |a| a.catalog_job.is_none());
    assert_eq!(
        app.catalog.names.as_ref().unwrap().sessions[0].label,
        "New label"
    );
    assert_eq!(app.query.result.as_ref().unwrap().run_id, old.run_id);
    assert_eq!(app.query.sql, sql);
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(&context, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |a| a.query.job.is_none());
    let new = app.query.result.as_ref().unwrap();
    assert_ne!(new.snapshot_id, old.snapshot_id);
    // source keys order extra, reference, target; unknown alignment remains null.
    assert_eq!(
        json!(
            new.rows
                .iter()
                .map(|r| r.last().unwrap())
                .collect::<Vec<_>>()
        ),
        json!([null, "10", null, "2", null, "4"])
    );
}

#[test]
fn readable_consumer_rendered_comparison_keeps_third_selected_session() {
    let (directory, mut app) = app();
    let names = readable_consumer_fixture::setup(&app.library, directory.path());
    let c = interpretation_fixture::control;
    let robot = &names.robots[0].entity_id;
    let path = directory.path().join("last.wpilog");
    interpretation_fixture::write(
        &path,
        &[("last speed", "int64")],
        &[(1, 10, 90i64.to_le_bytes().to_vec())],
    );
    let source = interpretation_fixture::import(
        &app.library,
        &path,
        robot,
        ImportDestination::CreateSession {
            label: "Z last".into(),
        },
    );
    let last_field =
        interpretation_fixture::field(&app.library, &source, "last speed")[2..].to_owned();
    let binding = names
        .analytical
        .iter()
        .find(|b| b.signal_id.is_some())
        .unwrap();
    let mut fields = binding.field_ids.clone();
    fields.push(last_field.clone());
    app.library
        .update_signal(
            robot,
            binding.signal_id.as_ref().unwrap(),
            1,
            &crate::core::mappings::SignalInput {
                name: "speed \"quoted\"".into(),
                aliases: vec![],
                field_ids: fields,
            },
            &c(),
        )
        .unwrap();
    app.catalog = Catalog::load(&app.library, &c()).unwrap();
    let field = app
        .catalog
        .fields
        .iter()
        .find(|f| f.id == last_field)
        .unwrap()
        .clone();
    let selected_session = app
        .catalog
        .sources
        .iter()
        .find(|s| s.id == source)
        .unwrap()
        .session
        .clone();
    app.select_session(selected_session);
    app.selected_field = Some(field.key());
    let context = egui::Context::default();
    let output = frame(&context, vec![], |ui| app.signal_actions(ui, &field));
    click(
        &context,
        text_rect(&output, "Compare sessions").center(),
        |ui| app.signal_actions(ui, &field),
    );
    assert_eq!(
        app.query.sql,
        "SELECT robot_key, session_key, avg(\"speed \"\"quoted\"\"\") AS epoch_aggregate FROM signals.\"Readable robot\" WHERE session_key IN ('Z last','new speed') GROUP BY robot_key, session_key ORDER BY session_key LIMIT 1000"
    );
    let output = frame(&context, vec![], |ui| app.query_view(ui));
    click(&context, text_rect(&output, "Run").center(), |ui| {
        app.query_view(ui)
    });
    poll_until(&mut app, |a| a.query.job.is_none());
    assert_eq!(
        json!(app.query.result.as_ref().unwrap().rows),
        json!([
            ["Readable robot", "Z last", 90.0],
            ["Readable robot", "new speed", 30.0]
        ])
    );
}

#[cfg(feature = "server")]
#[test]
fn library_details_links_this_library_to_a_shared_library_after_confirming() {
    let (directory, mut app) = app();
    let c = Control::default;
    app.library
        .create_robot("Test", 2026, Some(2713), &c())
        .unwrap();
    let shared = Library::open(directory.path().join("shared")).unwrap();
    shared.initialize(&c()).unwrap();
    let token = shared.create_token("Test analyst", None).unwrap().secret;
    let server = crate::server::start(crate::server::ServerOptions::new(
        shared.root.clone(),
        "127.0.0.1:0".parse().unwrap(),
        directory.path().join("server-work"),
    ))
    .unwrap();
    let address = format!("http://{}", server.address);
    app.catalog = Catalog::load(&app.library, &c()).unwrap();
    app.sync.link.save_token = |_, _| Ok(());
    app.library_details = true;
    let context = egui::Context::default();
    let window = |app: &mut Desktop| {
        frame(&context, vec![], |ui| app.library_window(ui.ctx()));
        frame(&context, vec![], |ui| app.library_window(ui.ctx()))
    };
    let text = output_text(&window(&mut app));
    assert!(text.contains("Shared library"), "{text}");
    assert!(text.contains("Link library…"));

    app.sync.link.address = address.clone();
    app.sync.link.token = token;
    let output = window(&mut app);
    click(
        &context,
        text_rect(&output, "Link library…").center(),
        |ui| app.library_window(ui.ctx()),
    );
    let output = window(&mut app);
    let text = output_text(&output);
    for expected in [
        format!("This library becomes a copy of {address}. You can't undo this."),
        "Send this library's logs and edits".into(),
        "Matching robots share logs. Identical files are stored once.".into(),
        "Delete this library's logs, edits and query history, then copy the shared library".into(),
    ] {
        assert!(text.contains(&expected), "{expected} missing from {text}");
    }
    click(
        &context,
        text_rect(
            &output,
            "Delete this library's logs, edits and query history, then copy the shared library",
        )
        .center(),
        |ui| app.library_window(ui.ctx()),
    );
    assert!(output_text(&window(&mut app)).contains("Delete and link"));
    let output = window(&mut app);
    click(
        &context,
        text_rect(&output, "Send this library's logs and edits").center(),
        |ui| app.library_window(ui.ctx()),
    );
    assert!(!app.sync.link.delete_local);
    let output = window(&mut app);
    click(&context, text_rect(&output, "Link").center(), |ui| {
        app.library_window(ui.ctx())
    });
    poll_until(&mut app, |a| !a.sync.busy() && a.catalog_job.is_none());
    let text = output_text(&window(&mut app));
    assert!(
        text.contains(&format!(
            "Copy of {address}. Use Sync to send and receive changes."
        )),
        "{text}"
    );
    assert!(
        text.contains("Linked. Sent 1 edit · received 0 logs"),
        "{text}"
    );
    assert!(rendered_text(|ui| app.toolbar(ui)).contains("Sync"));
    assert_eq!(shared.sync_status(&c()).unwrap().edits, 1);
    server.stop().unwrap();
}

#[test]
fn a_copy_shows_waiting_edits_problems_and_sign_in_beside_sync() {
    use crate::core::sync::{OperationStatus, SyncProblem, SyncStatus};
    let (_directory, mut app) = app();
    assert!(!rendered_text(|ui| app.toolbar(ui)).contains("Sync"));
    let status = SyncStatus {
        library_id: "shared".into(),
        copy: true,
        remote: Some("https://scope.test".into()),
        cursor: Some(7),
        edits: 5,
        pending: 2,
        conflicts: 1,
        rejected: 0,
    };
    app.catalog.sync = Some(model::SyncSummary {
        status: status.clone(),
        problems: vec![],
    });
    assert!(rendered_text(|ui| app.toolbar(ui)).contains("Sync · 2 waiting"));
    app.catalog.sync = Some(model::SyncSummary {
        status,
        problems: vec![SyncProblem {
            operation_id: "op".into(),
            edit: "Save signal pace".into(),
            status: OperationStatus::Conflict,
            error: Some(Error::new("stale_revision", "The signal changed first")),
        }],
    });
    assert!(rendered_text(|ui| app.toolbar(ui)).contains("Sync · 1 to review"));

    app.sync.visible = true;
    let context = egui::Context::default();
    let window = |app: &mut Desktop| {
        frame(&context, vec![], |ui| app.sync_window(ui.ctx()));
        output_text(&frame(&context, vec![], |ui| app.sync_window(ui.ctx())))
    };
    let text = window(&mut app);
    for expected in [
        "Shared library: https://scope.test",
        "2 edits waiting to send.",
        "Sync now",
        "Conflict:",
        "Save signal pace",
        "The signal changed first",
        "Dismiss",
    ] {
        assert!(text.contains(expected), "{expected} missing from {text}");
    }
    assert!(!text.contains("Token"));

    app.sync.result = Some(Err(Error::new("signed_out", "Sign in first")));
    let text = window(&mut app);
    assert!(text.contains("Sign in to sync with the shared library."));
    assert!(text.contains("Paste a token from https://scope.test/tokens."));
}
