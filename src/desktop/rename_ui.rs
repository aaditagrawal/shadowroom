//! Batch "Rename…" for photos already in the catalog, with the import naming
//! templates and presets and a live before → after preview.
//!
//! ```text
//! Idle ─Shift+F2─▶ Preparing{token} ─sources─▶ Editing ─Enter─▶ Executing ─report─▶ Idle
//!                     │                           │   (every edit replans off the UI thread)
//!                     └──────── Esc / error ──────┴──▶ Idle
//! ```
//!
//! The IO actor freezes the files (`IoCommand::PrepareRename`), the dialog plans
//! in the background ([`shadowroom::rename::plan`]) and the actor executes the
//! confirmed plan (`IoCommand::RenameFiles`), which revalidates every file. A
//! completed rename is one Undo step, ordered among decisions like a folder
//! rename (`folder_actions.rs`).
use super::*;
use shadowroom::{
    ingest::naming,
    rename::{RenameOptions, RenamePlan, RenameReport, RenameSources},
};
use std::sync::Arc;

/// Preview rows painted; the summary counts the rest.
const PREVIEW_ROWS: usize = 200;
/// Keyboard stops, in visual order: filename, job code, the subfolder switch,
/// then the subfolder template (only while folders move).
const FILE: usize = 0;
const JOB: usize = 1;
const FOLDER: usize = 2;
const MOVE: usize = 3;

pub(super) struct Dialog {
    token: u64,
    ids: Vec<i64>,
    /// None while the actor is reading the files.
    sources: Option<Arc<RenameSources>>,
    /// Filename template, job code, subfolder template.
    fields: [String; 3],
    move_folders: bool,
    active: usize,
    edit: text_input::Edit,
    /// The plan for `revision`; a newer edit makes it stale until replanned.
    plan: Option<std::result::Result<Arc<RenamePlan>, String>>,
    revision: u64,
    planned: u64,
    /// `{import:…}` is the time the dialog opened, so the preview holds still.
    now_ms: i64,
    /// A single photo's file name, for the title.
    name: Option<String>,
}

impl Dialog {
    fn options(&self, day_start_hour: u8) -> RenameOptions {
        RenameOptions {
            file_template: self.fields[FILE].clone(),
            folder_template: self.fields[FOLDER].clone(),
            move_folders: self.move_folders,
            job_code: self.fields[JOB].clone(),
            day_start_hour,
            now_ms: self.now_ms,
        }
    }
    fn stops(&self) -> Vec<usize> {
        let mut stops = vec![FILE, JOB, MOVE];
        if self.move_folders {
            stops.push(FOLDER);
        }
        stops
    }
    fn focus(&mut self, stop: usize) {
        self.active = stop;
        if stop != MOVE {
            self.edit.focus(&self.fields[stop]);
        }
    }
    /// The current plan, if it matches the fields as typed.
    fn ready_plan(&self) -> Option<&Arc<RenamePlan>> {
        match &self.plan {
            Some(Ok(plan)) if self.planned == self.revision => Some(plan),
            _ => None,
        }
    }
    fn title(&self) -> String {
        match (&self.name, self.ids.len()) {
            (Some(name), 1) => format!("Rename “{name}”"),
            (_, n) => format!("Rename {}", plural(n, "photo", "photos")),
        }
    }
}

/// A completed rename Undo can reverse. `depth` is the decision history's
/// undo length when it finished, which orders it among decisions.
struct Step {
    report: RenameReport,
    depth: usize,
}

#[derive(Default)]
pub(super) struct State {
    pub dialog: Option<Dialog>,
    /// A confirmed rename or its Undo is on the IO actor.
    executing: bool,
    undo: Option<Step>,
}

impl State {
    pub fn open(&self) -> bool {
        self.dialog.is_some()
    }
    pub fn cancel(&mut self) {
        self.dialog = None;
    }
    pub fn focused_edit(&mut self) -> Option<&mut text_input::Edit> {
        self.dialog
            .as_mut()
            .filter(|dialog| dialog.active != MOVE && dialog.sources.is_some())
            .map(|dialog| &mut dialog.edit)
    }
}

