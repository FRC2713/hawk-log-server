use super::*;
impl Desktop {
    pub(super) fn signal_actions(&mut self, ui: &mut egui::Ui, field: &model::Field) {
        let signal = self
            .catalog
            .signals
            .iter()
            .find(|s| {
                s.field_ids
                    .iter()
                    .any(|id| Some(id.as_str()) == field.column.strip_prefix("f_"))
            })
            .cloned();
        let examples = self
            .catalog
            .names
            .as_ref()
            .map(|names| {
                names
                    .analytical
                    .iter()
                    .filter(|b| {
                        b.field_ids.contains(&field.id)
                            && b.signal_id.as_deref() == signal.as_ref().map(|s| s.id.as_str())
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for binding in examples {
            let Some(samples) = self
                .catalog
                .names
                .as_ref()
                .and_then(|n| n.analytical_sample_sql(&field.id, &binding))
            else {
                continue;
            };
            let Some(comparison) = self
                .catalog
                .names
                .as_ref()
                .and_then(|n| n.comparison_for_field(&field.id, &binding))
            else {
                continue;
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(&binding.column);
                for (label, sql) in [
                    ("Analytical samples", &samples),
                    ("Compare sessions", &comparison),
                    ("Query field renames", &binding.rename_example),
                ] {
                    let response =
                        ui.add_enabled(self.query.job.is_none(), egui::Button::new(label));
                    if response.clicked() {
                        self.dialog_return_focus = Some(response.id);
                        self.use_sql(sql.clone());
                    }
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            if let Some(signal) = &signal {
                ui.label(format!(
                    "Shared names: {}",
                    std::iter::once(signal.name.as_str())
                        .chain(signal.aliases.iter().map(String::as_str))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if ui
                .add_enabled(
                    self.signal_draft.is_none(),
                    egui::Button::new(if signal.is_some() {
                        "Edit shared names"
                    } else {
                        "Add shared name"
                    }),
                )
                .clicked()
            {
                self.signal_draft = Some(if let Some(signal) = signal {
                    SignalDraft {
                        robot: signal.robot_id,
                        signal: Some(signal.id),
                        revision: signal.revision,
                        name: signal.name,
                        aliases: signal.aliases.join("\n"),
                        fields: signal.field_ids,
                        ..Default::default()
                    }
                } else {
                    SignalDraft {
                        robot: field.robot.clone(),
                        name: field.name.clone(),
                        fields: vec![field.column.trim_start_matches("f_").to_owned()],
                        ..Default::default()
                    }
                });
            }
        });
    }
    pub(super) fn signal_window(&mut self, ctx: &egui::Context) {
        if self.signal_draft.is_none() {
            return;
        }
        egui::Window::new("Shared names")
            .id(egui::Id::unique("shared_names"))
            .default_width(600.0)
            .resizable(true)
            .vscroll(true)
            .show(ctx, |ui| self.signal_editor(ui));
    }
    pub(super) fn signal_editor(&mut self, ui: &mut egui::Ui) {
        let Some(draft) = &mut self.signal_draft else {
            return;
        };
        let busy = self.signal_job.is_some();
        let mut save = false;
        let mut remove = false;
        let mut close = false;
        let mut refresh = false;
        ui.label(format!("Robot: {}", self.catalog.robot_label(&draft.robot)));
        ui.add_enabled_ui(!busy, |ui| {
            ui.label("Signal name");
            ui.add(egui::TextEdit::singleline(&mut draft.name).id(egui::Id::unique("signal_name")));
            ui.label("Other names (one per line)");
            ui.add(
                egui::TextEdit::multiline(&mut draft.aliases)
                    .desired_rows(3)
                    .id(egui::Id::unique("signal_aliases")),
            );
            ui.label("Source fields");
            egui::ScrollArea::vertical()
                .id_salt("signal_fields")
                .max_height(220.0)
                .show(ui, |ui| {
                    for field in self.catalog.fields.iter().filter(|f| {
                        f.robot == draft.robot && f.column.strip_prefix("f_") == Some(f.id.as_str())
                    }) {
                        let source = self.catalog.sources.iter().find(|s| s.id == field.source);
                        let session = source
                            .and_then(|s| self.catalog.session(&s.session))
                            .map(|s| s.title())
                            .unwrap_or_default();
                        let elsewhere = self.catalog.signals.iter().any(|s| {
                            Some(&s.id) != draft.signal.as_ref()
                                && s.field_ids
                                    .iter()
                                    .any(|id| Some(id.as_str()) == field.column.strip_prefix("f_"))
                        });
                        let mut selected = draft.fields.contains(&field.id);
                        ui.push_id(&field.id, |ui| {
                            let label = format!(
                                "{} · {} · {} · {}",
                                field.name,
                                field.declared,
                                source.map(|s| s.filename()).unwrap_or("Unavailable"),
                                session
                            );
                            if ui
                                .add_enabled(
                                    !elsewhere || selected,
                                    egui::Checkbox::new(&mut selected, label),
                                )
                                .changed()
                            {
                                if selected {
                                    draft.fields.push(field.id.clone());
                                } else {
                                    draft.fields.retain(|id| id != &field.id);
                                }
                            }
                            if elsewhere {
                                ui.weak("Already mapped");
                            }
                        });
                    }
                });
            if let Some(error) = &draft.error {
                error_message(ui, "Could not save shared names", error);
                if error.code == "stale_revision" {
                    refresh = ui.button("Refresh catalog").clicked();
                    if let Some(current) = self
                        .catalog
                        .signals
                        .iter()
                        .find(|s| Some(&s.id) == draft.signal.as_ref())
                        && current.revision != draft.revision
                    {
                        ui.label(format!(
                            "Current names: {}. Review these before applying your edits.",
                            std::iter::once(current.name.as_str())
                                .chain(current.aliases.iter().map(String::as_str))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                        for field in self
                            .catalog
                            .fields
                            .iter()
                            .filter(|f| current.field_ids.contains(&f.id))
                        {
                            let source = self.catalog.sources.iter().find(|s| s.id == field.source);
                            let session = source
                                .and_then(|s| self.catalog.session(&s.session))
                                .map(|s| s.title())
                                .unwrap_or_default();
                            ui.weak(format!(
                                "Current field: {} · {} · {}",
                                field.name,
                                source.map(|s| s.filename()).unwrap_or("Unavailable"),
                                session
                            ));
                        }
                        if ui.button("Use current revision").clicked() {
                            draft.revision = current.revision;
                            draft.confirm = false;
                            draft.error = None;
                        }
                    }
                }
            }
            ui.horizontal(|ui| {
                save = ui.button("Save shared names").clicked();
                close = ui.button("Close").clicked();
                if draft.signal.is_some() && ui.button("Remove shared names…").clicked() {
                    draft.removing = true;
                    draft.confirm = false;
                }
            });
            if draft.removing {
                ui.separator();
                if let Some(current) = self
                    .catalog
                    .signals
                    .iter()
                    .find(|s| Some(&s.id) == draft.signal.as_ref())
                {
                    ui.label(format!(
                        "Remove '{}' and its {} other names from {} source fields on {}?",
                        current.name,
                        current.aliases.len(),
                        current.field_ids.len(),
                        self.catalog.robot_label(&draft.robot)
                    ));
                }
                ui.label("Source fields and original logs will remain.");
                ui.checkbox(&mut draft.confirm, "Confirm removal of this shared signal");
                remove = ui
                    .add_enabled(draft.confirm, egui::Button::new("Remove shared names"))
                    .clicked();
            }
            if let Some(signal) = &draft.signal {
                egui::CollapsingHeader::new("SQL details").show(ui, |ui| {
                    copy_value(ui, "Signal ID", signal);
                    if let Some(relation) = self.catalog.names.as_ref().and_then(|n| {
                        n.analytical_relations
                            .iter()
                            .find(|r| r.robot_id == draft.robot)
                    }) {
                        copy_value(ui, "Relation", &relation.relation);
                    }
                    if let Some(current) = self.catalog.signals.iter().find(|s| &s.id == signal) {
                        for name in std::iter::once(&current.name).chain(current.aliases.iter()) {
                            for suffix in ["", "_origin_time_us"] {
                                copy_value(
                                    ui,
                                    "Column",
                                    &crate::core::names::quote_identifier(&format!(
                                        "{name}{suffix}"
                                    )),
                                );
                            }
                        }
                    }
                });
            }
        });
        if busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Saving shared names…");
            });
        }
        if save || remove {
            let robot = draft.robot.clone();
            let signal = draft.signal.clone();
            let revision = draft.revision;
            let input = crate::core::mappings::SignalInput {
                name: draft.name.clone(),
                aliases: draft
                    .aliases
                    .lines()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect(),
                field_ids: draft.fields.clone(),
            };
            draft.error = None;
            let library = self.library.clone();
            self.signal_job = Some(Job::start(120, move |c| {
                if remove {
                    let signal = signal.unwrap();
                    library.remove_signal(&robot, &signal, revision, Some(&signal), &c)
                } else {
                    match signal {
                        Some(signal) => {
                            library.update_signal(&robot, &signal, revision, &input, &c)
                        }
                        None => library.create_signal(&robot, &input, &c),
                    }
                    .map(|_| ())
                }
            }));
        }
        if close {
            self.signal_draft = None;
        }
        if refresh {
            self.reload();
        }
    }
}
