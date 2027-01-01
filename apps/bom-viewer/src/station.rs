//! Viewer-only tools use the shell's docks and its existing visibility and camera commands.
use super::{Mode, Viewer};
use crate::viewbook::ViewBookAction;
use egui::{Align, Layout, Ui};
use solidcraft_theme::Tokens;
use solidcraft_ui_egui::{SolveApp, tr};
use solidcraft_ui_kit::{self as kit, Button::Enabled};

impl Viewer {
    pub(crate) fn focus_work(&mut self, app: &mut SolveApp) {
        if self.editing() || !self.panel.has_selection() || app.is_loading_parts() || self.saving_picture() {
            return;
        }
        if self.focus.mode == Mode::Assembly {
            self.context_command(app, "locator");
        }
        if self.display_error.is_some() {
            return;
        }
        self.focus.inset = true;
        let previous = std::mem::take(&mut app.session.selection);
        self.fit_selection(app);
        app.session.selection = previous;
        self.remember_display(app);
    }

    pub(super) fn inspector_body(&mut self, app: &mut SolveApp, ui: &mut Ui) {
        let t = Tokens::get();
        let inset = egui::Margin::symmetric(t.space_10 as i8, t.space_6 as i8);
        egui::Frame::new().inner_margin(inset).show(ui, |ui| {
            let busy = self.editing() || self.saving_picture() || self.box_pending.is_some();
            if busy {
                kit::text(ui, tr!("viewer.place.busy"), kit::Text::Inline);
            }
            let selected = self.panel.has_selection();
            let enabled = !busy && selected && !app.is_loading_parts();
            let compact = ui.available_height() < 560.;
            let minimal = ui.available_height() < 410.;
            let mut changed = false;
            ui.add_enabled_ui(enabled, |ui| {
                if minimal {
                    return;
                }
                let modes = [("parts", Mode::Parts), ("detail", Mode::Detail), ("assembly", Mode::Assembly)];
                let mut at = modes.iter().position(|(_, m)| *m == self.focus.mode).unwrap_or_default();
                let labels = [tr!("viewer.place.parts"), tr!("viewer.place.context"), tr!("viewer.place.locator")];
                if kit::segmented(
                    ui,
                    &mut at,
                    &labels,
                    kit::Segments {
                        small: true,
                        compact: true,
                        proportional: true,
                        targets: &["scope:parts", "scope:local", "scope:assembly"],
                        ..Default::default()
                    },
                ) {
                    self.context_command(app, modes[at].0);
                }
                if compact {
                    return;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = t.space_4;
                    if kit::compact_icon_label_button(ui, tr!("viewer.place.focus"), "focus", true).clicked() {
                        self.focus_work(app)
                    }
                    if kit::button(
                        ui,
                        tr!("viewer.place.inset"),
                        if self.focus.local_inset(&self.panel) { kit::Button::SmallSelected } else { kit::Button::Small },
                    )
                    .clicked()
                    {
                        self.context_command(app, "locator")
                    }
                    if kit::button(
                        ui,
                        tr!("viewer.place.labels"),
                        if self.panel.summaries_enabled() { kit::Button::SmallSelected } else { kit::Button::Small },
                    )
                    .clicked()
                    {
                        self.material_command(app, "summaries")
                    }
                });
            });
            ui.separator();
            let mut details = ui.available_rect_before_wrap();
            let footer = if compact { t.control_height + t.space_12 } else { t.control_height * 2. + t.space_16 };
            let mut bottom = details;
            bottom.min.y = (bottom.bottom() - footer).max(details.top());
            details.max.y = (bottom.top() - t.space_4).max(details.top());
            let mut upper = ui.new_child(egui::UiBuilder::new().id_salt("viewer-details").max_rect(details).layout(Layout::top_down(Align::Min)));
            upper.shrink_clip_rect(details);
            if busy || self.editing() {
                upper.disable()
            }
            let station = self.viewbook_open && !self.editing();
            let mut chosen = details;
            if !station {
                let h = details.height();
                let saved = self.panel.step_height(h);
                let mut place = details;
                place.max.y = (place.bottom() - saved).max(place.top());
                let mut top = upper.new_child(egui::UiBuilder::new().id_salt("positions").max_rect(place));
                top.shrink_clip_rect(place);
                if place.height() > 0. {
                    changed |= self.panel.inspect_row(&mut top, &self.rows);
                }
                chosen.min.y = place.max.y;
            }
            if station
                && selected
                && let Some(index) = self.viewbook_active
                && let Some(entry) = self.viewbook.entries().get(index)
            {
                let name = format!("{:02}  {}", index + 1, entry.name);
                let header = kit::Row {
                    label: &name,
                    subtitle: entry.note.lines().next().unwrap_or_default(),
                    name: true,
                    selected: true,
                    ..Default::default()
                };
                kit::tree_row(&mut upper, egui::Id::unique("station-title"), &header);
                upper.horizontal_wrapped(|ui| {
                    if kit::button(ui, tr!("viewer.place.previous"), Enabled(index > 0)).clicked() {
                        self.previous(app, index)
                    }
                    if self.focus.mode == Mode::Detail && kit::button(ui, tr!("viewer.book.drop"), kit::Button::Small).clicked() {
                        match self.shared_references(app) {
                            Err(error) => app.set_status(error, true),
                            Ok(ids) if ids.is_empty() => app.set_status(tr!("viewer.book.no_shared").to_owned(), false),
                            Ok(ids) => self.confirm_shared = Some(ids),
                        }
                    }
                });
                if let Some(items) = &self.confirm_shared {
                    let n = items.len().to_string();
                    kit::text(&mut upper, &tr!("viewer.book.drop_help", count = &n), kit::Text::Inline);
                    let mut answer = None;
                    egui::ScrollArea::vertical().id_salt("shared-refs").max_height(70.).show(&mut upper, |ui| {
                        for path in items {
                            if let Some(name) = self.focus.references().get(path) {
                                kit::text(ui, &format!("{name} · {path}"), kit::Text::Inline);
                            }
                        }
                    });
                    upper.horizontal(|ui| {
                        if kit::button(ui, tr!("viewer.book.cancel"), kit::Button::Small).clicked() {
                            answer = Some(false)
                        }
                        if kit::button(ui, tr!("viewer.book.ok"), kit::Button::Small).clicked() {
                            answer = Some(true)
                        }
                    });
                    if let Some(yes) = answer
                        && let Some(ids) = self.confirm_shared.take()
                        && yes
                    {
                        match self.shared_references(app) {
                            Ok(now) if ids == now => {
                                self.focus.remove_shared(&ids);
                                self.present_context(app, true);
                                if self.display_error.is_none() {
                                    app.set_status(tr!("viewer.book.dropped", count = &n), false)
                                }
                            }
                            Ok(_) => app.set_status(tr!("viewer.book.changed").to_owned(), true),
                            Err(error) => app.set_status(error, true),
                        }
                    }
                }
                chosen.min.y = upper.cursor().top().min(chosen.bottom());
            }
            if selected && chosen.height() > 0.0 {
                let mut step = upper.new_child(egui::UiBuilder::new().id_salt("selected").max_rect(chosen));
                step.shrink_clip_rect(chosen);
                step.separator();
                let (updated, show_list) = self.panel.step_materials(&mut step, &self.rows);
                changed |= updated;
                if show_list {
                    self.viewbook_open = false;
                    self.book_report = None;
                    self.viewbook.end_edit();
                }
            } else if station {
                kit::text(&mut upper, tr!("viewer.place.none"), kit::Text::Inline);
            }
            let mut bar = ui.new_child(egui::UiBuilder::new().id_salt("work-appearance").max_rect(bottom));
            bar.shrink_clip_rect(bottom);
            if !enabled || self.editing() {
                bar.disable()
            }
            bar.separator();
            if !compact {
                bar.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = t.space_4;
                    for (id, label, on) in [
                        ("original", tr!("viewer.place.original"), !self.panel.automatic() && !self.panel.white_model()),
                        ("auto", tr!("viewer.place.auto"), self.panel.automatic()),
                        ("sop_look", tr!("viewer.place.white"), self.panel.white_model()),
                    ] {
                        if kit::button(ui, label, if on { kit::Button::SmallSelected } else { kit::Button::Small }).clicked() {
                            self.run_command(app, id)
                        }
                    }
                    if kit::icon_action(ui, tr!("viewer.place.edit"), "palette", !self.panel.selected().is_empty(), false).clicked() {
                        self.material_command(app, "appearance")
                    }
                });
            }
            bar.horizontal(|ui| {
                let (refs, hidden) = self.focus.counts();
                let label = tr!("viewer.place.reference_count", count = &refs.to_string());
                if kit::compact_icon_label_button(ui, &label, "layers", true).clicked() {
                    self.context_command(app, "references")
                }
                if hidden > 0 && kit::icon_action(ui, tr!("viewer.place.restore"), "eye", true, false).clicked() {
                    self.context_command(app, "restore-hidden")
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if kit::compact_icon_label_button(ui, tr!("viewer.place.save_step"), "image", true).clicked() {
                        self.handle_viewbook_action(app, ui.ctx(), ViewBookAction::CaptureCurrent)
                    }
                });
            });
            if self.update_selection(app, changed) {
                ui.ctx().request_repaint()
            }
        });
    }
}

