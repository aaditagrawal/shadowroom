//! Closed-eye detection in the desktop: a background scan with progress, the
//! "Closed eyes" smart filter, the Culling panel's Eyes section and the
//! undoable, burst-aware auto-reject. Analysis itself is `shadowroom::eyes`.
use super::*;
use shadowroom::eyes::{
    self, AutoRejectOptions, EyeReport, Frame, Sensitivity,
    scan::{EyeJob, EyeScanState, EyeTarget},
};

/// Closed-eye commands, carried as `Cmd::Eyes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EyeCmd {
    /// Analyze the photos in view that have no result yet.
    Detect,
    Cancel,
    /// Toggle the "Closed eyes" smart filter (and detect what is missing).
    ToggleFilter,
    /// Reject undecided closed-eye frames in view; one Undo step.
    AutoReject,
    Sensitivity(Sensitivity),
    /// Preferences: auto-reject only with a better frame in the burst.
    RequireBetterFrame(bool),
    /// Preferences: analyze new photos without being asked.
    AutoDetect(bool),
}

#[derive(Default)]
pub(super) struct State {
    /// Reports by photo id for this session; the durable cache is on disk.
    pub reports: HashMap<i64, EyeReport>,
    /// Photos whose eyes are closed at the current sensitivity.
    pub closed: HashSet<i64>,
    /// The "Closed eyes" smart filter is on.
    pub only: bool,
    job: Option<EyeJob>,
    /// Last progress update (its results already merged).
    pub progress: Option<EyeScanState>,
    next_id: u64,
    cache: Option<PathBuf>,
    /// Auto-reject asked for while these photos were still being analyzed.
    pending_reject: Option<Vec<i64>>,
    /// Photos already submitted this session (automatic detection never
    /// resubmits a photo that failed).
    submitted: HashSet<i64>,
    /// The sensitivity `closed` was computed at (Preferences can change it).
    applied: Option<Sensitivity>,
}
impl State {
    pub fn new(cache_dir: &Path) -> Self {
        Self {
            cache: Some(cache_dir.join("eyes.sqlite3")),
            ..Default::default()
        }
    }
}

impl Workspace {
    pub(super) fn eye_sensitivity(&self) -> Sensitivity {
        Sensitivity::parse(&self.settings.eyes_sensitivity)
    }

    /// Local, untrashed photos in the folder in view: what detection and
    /// auto-reject act on (the same scope as a duplicate scan).
    fn eye_scope_ids(&self) -> Vec<i64> {
        self.photos
            .iter()
            .filter(|p| !p.trashed && !p.is_remote())
            .filter(|p| self.scope.as_ref().is_none_or(|s| p.matches_scope(s)))
            .map(|p| p.id)
            .collect()
    }

    fn recompute_closed_eyes(&mut self) {
        let sensitivity = self.eye_sensitivity();
        self.eyes.applied = Some(sensitivity);
        self.eyes.closed = self
            .eyes
            .reports
            .iter()
            .filter(|(id, report)| {
                self.photo_index.contains_key(id) && report.verdict(sensitivity).has_closed()
            })
            .map(|(id, _)| *id)
            .collect();
    }

    /// Starts analyzing `ids` that have no report yet. False when nothing
    /// needed analysis or a scan is already running.
    fn start_eye_scan(&mut self, ids: &[i64]) -> bool {
        if self.eyes.job.is_some() {
            return false;
        }
        let targets: Vec<EyeTarget> = ids
            .iter()
            .filter(|id| !self.eyes.reports.contains_key(id))
            .filter_map(|id| self.photo_index.get(id).map(|&i| &self.photos[i]))
            .filter(|p| !p.trashed && !p.is_remote())
            .map(|p| EyeTarget {
                id: p.id,
                path: p.preview_path().to_path_buf(),
            })
            .collect();
        if targets.is_empty() {
            return false;
        }
        self.eyes.submitted.extend(targets.iter().map(|t| t.id));
        self.eyes.next_id += 1;
        let threads = eyes::scan::default_threads();
        match EyeJob::start(self.eyes.next_id, targets, self.eyes.cache.clone(), threads) {
            Ok(job) => {
                self.eyes.job = Some(job);
                true
            }
            Err(error) => {
                self.announce(
                    format!("Closed-eye detection unavailable: {error:#}"),
                    Tone::Warning,
                );
                false
            }
        }
    }

