//! Closed-eye detection in the desktop: a background scan with progress, the
//! closed-eye badges, the Culling panel's Eyes section and the
//! undoable, burst-aware auto-reject. Analysis itself is `shadowroom::eyes`.
use super::*;
use shadowroom::eyes::{
    self, AutoRejectOptions, EyeReport, Frame, Sensitivity,
    scan::{EyeJob, EyeScanState, EyeTarget},
};

/// The photo paints before the inspector. GPUI hit-tests the whole frame
/// after prepaint, so a row can identify its face without storing a hover
/// across photos, scroll positions or changes to the inspector.
struct FaceHit {
    hitbox: HitboxId,
    bbox: [f32; 4],
}

#[derive(Clone)]
pub(super) struct FaceOutline {
    rows: Rc<RefCell<Vec<FaceHit>>>,
    accent: Hsla,
}

/// Detection coordinates are fractions of the already oriented image.
/// Clip detector overshoot to the photo. The pane clips any zoom overflow.
fn face_bounds(image: Bounds<Pixels>, [x, y, w, h]: [f32; 4]) -> Option<Bounds<Pixels>> {
    if ![x, y, w, h].iter().all(|v| v.is_finite()) || w <= 0. || h <= 0. {
        return None;
    }
    let (left, top) = (x.max(0.), y.max(0.));
    let (right, bottom) = ((x + w).min(1.), (y + h).min(1.));
    if right <= left || bottom <= top || image.size.width <= px(0.) || image.size.height <= px(0.) {
        return None;
    }
    Some(Bounds::new(
        point(
            image.origin.x + image.size.width * left,
            image.origin.y + image.size.height * top,
        ),
        size(
            image.size.width * (right - left),
            image.size.height * (bottom - top),
        ),
    ))
}

impl FaceOutline {
    pub(super) fn paint(&self, image: Bounds<Pixels>, window: &mut Window) {
        let rows = self.rows.borrow();
        let Some(bounds) = rows
            .iter()
            .find(|row| row.hitbox.is_hovered(window))
            .and_then(|row| face_bounds(image, row.bbox))
        else {
            return;
        };
        // A dark keyline keeps the outline legible against a bright backdrop.
        // Draw outwards so even a small face stays unobstructed.
        window.paint_quad(
            outline(bounds.dilate(px(3.)), black(), BorderStyle::Solid).border_widths(px(3.)),
        );
        window.paint_quad(
            outline(bounds.dilate(px(2.)), self.accent, BorderStyle::Solid).border_widths(px(2.)),
        );
    }

    /// Catalog and Survey already size the frame to the contained photo.
    pub(super) fn layer(self) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| self.paint(bounds, window),
        )
        .absolute()
        .inset_0()
        .size_full()
    }
}

/// Closed-eye commands, carried as `Cmd::Eyes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EyeCmd {
    /// Analyze the photos in view that have no result yet.
    Detect,
    Cancel,
    /// Check for blinks or hide their badges without changing membership.
    ToggleBadges,
    /// Reject undecided closed-eye frames in view; one Undo step.
    AutoReject,
    /// A selection action may never fall back to the whole view.
    AutoRejectSelection,
    Sensitivity(Sensitivity),
    /// Preferences: auto-reject only with a better frame in the burst.
    RequireBetterFrame(bool),
    /// Preferences: analyze new photos without being asked.
    AutoDetect(bool),
}

/// Snapshot the requested photos and rule. A background eye check can
/// finish after the photographer has moved to a different selection.
struct PendingReject {
    ids: Vec<i64>,
    missing: HashSet<i64>,
    options: AutoRejectOptions,
}

