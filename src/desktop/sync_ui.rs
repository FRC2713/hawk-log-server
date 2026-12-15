//! Sync for a copy of a shared library: the toolbar button, progress and the edits
//! the shared library didn't apply.
use super::*;
use crate::core::sync::OperationStatus;
use crate::remote::{Remote, SyncOutcome, SyncPhase};
use std::sync::{Arc, Mutex};

/// A sync may download a season of logs.
const SYNC_SECONDS: u64 = 4 * 60 * 60;

#[derive(Default)]
pub(super) struct SyncPanel {
    pub(super) visible: bool,
    phase: Arc<Mutex<Option<SyncPhase>>>,
    job: Option<Job<SyncOutcome>>,
    pub(super) result: Option<Result<SyncOutcome>>,
    token: String,
    sign_in: Option<Job<()>>,
    sign_in_error: Option<Error>,
    dismiss: Option<Job<()>>,
    dismiss_error: Option<Error>,
    pub(super) link: LinkForm,
}

/// Linking a standalone library to a shared library, from Library details.
pub(super) struct LinkForm {
    pub(super) address: String,
    pub(super) token: String,
    /// The confirmation is showing.
    pub(super) confirming: bool,
    pub(super) delete_local: bool,
    /// The running sync job is a link.
    running: bool,
    pub(super) result: Option<Result<SyncOutcome>>,
    /// Saves a pasted token; tests replace it to stay out of the keychain.
    pub(super) save_token: fn(&str, &str) -> Result<()>,
}
impl Default for LinkForm {
    fn default() -> Self {
        Self {
            address: String::new(),
            token: String::new(),
            confirming: false,
            delete_local: false,
            running: false,
            result: None,
            save_token: crate::remote::save_token,
        }
    }
}

impl SyncPanel {
    pub(super) fn busy(&self) -> bool {
        self.job.is_some() || self.sign_in.is_some() || self.dismiss.is_some()
    }
    pub(super) fn running(&self) -> bool {
        self.job.is_some()
    }
    pub(super) fn cancel(&self) {
        for job in [&self.sign_in, &self.dismiss].into_iter().flatten() {
            job.cancel();
        }
        if let Some(job) = &self.job {
            job.cancel();
        }
    }
    /// Collect finished work. Returns true when the catalog needs reloading.
    /// A successful sign-in goes straight on to the sync it was needed for.
    pub(super) fn poll(&mut self, library: &Library) -> bool {
        let mut reload = false;
        if let Some(result) = self.job.as_mut().and_then(Job::poll) {
            self.job = None;
            *self.phase.lock().unwrap() = None;
            if std::mem::take(&mut self.link.running) {
                if result.is_ok() {
                    self.link.token.clear();
                    self.link.confirming = false;
                }
                self.link.result = Some(result);
            } else {
                self.result = Some(result);
            }
            reload = true;
        }
        if let Some(result) = self.sign_in.as_mut().and_then(Job::poll) {
            self.sign_in = None;
            match result {
                Ok(()) => {
                    self.token.clear();
                    self.sign_in_error = None;
                    self.start(library);
                }
                Err(error) => self.sign_in_error = Some(error),
            }
        }
        if let Some(result) = self.dismiss.as_mut().and_then(Job::poll) {
            self.dismiss = None;
            self.dismiss_error = result.err();
            reload = true;
        }
        reload
    }
    fn start(&mut self, library: &Library) {
        self.result = None;
        let library = library.clone();
        let phase = self.phase.clone();
        self.job = Some(Job::start(SYNC_SECONDS, move |control| {
            Remote::for_copy(&library, &control)?
                .with_progress(move |step| *phase.lock().unwrap() = Some(step))
                .sync(&library, &control)
        }));
    }
    /// Check the address and token, save the token, then link and sync.
    fn start_link(&mut self, library: &Library) {
        self.result = None;
        self.link.result = None;
        self.link.running = true;
        let library = library.clone();
        let phase = self.phase.clone();
        let address = self.link.address.trim().to_owned();
        let token = self.link.token.trim().to_owned();
        let send = !self.link.delete_local;
        let save_token = self.link.save_token;
        self.job = Some(Job::start(SYNC_SECONDS, move |control| {
            let remote = if token.is_empty() {
                Remote::signed_in(&address)?
            } else {
                let remote = Remote::new(&address, &token)?;
                remote.status()?;
                save_token(&address, &token)?;
                remote
            };
            remote
                .with_progress(move |step| *phase.lock().unwrap() = Some(step))
                .link(&library, send, &control)
        }));
    }
    /// What the sync is doing now, with actual counts.
    fn phase_label(&self) -> String {
        match *self.phase.lock().unwrap() {
            Some(SyncPhase::Sending { done, total }) => {
                format!("Sending {} of {total} edits", done + 1)
            }
            Some(SyncPhase::Downloading { done, total }) => {
                format!("Downloading {} of {total} files", done + 1)
            }
            Some(SyncPhase::Applying) => "Applying changes".into(),
            None => "Connecting".into(),
        }
    }
    fn needs_sign_in(&self) -> bool {
        matches!(&self.result, Some(Err(error)) if matches!(error.code.as_str(), "signed_out" | "unauthorized"))
    }
}