impl Workspace {
    fn rename_ready(&self) -> std::result::Result<(), String> {
        if self.quit.closing() || self.recovery_pending || self.recovery_broken {
            return Err("Finish recovery and pending writes before renaming photos".into());
        }
        if self.renaming.executing || self.deletion.executing() {
            return Err("Wait for the current file operation to finish".into());
        }
        if self.busy
            || self.import_ui.active()
            || self.export_jobs.iter().any(|job| job.state.is_active())
        {
            return Err(
                "Wait for indexing, import and exports to finish before renaming photos".into(),
            );
        }
        if !self.unsaved.is_empty() || self.awaiting > 0 || !self.outbox.is_empty() {
            return Err(
                "Wait for decisions to save before renaming photos; retry any failed writes".into(),
            );
        }
        Ok(())
    }

    /// Opens the dialog for the batch selection, or the photo under review.
    pub(super) fn request_rename(&mut self) {
        if let Err(error) = self.rename_ready() {
            self.error = Some(error.into());
            return;
        }
        let ids: Vec<i64> = if self.multi.is_empty() {
            self.review_photo().map(|p| p.id).into_iter().collect()
        } else {
            self.multi.iter().copied().collect()
        };
        if ids.is_empty() {
            self.error = Some("Select photos before renaming".into());
            return;
        }
        let photos: Vec<&Photo> = ids
            .iter()
            .filter_map(|id| self.photo_index.get(id).map(|&i| &self.photos[i]))
            .collect();
        if photos.iter().any(|photo| photo.is_remote()) {
            self.error = Some(
                "Renaming is unavailable for remote photos; originals stay on the remote host"
                    .into(),
            );
            return;
        }
        let name = match photos.as_slice() {
            [photo] => photo
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            _ => None,
        };
        let token = rand::random();
        if !self.enqueue(IoCommand::PrepareRename {
            token,
            ids: ids.clone(),
            library_root: self.settings.ingest_library_root.clone(),
        }) {
            return;
        }
        self.error = None;
        self.palette = false;
        self.image_context = None;
        let mut dialog = Dialog {
            token,
            ids,
            sources: None,
            fields: [
                self.settings.ingest_file_template.clone(),
                self.settings
                    .ingest_job_codes
                    .first()
                    .cloned()
                    .unwrap_or_default(),
                self.settings.ingest_folder_template.clone(),
            ],
            move_folders: false,
            active: FILE,
            edit: text_input::Edit::default(),
            plan: None,
            revision: 0,
            planned: 0,
            now_ms: chrono::Utc::now().timestamp_millis(),
            name,
        };
        dialog.focus(FILE);
        self.renaming.dialog = Some(dialog);
    }

    /// The actor's frozen files for the dialog opened with `token`.
    pub(super) fn rename_prepared(
        &mut self,
        token: u64,
        result: std::result::Result<Arc<RenameSources>, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self
            .renaming
            .dialog
            .as_mut()
            .filter(|dialog| dialog.token == token)
        else {
            return;
        };
        match result {
            Ok(sources) => {
                dialog.sources = Some(sources);
                self.replan(cx);
            }
            Err(error) => {
                self.renaming.dialog = None;
                self.error = Some(format!("Cannot prepare rename: {error}").into());
            }
        }
    }