    /// Merges finished reports and progress; true when the view should redraw.
    pub(super) fn poll_eyes(&mut self) -> bool {
        let mut dirty = false;
        if !self.eyes.reports.is_empty() && self.eyes.applied != Some(self.eye_sensitivity()) {
            self.recompute_closed_eyes();
            if self.eyes.only {
                self.rebuild(self.selected_id());
            }
            dirty = true;
        }
        if self.eyes.job.is_none()
            && self.settings.eyes_auto_detect
            && self
                .photos
                .iter()
                .any(|p| !p.trashed && !p.is_remote() && !self.eyes.submitted.contains(&p.id))
        {
            let ids: Vec<i64> = self
                .photos
                .iter()
                .filter(|p| !self.eyes.submitted.contains(&p.id))
                .map(|p| p.id)
                .collect();
            self.eyes.submitted.extend(ids.iter().copied());
            self.start_eye_scan(&ids);
        }
        let Some(update) = self.eyes.job.as_ref().and_then(EyeJob::take_update) else {
            return dirty;
        };
        let new = !update.results.is_empty();
        for (id, report) in &update.results {
            self.eyes.reports.insert(*id, report.clone());
        }
        let finished = !update.phase.is_active();
        if new || finished {
            self.recompute_closed_eyes();
            if self.eyes.only {
                self.rebuild(self.selected_id());
            }
        }
        if finished {
            self.eyes.job = None;
            let errors = update.errors.len() + update.errors_omitted;
            if let Some(ids) = self.eyes.pending_reject.take()
                && update.phase == ScanPhase::Completed
            {
                // The scan that finished may have been for other photos:
                // check the rest first (each photo is submitted only once).
                let unsent: Vec<i64> = ids
                    .iter()
                    .filter(|id| {
                        !self.eyes.reports.contains_key(id) && !self.eyes.submitted.contains(id)
                    })
                    .copied()
                    .collect();
                if !unsent.is_empty() && self.start_eye_scan(&unsent) {
                    self.eyes.pending_reject = Some(ids);
                } else {
                    self.auto_reject_closed_eyes(&ids);
                }
            } else if update.phase == ScanPhase::Completed && update.total > 0 {
                let closed = self.eyes.closed.len();
                let mut text = format!(
                    "Closed eyes in {} · checked {}",
                    plural(closed, "photo", "photos"),
                    copy::count(update.total)
                );
                if errors > 0 {
                    text.push_str(&format!(" · {} unreadable", copy::count(errors)));
                }
                self.announce(
                    text,
                    if errors > 0 {
                        Tone::Warning
                    } else {
                        Tone::Info
                    },
                );
            }
        }
        self.eyes.progress = Some(update);
        true
    }

    /// Something has to keep polling while the scan runs.
    pub(super) fn eyes_idle(&self) -> bool {
        self.eyes.job.is_none()
    }