fn outcome_label(outcome: &SyncOutcome) -> String {
    let push = &outcome.push;
    let mut parts = vec![format!(
        "Sent {} {}",
        push.applied,
        if push.applied == 1 { "edit" } else { "edits" }
    )];
    if push.conflicts > 0 {
        parts.push(format!("{} conflicts", push.conflicts));
    }
    if push.rejected > 0 {
        parts.push(format!("{} refused", push.rejected));
    }
    parts.push(format!(
        "received {} {}",
        outcome.pull.sources,
        if outcome.pull.sources == 1 {
            "log"
        } else {
            "logs"
        }
    ));
    parts.join(" · ")
}

impl Desktop {
    /// Toolbar button for a copy; nothing for a library that isn't one.
    pub(super) fn sync_button(&mut self, ui: &mut egui::Ui) {
        let Some(summary) = &self.catalog.sync else {
            return;
        };
        let label = if self.sync.running() {
            format!("{}…", self.sync.phase_label())
        } else if !summary.problems.is_empty() {
            format!("Sync · {} to review", summary.problems.len())
        } else if summary.status.pending > 0 {
            format!("Sync · {} waiting", summary.status.pending)
        } else {
            "Sync".into()
        };
        if ui.button(label).clicked() {
            self.sync.visible = true;
        }
    }