    /// Plans the fields as typed off the UI thread (it checks names on disk);
    /// only the latest edit's plan is installed.
    fn replan(&mut self, cx: &mut Context<Self>) {
        let day_start = self.settings.ingest_day_start_hour;
        let Some(dialog) = self.renaming.dialog.as_mut() else {
            return;
        };
        let Some(sources) = dialog.sources.clone() else {
            return;
        };
        dialog.revision += 1;
        let (revision, token) = (dialog.revision, dialog.token);
        let options = dialog.options(day_start);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    shadowroom::rename::plan(
                        &sources,
                        &options,
                        shadowroom::rename::occupied_on_disk,
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(dialog) = this
                    .renaming
                    .dialog
                    .as_mut()
                    .filter(|d| d.token == token && d.revision == revision)
                {
                    dialog.plan = Some(result.map(Arc::new).map_err(|e| format!("{e:#}")));
                    dialog.planned = revision;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn confirm_rename(&mut self) {
        let Some(plan) = self
            .renaming
            .dialog
            .as_ref()
            .and_then(Dialog::ready_plan)
            .cloned()
        else {
            return;
        };
        if plan.groups.is_empty() {
            self.announce("Every photo already has these names", Tone::Info);
            return;
        }
        if let Err(error) = self.rename_ready() {
            self.error = Some(error.into());
            return;
        }
        let photos = plan.groups.len();
        if self.enqueue(IoCommand::RenameFiles((*plan).clone())) {
            self.renaming.executing = true;
            self.renaming.dialog = None;
            self.announce(
                format!("Renaming {}…", plural(photos, "photo", "photos")),
                Tone::Info,
            );
        }
    }

    /// Ctrl/Cmd+Z undoes the latest file rename when no decision came after it.
    pub(super) fn rename_undo_ready(&self) -> bool {
        !self.renaming.executing
            && self
                .renaming
                .undo
                .as_ref()
                .is_some_and(|step| step.depth >= self.history.undo_len())
    }

    pub(super) fn undo_file_rename(&mut self) {
        if let Err(error) = self.rename_ready() {
            self.error = Some(error.into());
            return;
        }
        let Some(step) = self.renaming.undo.take() else {
            return;
        };
        match step.report.undo_plan() {
            Ok(plan) => {
                if self.enqueue(IoCommand::RenameFiles(plan)) {
                    self.renaming.executing = true;
                    self.announce("Restoring the previous names…", Tone::Info);
                } else {
                    self.renaming.undo = Some(step);
                }
            }
            Err(error) => self.error = Some(format!("Cannot undo the rename: {error:#}").into()),
        }
    }

    /// The IO actor's terminal answer to a rename or its Undo.
    pub(super) fn files_renamed(&mut self, report: RenameReport) {
        self.renaming.executing = false;
        let (photos, files) = (report.photo_count(), report.file_count());
        if report.is_success() {
            if report.undo {
                self.announce(
                    format!(
                        "Undone · previous names restored for {}",
                        plural(photos, "photo", "photos")
                    ),
                    Tone::Info,
                );
            } else {
                // A new action, like a decision, ends what Redo could replay.
                self.history.clear_redo();
                self.renaming.undo = Some(Step {
                    report,
                    depth: self.history.undo_len(),
                });
                self.announce_action(
                    format!(
                        "Renamed {} · {}",
                        plural(photos, "photo", "photos"),
                        plural(files, "file", "files")
                    ),
                    Tone::Success,
                    "Undo",
                    Cmd::Undo,
                    "⌘Z",
                );
            }
            return;
        }
        let mut errors: Vec<String> = report.error.iter().cloned().collect();
        errors.extend(report.rollback_errors.iter().take(6).cloned());
        errors.extend(report.catalog_error.iter().cloned());
        // Moves a failed rollback left in place can still be undone.
        if !report.undo && !report.completed.is_empty() {
            self.renaming.undo = Some(Step {
                report,
                depth: self.history.undo_len(),
            });
        }
        self.error = Some(errors.join(" · ").into());
    }

    /// Owns the keyboard while the dialog is open; Ctrl/Cmd+Q is routed first.
    pub(super) fn rename_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.renaming.dialog.as_mut() else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        let shift = event.keystroke.modifiers.shift;
        match key {
            "escape" => self.execute(Cmd::CancelRename, window, cx),
            "enter" => self.execute(Cmd::ConfirmRename, window, cx),
            "tab" => {
                let stops = dialog.stops();
                let at = stops.iter().position(|&s| s == dialog.active).unwrap_or(0);
                let next = if shift {
                    (at + stops.len() - 1) % stops.len()
                } else {
                    (at + 1) % stops.len()
                };
                dialog.focus(stops[next]);
            }
            "space" if dialog.active == MOVE => self.toggle_rename_folders(cx),
            _ if dialog.active != MOVE && dialog.sources.is_some() => {
                let field = dialog.active;
                let before = dialog.fields[field].clone();
                dialog.edit.key(&mut dialog.fields[field], event, cx);
                if dialog.fields[field] != before {
                    self.replan(cx);
                }
            }
            _ => {}
        }
        cx.notify();
        true
    }

    fn toggle_rename_folders(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.renaming.dialog.as_mut() {
            dialog.move_folders = !dialog.move_folders;
            if !dialog.move_folders && dialog.active == FOLDER {
                dialog.focus(MOVE);
            }
            self.replan(cx);
        }
    }

    fn apply_rename_preset(&mut self, folder: String, file: String, cx: &mut Context<Self>) {
        if let Some(dialog) = self.renaming.dialog.as_mut() {
            dialog.fields[FILE] = file;
            dialog.fields[FOLDER] = folder;
            let active = dialog.active;
            dialog.focus(active);
            self.replan(cx);
        }
    }

    /// Built-in presets, then the user's saved ones (Import → Save preset).
    fn rename_presets(&self) -> Vec<(String, String, String)> {
        naming::PRESETS
            .iter()
            .map(|(label, folder, file)| (label.to_string(), folder.to_string(), file.to_string()))
            .chain(
                self.settings
                    .ingest_presets
                    .iter()
                    .map(|(label, (folder, file))| (label.clone(), folder.clone(), file.clone())),
            )
            .collect()
    }

    fn rename_field(
        &self,
        dialog: &Dialog,
        stop: usize,
        label: &str,
        placeholder: &str,
        hint: Option<String>,
        cx: &Context<Self>,
    ) -> Div {
        let active = dialog.active == stop;
        let enabled = stop != FOLDER || dialog.move_folders;
        div()
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .when(!enabled, |s| s.opacity(0.5))
            .child(label.to_owned())
            .child(
                div()
                    .id(("rename-field", stop))
                    .min_h(px(ui::scaled(ui::FIELD_HEIGHT)))
                    .p(px(ui::FIELD_INSET))
                    .border_1()
                    .border_color(if active {
                        self.accent()
                    } else {
                        self.control_border()
                    })
                    .bg(self.bg())
                    .overflow_hidden()
                    .when(enabled, |s| s.cursor(CursorStyle::IBeam))
                    .child(self.input_field(
                        &dialog.edit,
                        &dialog.fields[stop],
                        placeholder,
                        active,
                        self.top_overlay() == Some(Overlay::Rename),
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(dialog) = this.renaming.dialog.as_mut()
                            && (stop != FOLDER || dialog.move_folders)
                        {
                            dialog.focus(stop);
                        }
                        cx.notify();
                    })),
            )
            .when_some(hint, |s, hint| {
                s.child(
                    div()
                        .text_size(ui::font(ui::text::LABEL))
                        .text_color(self.muted())
                        .whitespace_normal()
                        .child(hint),
                )
            })
    }

    pub(super) fn rename_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(dialog) = self.renaming.dialog.as_ref() else {
            return div().into_any_element();
        };
        let surface = self.modal_surface("rename-dialog", dialog::DIALOG_LARGE);
        let header = self.modal_header(
            div()
                .min_w(px(0.))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(dialog.title()),
            Some(("close-rename", Cmd::CancelRename)),
            cx,
        );
        let Some(sources) = dialog.sources.clone() else {
            return self
                .modal_scrim(Overlay::Rename)
                .p(px(space::XL))
                .child(
                    surface.child(header).child(
                        div()
                            .p(px(ui::DIALOG_INSET))
                            .text_color(self.muted())
                            .child("Checking the selected files…"),
                    ),
                )
                .into_any_element();
        };
        let current = (dialog.fields[FOLDER].clone(), dialog.fields[FILE].clone());
        let mut presets = div().flex().flex_wrap().gap(px(space::XS));
        for (index, (label, folder, file)) in self.rename_presets().into_iter().enumerate() {
            let on = current == (folder.clone(), file.clone());
            let hover = self.hover_bg();
            presets = presets.child(
                div()
                    .id(("rename-preset", index))
                    .h(px(ui::CONTROL_HEIGHT))
                    .px(px(space::SM))
                    .flex()
                    .items_center()
                    .border_1()
                    .border_color(if on { self.accent() } else { self.border() })
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(label)
                    .tooltip(self.tip(
                        &if folder.is_empty() {
                            file.clone()
                        } else {
                            format!("{folder}/{file}")
                        },
                        "",
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.apply_rename_preset(folder.clone(), file.clone(), cx);
                        cx.notify();
                    })),
            );
        }
        let roots = match sources.roots.as_slice() {
            [root] => root.display().to_string(),
            roots => format!("each photo’s library or source folder ({})", roots.len()),
        };
        let move_on = dialog.move_folders;
        let move_focused = dialog.active == MOVE;
        let accent = self.accent();
        let checkbox = div()
            .id("rename-move-folders")
            .flex()
            .items_center()
            .gap(px(space::SM))
            .cursor_pointer()
            .relative()
            .when(move_focused, |s| s.child(self.focus_ring_overlay()))
            .child(
                div()
                    .size(px(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .border_color(if move_on {
                        accent
                    } else {
                        self.control_border()
                    })
                    .when(move_on, |s| s.bg(accent))
                    .when(move_on, |s| {
                        s.child(icon("check", self.text_on(accent)).size(px(12.)))
                    }),
            )
            .child("Also move into subfolders")
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(dialog) = this.renaming.dialog.as_mut() {
                    dialog.focus(MOVE);
                }
                this.toggle_rename_folders(cx);
                cx.notify();
            }));
        let mut body = div()
            .id("rename-body")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .p(px(ui::DIALOG_INSET))
            .flex()
            .flex_col()
            .gap(px(space::MD))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::XS))
                    .child("Preset")
                    .child(presets),
            )
            .child(self.rename_field(
                dialog,
                FILE,
                "Filename",
                "{original}",
                Some(
                    "The original extension is added automatically. RAW+JPEG pairs and sidecars (XMP…) keep one name."
                        .into(),
                ),
                cx,
            ))
            .child(self.rename_field(
                dialog,
                JOB,
                "Job code",
                "e.g. Iceland-2026",
                Some("Used by {job} and {_job}".into()),
                cx,
            ))
            .child(checkbox)
            .child(self.rename_field(
                dialog,
                FOLDER,
                "Subfolder",
                "",
                Some(format!("Relative to {roots}")),
                cx,
            ))
            .child(
                div()
                    .text_size(ui::font(ui::text::LABEL))
                    .text_color(self.muted())
                    .whitespace_normal()
                    .child(format!(
                        "Tokens: {} — as on Import. Sequences count this rename in capture order.",
                        naming::TOKENS
                            .iter()
                            .map(|(_, token, _)| *token)
                            .collect::<Vec<_>>()
                            .join(" ")
                    )),
            );
        // Preview: summary, then before → after rows.
        body = body.child(div().font_weight(FontWeight::MEDIUM).child("Preview"));
        let error = self.c("error", "#d46a6a");
        let stale = dialog.planned != dialog.revision;
        match &dialog.plan {
            None => body = body.child(div().text_color(self.muted()).child("Planning names…")),
            Some(Err(message)) => {
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .text_color(error)
                        .child(icon("error", error).size(px(12.)))
                        .child(div().whitespace_normal().child(message.clone())),
                )
            }
            Some(Ok(plan)) => {
                let mut summary = vec![
                    plural(plan.groups.len(), "photo renamed", "photos renamed"),
                    plural(plan.file_count(), "file", "files"),
                ];
                if plan.unchanged > 0 {
                    summary.push(format!("{} unchanged", plan.unchanged));
                }
                if plan.suffixed() > 0 {
                    summary.push(format!(
                        "{} with a -N suffix (the name was taken; nothing is overwritten)",
                        plan.suffixed()
                    ));
                }
                if !sources.kept_sidecars.is_empty() {
                    summary.push(format!(
                        "{} shared sidecars stay with unselected photos",
                        sources.kept_sidecars.len()
                    ));
                }
                body = body.child(
                    div()
                        .text_color(self.muted())
                        .when(stale, |s| s.opacity(0.6))
                        .whitespace_normal()
                        .child(summary.join(" · ")),
                );
                let roots = &sources.roots;
                let shown = |path: &std::path::Path| -> String {
                    if move_on {
                        roots
                            .iter()
                            .find_map(|root| path.strip_prefix(root).ok())
                            .unwrap_or(path)
                            .display()
                            .to_string()
                    } else {
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned()
                    }
                };
                let mut rows = div()
                    .flex()
                    .flex_col()
                    .gap(px(space::XS))
                    .when(stale, |s| s.opacity(0.6));
                for group in plan.groups.iter().take(PREVIEW_ROWS) {
                    let extra = group.moves.len().saturating_sub(1);
                    rows = rows.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::SM))
                            .min_w(px(0.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_color(self.muted())
                                    .child(shown(&group.from)),
                            )
                            .child("→")
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(shown(&group.to)),
                            )
                            .when(extra > 0, |s| {
                                s.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(ui::font(ui::text::LABEL))
                                        .text_color(self.muted())
                                        .child(format!("+{extra}")),
                                )
                            }),
                    );
                }
                if plan.groups.len() > PREVIEW_ROWS {
                    rows = rows.child(
                        div()
                            .text_color(self.muted())
                            .child(format!("… and {} more", plan.groups.len() - PREVIEW_ROWS)),
                    );
                }
                body = body.child(rows);
            }
        }
        let can_rename = dialog
            .ready_plan()
            .is_some_and(|plan| !plan.groups.is_empty());
        let footer = self
            .modal_footer()
            .child(self.key_hints(&[
                ("Tab", "Next field"),
                ("Enter", "Rename"),
                ("Esc", "Cancel"),
            ]))
            .child(
                div()
                    .flex()
                    .gap(px(space::SM))
                    .child(self.action_button(
                        "cancel-rename",
                        "Cancel",
                        Cmd::CancelRename,
                        ButtonKind::Secondary,
                        false,
                        cx,
                    ))
                    .child(self.action_button(
                        "confirm-rename",
                        "Rename",
                        Cmd::ConfirmRename,
                        ButtonKind::Primary,
                        !can_rename,
                        cx,
                    )),
            );
        self.modal_scrim(Overlay::Rename)
            .p(px(space::XL))
            .child(surface.child(header).child(body).child(footer))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Dialog, FILE, FOLDER, JOB, MOVE, State, text_input};

    fn dialog(ids: Vec<i64>) -> Dialog {
        Dialog {
            token: 7,
            ids,
            sources: Some(Arc::default()),
            fields: ["{original}".into(), String::new(), "{YYYY}".into()],
            move_folders: false,
            active: FILE,
            edit: text_input::Edit::default(),
            plan: None,
            revision: 0,
            planned: 0,
            now_ms: 0,
            name: Some("IMG_1.CR3".into()),
        }
    }

    #[test]
    fn tab_reaches_the_subfolder_template_only_while_folders_move() {
        let mut d = dialog(vec![1]);
        assert_eq!(d.stops(), [FILE, JOB, MOVE]);
        d.move_folders = true;
        assert_eq!(d.stops(), [FILE, JOB, MOVE, FOLDER]);
        assert_eq!(d.options(3).folder_template, "{YYYY}");
        assert!(d.options(3).move_folders);
    }

    #[test]
    fn only_a_plan_for_the_fields_as_typed_can_be_confirmed() {
        let mut d = dialog(vec![1, 2]);
        assert_eq!(d.title(), "Rename 2 photos");
        assert_eq!(dialog(vec![1]).title(), "Rename “IMG_1.CR3”");
        d.plan = Some(Ok(Arc::default()));
        assert!(d.ready_plan().is_some());
        d.revision += 1;
        assert!(
            d.ready_plan().is_none(),
            "a newer edit makes the plan stale"
        );
        d.planned = d.revision;
        d.plan = Some(Err("Unknown naming token {x}".into()));
        assert!(d.ready_plan().is_none());
    }

    #[test]
    fn the_focused_edit_is_the_dialogs_only_while_a_text_field_is_active() {
        let mut state = State {
            dialog: Some(dialog(vec![1])),
            ..State::default()
        };
        assert!(state.open() && state.focused_edit().is_some());
        state.dialog.as_mut().unwrap().active = MOVE;
        assert!(state.focused_edit().is_none());
        state.cancel();
        assert!(!state.open());
    }
}