    pub(super) fn eyes_command(&mut self, cmd: EyeCmd, cx: &mut gpui::Context<Self>) {
        match cmd {
            EyeCmd::Detect => {
                let ids = self.eye_scope_ids();
                if self.eyes.job.is_some() {
                    self.announce("Already detecting closed eyes", Tone::Info);
                } else if !self.start_eye_scan(&ids) {
                    self.announce(
                        if ids.is_empty() {
                            "No local photos to check in this view"
                        } else {
                            "Every photo in view is already checked"
                        },
                        Tone::Info,
                    );
                }
            }
            EyeCmd::Cancel => {
                if let Some(job) = &self.eyes.job {
                    job.cancel();
                }
                self.eyes.pending_reject = None;
            }
            EyeCmd::ToggleFilter => {
                let id = self.selected_id();
                self.eyes.only = !self.eyes.only;
                if self.eyes.only {
                    self.bursts_only = false;
                    self.label_filter = None;
                    self.duplicates_only = false;
                    let ids = self.eye_scope_ids();
                    self.start_eye_scan(&ids);
                }
                self.rebuild(id);
            }
            EyeCmd::AutoReject => {
                let ids = self.eye_scope_ids();
                // Photos that already failed once are not waited for again.
                let missing: Vec<i64> = ids
                    .iter()
                    .filter(|id| {
                        !self.eyes.reports.contains_key(id) && !self.eyes.submitted.contains(id)
                    })
                    .copied()
                    .collect();
                let waiting = self.eyes.job.is_some()
                    && ids.iter().any(|id| !self.eyes.reports.contains_key(id));
                if waiting || (!missing.is_empty() && self.start_eye_scan(&missing)) {
                    self.eyes.pending_reject = Some(ids);
                    self.announce(
                        "Checking eyes first · closed-eye frames are rejected when it finishes",
                        Tone::Info,
                    );
                } else {
                    self.auto_reject_closed_eyes(&ids);
                }
            }
            EyeCmd::Sensitivity(level) => {
                self.settings.eyes_sensitivity = level.as_str().into();
                self.save_settings();
                self.recompute_closed_eyes();
                if self.eyes.only {
                    self.rebuild(self.selected_id());
                }
            }
            // Preferences edits go through the draft (`preferences::Draft::edit`).
            EyeCmd::RequireBetterFrame(_) | EyeCmd::AutoDetect(_) => {}
        }
        cx.notify();
    }

    /// Rejects the undecided closed-eye frames among `ids` as one undoable
    /// decision. Never deletes, never changes a pick or an existing reject.
    fn auto_reject_closed_eyes(&mut self, ids: &[i64]) {
        let options = AutoRejectOptions {
            sensitivity: self.eye_sensitivity(),
            require_better_frame: self.settings.eyes_require_better_frame,
        };
        let frames: Vec<Frame> = ids
            .iter()
            .filter_map(|id| self.photo_index.get(id).map(|&i| &self.photos[i]))
            .map(|p| Frame {
                id: p.id,
                flag: p.flag,
                trashed: p.trashed,
                report: self.eyes.reports.get(&p.id),
            })
            .collect();
        let plan = eyes::plan_auto_reject(&frames, &self.groups, options);
        if plan.is_empty() {
            let text = if !options.require_better_frame {
                "No undecided photos with closed eyes"
            } else if self.groups.is_empty() {
                "Nothing rejected · turn on burst grouping to compare frames"
            } else {
                "Nothing rejected · no closed-eye frame has a better frame in its burst"
            };
            self.announce(text, Tone::Info);
            return;
        }
        let targets: HashSet<i64> = plan.iter().copied().collect();
        let before = self.decisions_for(&targets);
        let after: Vec<Decision> = before
            .iter()
            .map(|d| Decision {
                flag: Flag::Reject,
                ..*d
            })
            .collect();
        if self.apply_decisions(after.clone()) {
            self.history.push(before, after);
            self.rebuild_after_decisions(self.selected_id());
            self.announce_action(
                format!(
                    "Rejected {} with closed eyes · nothing deleted",
                    plural(plan.len(), "photo", "photos")
                ),
                Tone::Info,
                "Undo",
                Cmd::Undo,
                "⌘Z",
            );
        }
    }

    /// Breadcrumb chip for the smart filter.
    pub(super) fn eyes_constraint(&self) -> Option<culling::Constraint> {
        self.eyes.only.then(|| culling::Constraint {
            id: "chip-eyes",
            label: "Closed eyes".into(),
            dot: None,
            clear: Cmd::Eyes(EyeCmd::ToggleFilter),
        })
    }

    /// Empty-state copy while the "Closed eyes" filter shows nothing.
    pub(super) fn eyes_empty(&self, scope: &str) -> (String, String) {
        if let Some(progress) = self.eyes_progress_text() {
            return (
                "Looking for closed eyes…".into(),
                format!("{progress} · photos appear here as they are found"),
            );
        }
        (
            format!("No closed eyes in {scope}"),
            "Photos without faces are ignored. Raise the sensitivity in the Culling panel to include squints.".into(),
        )
    }

    /// Sidebar count: known once anything was analyzed.
    pub(super) fn eyes_count(&self) -> Option<usize> {
        (!self.eyes.reports.is_empty()).then_some(self.eyes.closed.len())
    }