    pub(super) fn sync_window(&mut self, ctx: &egui::Context) {
        let Some(summary) = self.catalog.sync.clone() else {
            return;
        };
        let mut visible = self.sync.visible;
        let mut start = false;
        egui::Window::new("Sync")
            .open(&mut visible)
            .default_width(460.0)
            .show(ctx, |ui| {
                if let Some(remote) = &summary.status.remote {
                    ui.label(format!("Shared library: {remote}"));
                }
                ui.label(match summary.status.pending {
                    0 => "All edits sent.".to_owned(),
                    1 => "1 edit waiting to send.".to_owned(),
                    n => format!("{n} edits waiting to send."),
                });
                if let Some(job) = &self.sync.job {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(if job.cancelling() {
                            "Cancelling…".to_owned()
                        } else {
                            self.sync.phase_label()
                        });
                        if ui
                            .add_enabled(!job.cancelling(), egui::Button::new("Cancel"))
                            .clicked()
                        {
                            job.cancel();
                        }
                    });
                } else {
                    let importing = self.mutation.is_some();
                    if ui
                        .add_enabled(!importing && !self.closing, egui::Button::new("Sync now"))
                        .clicked()
                    {
                        start = true;
                    }
                    if importing {
                        ui.weak("Sync after the current import finishes.");
                    }
                }
                match &self.sync.result {
                    Some(Ok(outcome)) => {
                        ui.label(outcome_label(outcome));
                    }
                    Some(Err(error)) if error.code == "signed_out" => {
                        ui.label("Sign in to sync with the shared library.");
                    }
                    Some(Err(error)) if error.code == "unauthorized" => {
                        ui.label("The shared library didn't accept your token. Sign in again.");
                    }
                    Some(Err(error)) => error_message(ui, "Sync didn't finish", error),
                    None => {}
                }
                if self.sync.needs_sign_in()
                    && let Some(remote) = &summary.status.remote
                {
                    self.sign_in_form(ui, remote);
                }
                self.problem_list(ui, &summary.problems);
                egui::CollapsingHeader::new("Details").show(ui, |ui| {
                    copy_value(ui, "Library ID", &summary.status.library_id);
                    if let Some(cursor) = summary.status.cursor {
                        copy_value(ui, "Last pulled snapshot", &cursor.to_string());
                    }
                });
            });
        self.sync.visible = visible;
        if start {
            self.sync.start(&self.library);
        }
    }

    /// The "Shared library" section of Library details: where this copy syncs, or a
    /// form to link this library to a shared library.
    pub(super) fn shared_library_section(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.strong("Shared library");
        let linking = self.sync.link.running && self.sync.job.is_some();
        if let Some(summary) = &self.catalog.sync
            && !linking
        {
            if let Some(remote) = &summary.status.remote {
                ui.label(format!(
                    "Copy of {remote}. Use Sync to send and receive changes."
                ));
            }
            match &self.sync.link.result {
                Some(Ok(outcome)) => {
                    ui.label(format!("Linked. {}", outcome_label(outcome)));
                }
                Some(Err(error)) => {
                    error_message(ui, "Linking didn't finish", error);
                    ui.label("Use Sync to finish sending and receiving.");
                }
                None => {}
            }
            return;
        }
        let busy = self.sync.job.is_some();
        let form = &mut self.sync.link;
        ui.add_enabled_ui(!busy && !form.confirming, |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut form.address)
                    .hint_text("https://scope.example.org")
                    .desired_width(320.0),
            );
            ui.add(
                egui::TextEdit::singleline(&mut form.token)
                    .password(true)
                    .hint_text("Token")
                    .desired_width(320.0),
            );
        });
        let importing = self.mutation.is_some();
        if !form.confirming && !busy {
            let ready = !form.address.trim().is_empty() && !importing && !self.closing;
            if ui
                .add_enabled(ready, egui::Button::new("Link library…"))
                .clicked()
            {
                form.confirming = true;
            }
            if importing {
                ui.weak("Link after the current import finishes.");
            }
        }
        let mut start = false;
        if form.confirming && !busy {
            ui.label(format!(
                "This library becomes a copy of {}. You can't undo this.",
                form.address.trim()
            ));
            ui.radio_value(
                &mut form.delete_local,
                false,
                "Send this library's logs and edits",
            );
            ui.indent("send", |ui| {
                ui.weak("Matching robots share logs. Identical files are stored once.")
            });
            ui.radio_value(
                &mut form.delete_local,
                true,
                "Delete this library's logs, edits and query history, then copy the shared library",
            );
            ui.horizontal(|ui| {
                let label = if form.delete_local {
                    "Delete and link"
                } else {
                    "Link"
                };
                if ui
                    .add_enabled(!importing && !self.closing, egui::Button::new(label))
                    .clicked()
                {
                    start = true;
                }
                if ui.button("Cancel").clicked() {
                    form.confirming = false;
                }
            });
        }
        if linking && let Some(job) = &self.sync.job {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(if job.cancelling() {
                    "Cancelling…".to_owned()
                } else {
                    self.sync.phase_label()
                });
                if ui
                    .add_enabled(!job.cancelling(), egui::Button::new("Cancel"))
                    .clicked()
                {
                    job.cancel();
                }
            });
        }
        match &self.sync.link.result {
            Some(Err(error)) if matches!(error.code.as_str(), "signed_out" | "unauthorized") => {
                ui.label(format!(
                    "The shared library needs a token. Paste one from {}/tokens.",
                    self.sync.link.address.trim().trim_end_matches('/')
                ));
            }
            Some(Err(error)) => error_message(ui, "Couldn't link the library", error),
            _ => {}
        }
        if start {
            self.sync.start_link(&self.library);
        }
    }

    fn sign_in_form(&mut self, ui: &mut egui::Ui, remote: &str) {
        ui.label(format!("Paste a token from {remote}/tokens."));
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.sync.token)
                    .password(true)
                    .hint_text("Token"),
            );
            let ready = !self.sync.token.trim().is_empty() && self.sync.sign_in.is_none();
            if ui
                .add_enabled(ready, egui::Button::new("Sign in"))
                .clicked()
            {
                let remote = remote.to_owned();
                let token = self.sync.token.trim().to_owned();
                self.sync.sign_in = Some(Job::start(60, move |_| {
                    Remote::new(&remote, &token)?.status()?;
                    crate::remote::save_token(&remote, &token)
                }));
            }
            if self.sync.sign_in.is_some() {
                ui.spinner();
            }
        });
        if let Some(error) = &self.sync.sign_in_error {
            error_message(ui, "Couldn't sign in", error);
        }
    }

    fn problem_list(&mut self, ui: &mut egui::Ui, problems: &[crate::core::sync::SyncProblem]) {
        if problems.is_empty() {
            return;
        }
        ui.separator();
        ui.strong("Edits the shared library didn't apply");
        if problems
            .iter()
            .any(|p| p.status == OperationStatus::Conflict)
        {
            ui.weak("For a conflict, the shared library changed first, so its version is shown here. Make the edit again if it's still needed.");
        }
        for problem in problems {
            ui.horizontal_wrapped(|ui| {
                ui.label(match problem.status {
                    OperationStatus::Conflict => "Conflict:",
                    _ => "Refused:",
                });
                ui.label(&problem.edit);
                if ui
                    .add_enabled(self.sync.dismiss.is_none(), egui::Button::new("Dismiss"))
                    .clicked()
                {
                    let library = self.library.clone();
                    let id = problem.operation_id.clone();
                    self.sync.dismiss = Some(Job::start(30, move |control| {
                        library.dismiss_problem(&id, &control)
                    }));
                }
            });
            if let Some(error) = &problem.error {
                ui.add(egui::Label::new(RichText::new(&error.message).weak()).wrap());
            }
        }
        if let Some(error) = &self.sync.dismiss_error {
            error_message(ui, "Couldn't dismiss the edit", error);
        }
    }
}