#[derive(Default)]
pub(super) struct State {
    face_rows: Rc<RefCell<Vec<FaceHit>>>,
    /// Reports by photo id for this session; the durable cache is on disk.
    pub reports: HashMap<i64, EyeReport>,
    /// Photos whose eyes are closed at the current sensitivity.
    pub closed: HashSet<i64>,
    /// A display preference, independent of the filters and the scan.
    pub badges: bool,
    /// Counts in the current view. Updated in the existing filter pass and
    /// as individual reports arrive, never by walking the catalog on paint.
    pub visible_checked: usize,
    pub visible_closed: usize,
    /// Only photos in this scan count toward its completion notice.
    job_ids: Vec<i64>,
    /// The filtered order and half-open range last sent to the workers.
    priority: Option<(u64, usize, usize)>,
    auto_enabled: bool,
    pub auto_pending: bool,
    job: Option<EyeJob>,
    /// Last progress update (its results already merged).
    pub progress: Option<EyeScanState>,
    next_id: u64,
    cache: Option<PathBuf>,
    /// Auto-reject asked for while these photos were still being analyzed.
    pending_reject: Option<PendingReject>,
    /// Photos already submitted this session (automatic detection never
    /// resubmits a photo that failed).
    submitted: HashSet<i64>,
    /// The sensitivity `closed` was computed at (Preferences can change it).
    applied: Option<Sensitivity>,
}
impl State {
    pub(super) fn begin_frame(&self) {
        self.face_rows.borrow_mut().clear();
    }

    pub fn new(cache_dir: &Path) -> Self {
        Self {
            cache: Some(cache_dir.join("eyes.sqlite3")),
            ..Default::default()
        }
    }

    pub fn has_badge(&self, id: i64) -> bool {
        self.badges && self.closed.contains(&id)
    }

    /// Entering an unchecked folder leaves the control ready to start a check.
    fn badges_active(&self) -> bool {
        self.badges && (self.visible_checked > 0 || self.job.is_some())
    }

    fn record(&mut self, id: i64, report: EyeReport, sensitivity: Sensitivity, visible: bool) {
        if let Some(request) = &mut self.pending_reject {
            request.missing.remove(&id);
        }
        let closed = report.verdict(sensitivity).has_closed();
        let changed = if closed {
            self.closed.insert(id)
        } else {
            self.closed.remove(&id)
        };
        let first = self.reports.insert(id, report).is_none();
        if visible {
            self.visible_checked += usize::from(first);
            if changed {
                if closed {
                    self.visible_closed += 1;
                } else {
                    self.visible_closed -= 1;
                }
            }
        }
    }
}

impl Workspace {
    pub(super) fn face_outline(&self, photo_id: i64) -> Option<FaceOutline> {
        if self.docks.inspector <= 0.
            || self.inspector_info
            || self.multi.len() > 1
            || self.top_overlay().is_some()
            || self.review_photo()?.id != photo_id
            || self.eyes.reports.get(&photo_id)?.faces.is_empty()
        {
            return None;
        }
        Some(FaceOutline {
            rows: self.eyes.face_rows.clone(),
            accent: self.scrim_accent(),
        })
    }