    fn eyes_progress_text(&self) -> Option<String> {
        let p = self
            .eyes
            .progress
            .as_ref()
            .filter(|_| self.eyes.job.is_some())?;
        Some(format!(
            "Checking eyes · {} of {}",
            copy::count(p.processed),
            copy::count(p.total)
        ))
    }

    /// The Culling panel's Eyes section for photo `p`.
    pub(super) fn eyes_inspector(&self, p: &Photo, cx: &gpui::Context<Self>) -> Vec<AnyElement> {
        let sensitivity = self.eye_sensitivity();
        let mut out = vec![
            self.inspector_section("Eyes")
                .child(
                    div()
                        .id("eyes-sensitivity")
                        .flex()
                        .border_1()
                        .border_color(self.group_border())
                        .children(Sensitivity::ALL.map(|level| {
                            self.segment(
                                SharedString::from(format!("eyes-{}", level.as_str())),
                                &level.label()[..1],
                                Cmd::Eyes(EyeCmd::Sensitivity(level)),
                                level == sensitivity,
                                cx,
                            )
                            .h(px(ui::COMPACT_CONTROL_HEIGHT))
                            .px(px(space::SM))
                            .text_size(ui::font(ui::text::LABEL))
                        }))
                        .tooltip(self.tip(
                            "Closed-eye sensitivity · High also counts squints and half blinks",
                            "",
                        )),
                )
                .into_any_element(),
        ];
        let note = |text: String| {
            div()
                .py(px(space::XS))
                .text_color(self.muted())
                .child(text)
                .into_any_element()
        };
        match self.eyes.reports.get(&p.id) {
            Some(report) => {
                let judged: Vec<_> = report.faces.iter().filter(|f| f.judged()).collect();
                let ignored = report.faces.len() - judged.len();
                if judged.is_empty() {
                    out.push(note(if ignored == 0 {
                        "No faces · never auto-rejected".into()
                    } else {
                        format!(
                            "{} too small or turned to judge",
                            plural(ignored, "face", "faces")
                        )
                    }));
                }
                for (n, face) in judged.iter().enumerate() {
                    let confidence = face.closed_confidence();
                    let value = if face.is_closed(sensitivity) {
                        format!("Closed · {:.0}%", confidence * 100.)
                    } else {
                        format!("Open · {:.0}% closed", confidence * 100.)
                    };
                    out.push(self.metadata_row(&format!("Face {}", n + 1), value));
                }
                if ignored > 0 && !judged.is_empty() {
                    out.push(note(format!(
                        "{} too small or turned, ignored",
                        plural(ignored, "face", "faces")
                    )));
                }
            }
            None if p.is_remote() => out.push(note("Remote photo · not checked".into())),
            None => {}
        }
        if let Some(progress) = self.eyes_progress_text() {
            out.push(
                div()
                    .pt(px(space::XS))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(space::SM))
                    .child(div().text_color(self.muted()).child(progress))
                    .child(self.compact_button(
                        "eyes-cancel",
                        "Cancel",
                        "",
                        Cmd::Eyes(EyeCmd::Cancel),
                        false,
                        cx,
                    ))
                    .into_any_element(),
            );
        } else if !self.eyes.reports.contains_key(&p.id) && !p.is_remote() {
            out.push(
                div()
                    .pt(px(space::XS))
                    .flex()
                    .child(
                        self.compact_button(
                            "eyes-detect",
                            "Check eyes",
                            "",
                            Cmd::Eyes(EyeCmd::Detect),
                            false,
                            cx,
                        )
                        .tooltip(
                            self.tip("Find closed eyes in this view · runs on this computer", ""),
                        ),
                    )
                    .into_any_element(),
            );
        }
        let rule = if self.settings.eyes_require_better_frame {
            "Rejects undecided frames with closed eyes when the burst has a better frame · nothing is deleted"
        } else {
            "Rejects every undecided frame with closed eyes · nothing is deleted"
        };
        out.push(
            div()
                .pt(px(space::XS))
                .flex()
                .child(
                    self.compact_button(
                        "eyes-auto-reject",
                        "Auto-reject closed eyes",
                        "reject",
                        Cmd::Eyes(EyeCmd::AutoReject),
                        false,
                        cx,
                    )
                    .tooltip(self.tip(rule, "")),
                )
                .into_any_element(),
        );
        out
    }

    /// Preferences → Culling rows.
    pub(super) fn eyes_preference_rows(
        &self,
        window: &Window,
        cx: &gpui::Context<Self>,
    ) -> Vec<AnyElement> {
        let s = self.preference_settings();
        let level = Sensitivity::parse(&s.eyes_sensitivity);
        let sensitivity = self.pref_choices(
            "eyes-sensitivity-pref",
            Sensitivity::ALL.map(|l| {
                (
                    l.label().to_string(),
                    Cmd::Eyes(EyeCmd::Sensitivity(l)),
                    l == level,
                )
            }),
            false,
            window,
            cx,
        );
        let better = self.pref_choices(
            "eyes-better-frame",
            [
                (
                    "Better frame".to_string(),
                    Cmd::Eyes(EyeCmd::RequireBetterFrame(true)),
                    s.eyes_require_better_frame,
                ),
                (
                    "Always".to_string(),
                    Cmd::Eyes(EyeCmd::RequireBetterFrame(false)),
                    !s.eyes_require_better_frame,
                ),
            ],
            false,
            window,
            cx,
        );
        let auto = self.pref_choices(
            "eyes-auto-detect",
            [
                (
                    "On request".to_string(),
                    Cmd::Eyes(EyeCmd::AutoDetect(false)),
                    !s.eyes_auto_detect,
                ),
                (
                    "Automatic".to_string(),
                    Cmd::Eyes(EyeCmd::AutoDetect(true)),
                    s.eyes_auto_detect,
                ),
            ],
            false,
            window,
            cx,
        );
        vec![
            self.preference_row(
                "Closed eyes",
                "How readily a face counts as having closed eyes. High also catches squints and half blinks; photos without faces are ignored.",
                sensitivity,
            ),
            self.preference_row(
                "Auto-reject",
                "Better frame rejects a closed-eye frame only when its burst has a frame with fewer closed eyes. Rejects are never deleted and Undo restores them.",
                better,
            ),
            self.preference_row(
                "Eye detection",
                "Automatic checks new photos in the background. Detection runs on this computer and results are cached by file content.",
                auto,
            ),
        ]
    }
}