impl Viewer {
    pub(super) fn station_page(&mut self, app: &mut SolveApp, ui: &mut Ui) -> bool {
        let t = Tokens::get();
        let mut tab = usize::from(self.viewbook_open);
        let inset = egui::Margin::symmetric(t.space_10 as i8, t.space_4 as i8);
        let mut action = None;
        egui::Frame::new().inner_margin(inset).show(ui, |ui| {
            let names = [tr!("viewer.place.lanes"), tr!("viewer.place.stations")];
            let can_switch = self.batch_export.is_none() && !self.editing() && !self.viewbook.is_renaming();
            let changed = ui
                .add_enabled_ui(can_switch, |ui| {
                    kit::segmented(ui, &mut tab, &names, kit::Segments { targets: &["work:list", "work:stations"], ..Default::default() })
                })
                .inner;
            if changed {
                self.viewbook_open = tab == 1;
                self.viewbook.end_edit();
                self.book_report = None;
            }
            if self.viewbook_open {
                ui.separator();
                action = if let Some(report) = &self.book_report {
                    report.show(ui, self.viewbook.entries())
                } else {
                    let progress = self.batch_export.as_ref().map(crate::viewbook::BatchExport::progress);
                    let available = !app.is_loading_parts() && !self.saving_picture() && !self.editing() && self.source.is_some();
                    let dirty = available && self.has_station_edits(app);
                    self.viewbook.list(ui, &self.station_previews, self.viewbook_active, dirty, progress, available)
                };
            }
        });
        let was = self.viewbook_open;
        if let Some(action) = action {
            self.handle_viewbook_action(app, ui.ctx(), action)
        }
        was
    }

    fn previous(&mut self, app: &mut SolveApp, index: usize) {
        let selected = self.panel.paths();
        let mut refs = std::collections::BTreeMap::new();
        let manual = self.focus.references();
        for prior in self.viewbook.entries().iter().take(index) {
            let snap = &prior.snapshot;
            if let Some(source) = &self.source
                && let Err(error) = super::snapshot::check_source(snap, source, &self.rows)
            {
                return app.set_status(error, true);
            }
            for place in snap.focus.iter().flat_map(|f| &f.occurrences) {
                if !selected.iter().chain(manual.keys()).any(|p| crate::panel::within(p, &place.id) || crate::panel::within(&place.id, p)) {
                    refs.insert(place.id.clone(), place.path.last().cloned().unwrap_or_default());
                }
            }
        }
        if refs.is_empty() {
            return app.set_status(tr!("viewer.book.no_prev").to_owned(), true);
        }
        let keys =
            crate::panel::position_roots(refs.keys().map(String::as_str)).into_iter().map(str::to_owned).collect::<std::collections::BTreeSet<_>>();
        refs.retain(|key, _| keys.contains(key));
        self.focus.merge_references(refs);
        self.present_context(app, true);
    }
}