    fn eye_face_row(&self, number: usize, face: &eyes::FaceEyes, value: String) -> AnyElement {
        let bbox = face.bbox;
        let rows = self.eyes.face_rows.clone();
        div()
            .relative()
            .hover(|style| style.bg(self.hover_bg()))
            .child(self.metadata_row(&format!("Face {number}"), value))
            .child(
                canvas(
                    move |bounds, window, _| {
                        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal).id;
                        rows.borrow_mut().push(FaceHit { hitbox, bbox });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .into_any_element()
    }

    pub(super) fn eye_sensitivity(&self) -> Sensitivity {
        Sensitivity::parse(&self.settings.eyes_sensitivity)
    }

    /// Never auto-reject a photo hidden by a camera or collection filter.
    fn eye_scope_ids(&self) -> Vec<i64> {
        self.filtered
            .iter()
            .map(|&i| &self.photos[i])
            .filter(|p| !p.trashed && !p.is_remote())
            .map(|p| p.id)
            .collect()
    }

    /// A filmstrip selection takes precedence over a Catalog batch opened
    /// in Review. A saved selection behind a full-folder view is inactive.
    pub(super) fn eye_batch_count(&self) -> Option<usize> {
        if self.multi.len() > 1 || (self.mode != ViewMode::Grid && !self.multi.is_empty()) {
            Some(self.multi.len())
        } else if self.mode != ViewMode::Grid
            && self.review_folder == self.scope
            && self.review_subset.is_some()
        {
            Some(self.filtered.len())
        } else {
            None
        }
    }

    fn request_eye_reject(&mut self, selection: bool) {
        if self.eyes.pending_reject.is_some() {
            self.announce(
                "An auto-reject is already pending · Cancel to stop it",
                Tone::Warning,
            );
            return;
        }
        if selection != self.eye_batch_count().is_some() {
            self.announce(
                "Selection changed · check the selection and try again",
                Tone::Warning,
            );
            return;
        }
        let ids = if selection && !self.multi.is_empty() {
            self.multi
                .iter()
                .filter_map(|&id| {
                    let position = self.visible_position(id)?;
                    let p = &self.photos[self.filtered[position]];
                    (!p.trashed && !p.is_remote()).then_some(id)
                })
                .collect()
        } else {
            // A Review subset is already intersected with the active filters.
            self.eye_scope_ids()
        };
        if ids.is_empty() {
            self.announce("No local photos to check", Tone::Info);
            return;
        }
        let request = PendingReject {
            missing: ids
                .iter()
                .copied()
                .filter(|id| !self.eyes.reports.contains_key(id))
                .collect(),
            ids,
            options: AutoRejectOptions {
                sensitivity: self.eye_sensitivity(),
                require_better_frame: self.settings.eyes_require_better_frame,
            },
        };
        if request.missing.is_empty() {
            self.auto_reject_closed_eyes(request);
            return;
        }
        if let Some(job) = &self.eyes.job {
            if selection {
                // Let this batch finish without waiting for an automatic
                // scan of the rest of the library.
                job.prioritize(&request.ids);
            }
        } else if !self.start_eye_scan(&request.ids) {
            return;
        }
        self.announce(
            format!(
                "Checking eyes for auto-reject · {}",
                plural(request.ids.len(), "photo", "photos")
            ),
            Tone::Info,
        );
        self.eyes.pending_reject = Some(request);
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
        self.eyes.visible_closed = self
            .eyes
            .closed
            .iter()
            .filter(|&&id| self.visible_position(id).is_some())
            .count();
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
        let job_ids = targets.iter().map(|t| t.id).collect::<Vec<_>>();
        self.eyes.next_id += 1;
        let threads = eyes::scan::default_threads();
        match EyeJob::start(self.eyes.next_id, targets, self.eyes.cache.clone(), threads) {
            Ok(job) => {
                self.eyes.submitted.extend(job_ids.iter().copied());
                self.eyes.job_ids = job_ids;
                self.eyes.progress = None;
                self.eyes.job = Some(job);
                self.eyes.priority = None;
                self.prioritize_eye_scan();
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

    fn prioritize_eye_scan(&mut self) {
        let Some(job) = &self.eyes.job else { return };
        if self.import_ui.open {
            return;
        }
        let (start, end) = self
            .grid_window()
            .unwrap_or((self.selected, self.selected + 1));
        let priority = (self.decision_epoch, start, end);
        if self.eyes.priority == Some(priority) {
            return;
        }
        let ids: Vec<_> = self
            .filtered
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .map(|&i| self.photos[i].id)
            .collect();
        if job.prioritize(&ids) {
            self.eyes.priority = Some(priority);
        }
    }

    /// Merges finished reports and progress; true when the view should redraw.
    pub(super) fn poll_eyes(&mut self) -> bool {
        let mut dirty = false;
        if !self.eyes.reports.is_empty() && self.eyes.applied != Some(self.eye_sensitivity()) {
            self.recompute_closed_eyes();
            dirty = true;
        }
        if self.eyes.auto_enabled != self.settings.eyes_auto_detect {
            self.eyes.auto_enabled = self.settings.eyes_auto_detect;
            if self.eyes.auto_enabled {
                self.eyes.auto_pending = true;
                self.eyes.badges = true;
                dirty = true;
            }
        }
        if self.eyes.job.is_none() && self.eyes.auto_enabled && self.eyes.auto_pending {
            self.eyes.auto_pending = false;
            let ids: Vec<i64> = self
                .photos
                .iter()
                .filter(|p| !p.trashed && !p.is_remote() && !self.eyes.submitted.contains(&p.id))
                .map(|p| p.id)
                .collect();
            self.start_eye_scan(&ids);
        }
        self.prioritize_eye_scan();
        let Some(mut update) = self.eyes.job.as_ref().and_then(EyeJob::take_update) else {
            return dirty;
        };
        let sensitivity = self.eye_sensitivity();
        self.eyes.applied = Some(sensitivity);
        for (id, report) in update.results.drain(..) {
            let visible = self.visible_position(id).is_some();
            self.eyes.record(id, report, sensitivity, visible);
        }
        let finished = !update.phase.is_active();
        if finished {
            self.eyes.job = None;
            let completed_ids = std::mem::take(&mut self.eyes.job_ids);
            let errors = update.errors.len() + update.errors_omitted;
            if let Some(mut request) = self.eyes.pending_reject.take()
                && update.phase == ScanPhase::Completed
            {
                // Don't resubmit unreadable files in a loop. An explicit
                // new action can retry a failed or previously cancelled scan.
                for id in &completed_ids {
                    request.missing.remove(id);
                }
                let unsent: Vec<_> = request.missing.iter().copied().collect();
                if !unsent.is_empty() && self.start_eye_scan(&unsent) {
                    self.eyes.pending_reject = Some(request);
                } else {
                    self.auto_reject_closed_eyes(request);
                }
            } else if update.phase == ScanPhase::Completed && update.total > 0 {
                let closed = completed_ids
                    .iter()
                    .filter(|id| self.eyes.closed.contains(id))
                    .count();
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
        } else if self
            .eyes
            .pending_reject
            .as_ref()
            .is_some_and(|r| r.missing.is_empty())
            && let Some(request) = self.eyes.pending_reject.take()
        {
            self.auto_reject_closed_eyes(request);
        }
        // A follow-up scan started above has its own progress and total.
        if !finished || self.eyes.job.is_none() {
            self.eyes.progress = Some(update);
        }
        true
    }

    /// Something has to keep polling while the scan runs.
    pub(super) fn eyes_idle(&self) -> bool {
        self.eyes.job.is_none()
    }

    pub(super) fn eyes_command(&mut self, cmd: EyeCmd, cx: &mut gpui::Context<Self>) {
        match cmd {
            EyeCmd::Detect => {
                self.eyes.badges = true;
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
            EyeCmd::ToggleBadges => {
                if self.eyes.badges_active() {
                    self.eyes.badges = false;
                } else if self.eyes.job.is_some()
                    || (self.eyes.visible_checked > 0
                        && self.eyes.visible_checked == self.filtered.len())
                {
                    self.eyes.badges = true;
                } else {
                    self.eyes_command(EyeCmd::Detect, cx);
                    return;
                }
            }
            EyeCmd::AutoReject => self.request_eye_reject(false),
            EyeCmd::AutoRejectSelection => self.request_eye_reject(true),
            EyeCmd::Sensitivity(level) => {
                self.settings.eyes_sensitivity = level.as_str().into();
                self.save_settings();
                self.recompute_closed_eyes();
            }
            // Preferences edits go through the draft (`preferences::Draft::edit`).
            EyeCmd::RequireBetterFrame(_) | EyeCmd::AutoDetect(_) => {}
        }
        cx.notify();
    }

    /// Rejects the undecided closed-eye frames among `ids` as one undoable
    /// decision. Never deletes, never changes a pick or an existing reject.
    fn auto_reject_closed_eyes(&mut self, request: PendingReject) {
        let PendingReject { ids, options, .. } = request;
        let frames: Vec<Frame> = ids
            .iter()
            .filter_map(|id| self.photo_index.get(id).map(|&i| &self.photos[i]))
            .filter(|p| !p.is_remote())
            .map(|p| Frame {
                id: p.id,
                flag: p.flag,
                trashed: p.trashed,
                report: self.eyes.reports.get(&p.id),
            })
            .collect();
        let groups = frames
            .iter()
            .filter_map(|frame| Some((frame.id, self.group_of(frame.id)?)))
            .collect();
        let plan = eyes::plan_auto_reject_indexed(&frames, &groups, options);
        if plan.is_empty() {
            let text = if !options.require_better_frame {
                "No undecided photos with closed eyes"
            } else if self.groups.is_empty() {
                "Nothing rejected · turn on grouping or choose Always in Culling preferences"
            } else {
                "Nothing rejected · no better frame from the same burst among these photos"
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

    fn eyes_progress_text(&self) -> Option<String> {
        let p = self
            .eyes
            .progress
            .as_ref()
            .filter(|_| self.eyes.job.is_some())?;
        Some(format!(
            "Checking {} of {}",
            copy::count(p.processed),
            copy::count(p.total)
        ))
    }

    /// The Culling panel's view controls also work during a multi-selection.
    pub(super) fn eyes_inspector(
        &self,
        photo: Option<&Photo>,
        cx: &gpui::Context<Self>,
    ) -> Vec<AnyElement> {
        let sensitivity = self.eye_sensitivity();
        let active = self.eyes.badges_active();
        let tip = if active {
            "Hide blink badges and keep the eye check results"
        } else {
            "Check eyes in this view and mark possible blinks without hiding photos"
        };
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
            div()
                .pt(px(space::XS))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(space::XS))
                .child(
                    self.compact_toggle(
                        "eyes-badges",
                        "Closed-eye badges",
                        if active { "selected" } else { "select" },
                        Cmd::Eyes(EyeCmd::ToggleBadges),
                        active,
                        cx,
                    )
                    .text_size(ui::font(ui::text::LABEL))
                    .tooltip(self.tip(tip, "")),
                )
                .when(self.eyes.visible_checked > 0, |row| {
                    let closed = self.eyes.visible_closed;
                    row.child(
                        div()
                            .id("eyes-count")
                            .text_size(ui::font(ui::text::LABEL))
                            .text_color(self.muted())
                            .child(copy::count(closed))
                            .tooltip(self.tip(
                                &format!(
                                    "{} in this view · {} checked",
                                    copy::plural(closed, "possible blink", "possible blinks"),
                                    copy::count(self.eyes.visible_checked)
                                ),
                                "",
                            )),
                    )
                })
                .into_any_element(),
        ];
        if let Some(progress) = self.eyes_progress_text() {
            out.push(
                div()
                    .pt(px(space::XS))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(space::SM))
                    .child(
                        div()
                            .max_w_full()
                            .whitespace_normal()
                            .text_color(self.muted())
                            .child(progress),
                    )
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
        }
        // A batch has no single face report. Its button can only act on
        // the selected frames, even if the selection changes before click.
        let Some(p) = photo else {
            out.push(self.eye_reject_button(cx));
            return out;
        };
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
                    out.push(self.eye_face_row(n + 1, face, value));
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
        if self.eyes_idle() && !self.eyes.reports.contains_key(&p.id) && !p.is_remote() {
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
        out.push(self.eye_reject_button(cx));
        out
    }

    fn eye_reject_button(&self, cx: &gpui::Context<Self>) -> AnyElement {
        let (label, command, scope) = if let Some(count) = self.eye_batch_count() {
            (
                format!("Auto-reject closed eyes · {} selected", copy::count(count)),
                EyeCmd::AutoRejectSelection,
                "in this selection",
            )
        } else {
            (
                "Auto-reject closed eyes".into(),
                EyeCmd::AutoReject,
                "in this view",
            )
        };
        let rule = if self.settings.eyes_require_better_frame {
            format!(
                "Reject undecided blinks only if a better photo from the same burst is {scope} · undoable"
            )
        } else {
            format!("Reject undecided blinks {scope} · picks stay safe · undoable")
        };
        div()
            .pt(px(space::XS))
            .flex()
            .child(
                self.compact_button(
                    "eyes-auto-reject",
                    "",
                    "reject",
                    Cmd::Eyes(command),
                    false,
                    cx,
                )
                .w_auto()
                .max_w_full()
                .px(px(space::SM))
                .h_auto()
                .min_h(px(ui::COMPACT_CONTROL_HEIGHT))
                .child(div().min_w(px(0.)).whitespace_normal().child(label))
                .tooltip(self.tip(&rule, "")),
            )
            .into_any_element()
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
                "Better frame requires a photo with fewer closed eyes from the same burst in your selection or view. Always flags every undecided blink. Undo restores the batch.",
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
    fn outlines_follow_the_painted_image_even_when_panned_and_zoomed() {
        let rect = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let fit = rect(100., 40., 800., 400.);
        let bbox = [0.25, 0.5, 0.125, 0.25];
        assert_eq!(face_bounds(fit, bbox), Some(rect(300., 240., 100., 100.)));
        let zoomed = rect(-600., -200., 3200., 1600.);
        assert_eq!(
            face_bounds(zoomed, bbox),
            Some(rect(200., 600., 400., 400.))
        );
        assert_eq!(
            face_bounds(fit, [-0.125, 0.75, 0.25, 0.5]),
            Some(rect(100., 340., 100., 100.))
        );
        assert!(face_bounds(fit, [1.1, 0., 0.1, 0.2]).is_none());
        assert!(face_bounds(fit, [0., 0., 0., 0.2]).is_none());
        assert!(face_bounds(fit, [0., f32::NAN, 0.1, 0.2]).is_none());
    }

    #[test]
    fn pending_batch_waits_only_for_requested_results_and_keeps_its_rule() {
        let mut state = State {
            pending_reject: Some(PendingReject {
                ids: vec![5, 7],
                missing: HashSet::from([5, 7]),
                options: AutoRejectOptions {
                    sensitivity: Sensitivity::Low,
                    require_better_frame: true,
                },
            }),
            ..State::default()
        };
        for id in [3, 5, 5] {
            state.record(id, EyeReport::default(), Sensitivity::High, true);
        }
        assert_eq!(
            state.pending_reject.as_ref().unwrap().missing,
            HashSet::from([7])
        );
        state.record(7, EyeReport::default(), Sensitivity::High, false);
        let pending = state.pending_reject.unwrap();
        assert!(pending.missing.is_empty());
        assert_eq!(pending.ids, [5, 7]);
        assert_eq!(pending.options.sensitivity, Sensitivity::Low);
    }

    #[test]
    fn badge_updates_only_touch_the_reported_photos_and_keep_other_results() {
        let mut state = State {
            badges: true,
            ..State::default()
        };
        let face = eyes::FaceEyes {
            bbox: [0., 0., 0.5, 0.5],
            detection: 1.,
            presence: 1.,
            ear: [0.10, 0.10],
            yaw: 0.,
            eye_distance: 60.,
        };
        let report = |face| EyeReport {
            faces: vec![face],
            ..EyeReport::default()
        };
        let sensitivity = Sensitivity::Medium;
        state.record(5, report(face.clone()), sensitivity, true);
        state.record(6, report(face.clone()), sensitivity, false);
        state.record(
            7,
            report(eyes::FaceEyes {
                eye_distance: 5.,
                ..face
            }),
            sensitivity,
            true,
        );
        state.record(8, EyeReport::default(), sensitivity, true);
        assert_eq!((state.visible_checked, state.visible_closed), (3, 1));
        assert!(state.badges_active());
        assert!(state.has_badge(5) && state.has_badge(6));
        assert!(!state.has_badge(7) && !state.has_badge(8));
        state.badges = false;
        assert!(!state.badges_active());
        assert!(!state.has_badge(5));
        assert!(state.closed.contains(&5));
        state.record(5, EyeReport::default(), sensitivity, true);
        assert_eq!((state.visible_checked, state.visible_closed), (3, 0));
        assert_eq!(state.reports.len(), 4);
    }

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
        assert!(!draft.edit(&Cmd::Eyes(EyeCmd::AutoRejectSelection), None));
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