/// Applies a closed-eye preference to a Preferences draft.
pub(super) fn edit_preference(settings: &mut Settings, cmd: EyeCmd) -> bool {
    match cmd {
        EyeCmd::Sensitivity(level) => settings.eyes_sensitivity = level.as_str().into(),
        EyeCmd::RequireBetterFrame(on) => settings.eyes_require_better_frame = on,
        EyeCmd::AutoDetect(on) => settings.eyes_auto_detect = on,
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    // The glob above brings in `gpui::test`; the built-in attribute wins.
    use core::prelude::v1::test;

    #[test]
    fn closed_eye_preferences_edit_only_the_draft_on_the_culling_tab() {
        let active = Settings::default();
        assert_eq!(active.eyes_sensitivity, "medium");
        assert!(active.eyes_require_better_frame && !active.eyes_auto_detect);
        let mut draft = preferences::Draft::new(&active, &[]);
        for cmd in [
            EyeCmd::Sensitivity(Sensitivity::High),
            EyeCmd::RequireBetterFrame(false),
            EyeCmd::AutoDetect(true),
        ] {
            assert!(draft.edit(&Cmd::Eyes(cmd), None));
        }
        // Actions are not preferences: they fall through to the workspace.
        assert!(!draft.edit(&Cmd::Eyes(EyeCmd::Detect), None));
        assert!(!draft.edit(&Cmd::Eyes(EyeCmd::AutoReject), None));
        let keys = draft.changed_keys();
        assert_eq!(keys.len(), 3, "{keys:?}");
        for key in keys {
            assert!(
                preferences::section_for(&key) == PreferencesSection::Culling,
                "{key}"
            );
        }
        assert_eq!(draft.settings.eyes_sensitivity, "high");
        assert_eq!(active, Settings::default());
    }
}
