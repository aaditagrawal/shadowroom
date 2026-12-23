//! Optional full-content check. The read-only worker owns a frozen scan and
//! never gets the user's selection, a write connection or an import command.
use super::*;
use shadowroom::duplicates::import::{Progress as CheckProgress, Report, SkippedCopy, check};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

struct Job {
    stop: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<CheckProgress>>>,
    worker: JoinHandle<Result<Results, String>>,
}

struct Row {
    id: usize,
    exact: bool,
    detail: SharedString,
}

struct Results {
    rows: Vec<Row>,
    // One lookup serves the tile badge and the New filter. False means Review.
    badges: HashMap<usize, bool>,
    matches: usize,
    checked: usize,
    // Sorted by library path on the worker. Only visible rows format paths.
    skipped: Vec<(PathBuf, SkippedCopy)>,
    bytes: u64,
}

impl Results {
    fn exact(&self, id: usize) -> bool {
        self.badges.get(&id) == Some(&true)
    }

    fn new(scan: &Scan, mut report: Report) -> Self {
        // Format once on the worker. Put cases needing attention first, and
        // keep the photographer's scan order inside both groups.
        let mut rows = Vec::with_capacity(report.uncertain.len() + report.matches.len());
        for group in &scan.groups {
            if let Some(reason) = report.uncertain.remove(&group.id) {
                rows.push(Row {
                    id: group.id,
                    exact: false,
                    detail: reason.into(),
                });
            }
        }
        let uncertain = rows.len();
        for group in &scan.groups {
            if group.kind != "video"
                && let Some(path) = report.matches.remove(&group.id)
            {
                rows.push(Row {
                    id: group.id,
                    exact: true,
                    detail: path.display().to_string().into(),
                });
            }
        }
        Self {
            matches: rows.len() - uncertain,
            badges: rows.iter().map(|r| (r.id, r.exact)).collect(),
            rows,
            checked: report.checked,
            bytes: report.bytes_read,
            skipped: report.skipped.into_iter().collect(),
        }
    }
}

#[derive(Default)]
struct SkippedView {
    cursor: usize,
    scroll: UniformListScrollHandle,
}

#[derive(Default)]
pub(super) struct DeepCheck {
    job: Option<Job>,
    progress: CheckProgress,
    results: Option<Results>,
    error: Option<String>,
    pub(super) viewing: bool,
    cursor: usize,
    scroll: UniformListScrollHandle,
    skipped_view: Option<SkippedView>,
    pub(super) undo: Vec<usize>,
    selected_matches: usize,
}

impl Drop for DeepCheck {
    fn drop(&mut self) {
        self.reset();
        if let Some(job) = self.job.take() {
            let _ = job.worker.join();
        }
    }
}

impl DeepCheck {
    /// Navigate away without cancelling a running check or losing its results.
    pub(super) fn hide_report(&mut self) -> bool {
        self.skipped_view = None;
        if self.viewing && self.results.is_some() {
            self.error = None;
        }
        std::mem::take(&mut self.viewing)
    }

    pub(super) fn reset(&mut self) {
        self.cancel();
        self.results = None;
        self.undo.clear();
        self.selected_matches = 0;
    }

    fn cancel(&mut self) {
        // Cancellation is latched before a replacement scan can reuse group
        // numbers. Reap the worker on a later tick, never wait on the UI thread.
        if let Some(job) = &self.job {
            job.stop.store(true, Ordering::Release);
        }
        self.viewing = false;
        self.skipped_view = None;
        self.error = None;
        self.cursor = 0;
        self.progress = CheckProgress::default();
    }

    pub(super) fn running(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|j| !j.stop.load(Ordering::Acquire))
    }

    // The grid keeps the last successful result until its replacement is
    // complete. Suppress actions on that older report in the progress view.
    fn current_results(&self) -> Option<&Results> {
        if self.running() || self.error.is_some() {
            return None;
        }
        self.results.as_ref()
    }

    pub(super) fn status(&self) -> Value {
        let results = self.current_results();
        json!({
            "open": self.viewing,
            "running": self.running(),
            "complete": results.is_some(),
            "error": self.error,
            "matched": results.map_or(0, |r| r.matches),
            "uncertain": results.map_or(0, |r| r.rows.len() - r.matches),
            "unavailable": results.map_or(0, |r| r.skipped.len()),
            "skipped_cursor": self.skipped_view.as_ref().map(|v| v.cursor),
            "checked": results.map_or(self.progress.checked, |r| r.checked),
            "bytes_read": results.map_or(self.progress.bytes_read, |r| r.bytes),
            "undo": self.undo.len(),
        })
    }

    pub(super) fn badge(&self, id: usize) -> Option<&'static str> {
        Some(if *self.results.as_ref()?.badges.get(&id)? {
            "Exact match"
        } else {
            "Review"
        })
    }

    pub(super) fn exact(&self, id: usize) -> bool {
        self.results.as_ref().is_some_and(|r| r.exact(id))
    }

    /// The groups for which [`Self::exact`] holds.
    pub(super) fn exact_ids(&self) -> impl Iterator<Item = usize> + '_ {
        let badges = self.results.iter().flat_map(|r| &r.badges);
        badges.filter(|(_, exact)| **exact).map(|(&id, _)| id)
    }

    /// A commit or history refresh supersedes the evidence for just these
    /// groups. Compact once after the entire batch, even for a full card.
    pub(super) fn forget(&mut self, id: usize) -> bool {
        self.results
            .as_mut()
            .and_then(|r| r.badges.remove(&id))
            .unwrap_or(false)
    }

    pub(super) fn history_changed(&mut self) {
        self.cancel();
        self.undo.clear();
        let Some(r) = &mut self.results else {
            return;
        };
        if r.badges.is_empty() {
            self.results = None;
        } else if r.rows.len() != r.badges.len() {
            r.rows.retain(|row| r.badges.contains_key(&row.id));
            r.matches = r.rows.iter().filter(|row| row.exact).count();
        }
    }

    // Only count on entry, completion and bulk changes. A held arrow or
    // background preview completion must not rescan thousands of results.
    fn recount(&mut self, selected: &HashSet<usize>) {
        self.selected_matches = self.results.as_ref().map_or(0, |report| {
            report
                .rows
                .iter()
                .filter(|r| r.exact && selected.contains(&r.id))
                .count()
        });
    }

    fn start(&mut self, scan: Arc<Scan>, database: PathBuf) {
        if self.job.is_some() {
            return;
        }
        self.cancel();
        self.viewing = true;
        self.scroll = UniformListScrollHandle::new();
        let stop = Arc::new(AtomicBool::new(false));
        let latest = Arc::new(Mutex::new(None));
        let token = stop.clone();
        let update = latest.clone();
        let worker = thread::Builder::new()
            .name("import-deep-check".into())
            .spawn(move || {
                check(&scan, &database, &token, |progress| {
                    *update.lock().unwrap_or_else(|p| p.into_inner()) = Some(progress);
                })
                .map(|report| Results::new(&scan, report))
                .map_err(|err| format!("{err:#}"))
            });
        match worker {
            Ok(worker) => {
                self.job = Some(Job {
                    stop,
                    latest,
                    worker,
                })
            }
            Err(err) => self.error = Some(format!("Cannot start Deep Check. {err}")),
        }
    }

    fn poll(&mut self) -> (bool, Option<Results>) {
        let Some(job) = &self.job else {
            return (false, None);
        };
        if !job.worker.is_finished() {
            if self.running()
                && let Ok(mut latest) = job.latest.try_lock()
                && let Some(p) = latest.take()
            {
                self.progress = p;
                return (self.viewing, None);
            }
            return (false, None);
        }
        let job = self.job.take().unwrap();
        let outcome = job.worker.join();
        if !job.stop.load(Ordering::Acquire) {
            match outcome {
                Ok(Ok(report)) => return (true, Some(report)),
                Ok(Err(err)) => self.error = Some(err),
                Err(_) => {
                    self.error = Some("Deep Check stopped unexpectedly. Please retry.".into())
                }
            }
        }
        (true, None)
    }

    fn toggle_skipped(&mut self) {
        if self.skipped_view.take().is_none()
            && self.viewing
            && self
                .current_results()
                .is_some_and(|r| !r.skipped.is_empty())
        {
            self.skipped_view = Some(SkippedView::default());
        }
    }

    fn navigate(&mut self, key: &str) {
        let Some(results) = self.current_results() else {
            return;
        };
        let count = if self.skipped_view.is_some() {
            results.skipped.len()
        } else {
            results.rows.len()
        };
        let (cursor, scroll) = match &mut self.skipped_view {
            Some(skipped) => (&mut skipped.cursor, &skipped.scroll),
            None => (&mut self.cursor, &self.scroll),
        };
        if let Some(end) = count.checked_sub(1) {
            *cursor = match key {
                "home" => 0,
                "end" => end,
                "up" => cursor.saturating_sub(1),
                "down" => (*cursor + 1).min(end),
                "pageup" => cursor.saturating_sub(8),
                "pagedown" => (*cursor + 8).min(end),
                _ => return,
            };
            scroll.scroll_to_item(*cursor, ScrollStrategy::Center);
        }
    }
}

impl ImportUi {
    pub(in crate::desktop) fn cancel_deep_check(&mut self) {
        self.deep.cancel();
    }
    pub(in crate::desktop) fn leave_deep_check(&mut self) -> bool {
        if self.deep.skipped_view.take().is_some() {
            return true;
        }
        self.deep.hide_report()
    }

    pub(super) fn poll_deep_check(&mut self) -> bool {
        let (changed, report) = self.deep.poll();
        if let Some(report) = report {
            self.apply_deep_results(report);
        }
        changed
    }

    fn apply_deep_results(&mut self, report: Results) {
        // Quick and exact matches can overlap. Compare membership, not just
        // counts: a second check can replace one match with another.
        let mut new_count = 0;
        let mut membership_changed = false;
        for group in &self.items {
            if group.seen.is_none() {
                let exact = report.exact(group.id);
                new_count += usize::from(!exact);
                membership_changed |= self.deep.exact(group.id) != exact;
            }
        }
        self.new_count = new_count;
        // Deep Check never classifies videos, so new_videos is unchanged.
        self.deep.skipped_view = None;
        self.deep.results = Some(report);
        self.deep.undo.clear();
        self.deep.recount(&self.selected);
        if membership_changed && self.new_only && self.media != ImportMedia::Videos {
            // Hidden checks stay intact for All. Retire the old plan before
            // the tick can accept or queue a preview for the wrong groups.
            self.apply_filters();
        }
    }

    fn can_check_photos(&self) -> bool {
        self.scan.is_some()
            && !self.scanning()
            && self.items.len() > self.video_count
            && !self.job_here()
            && !self.queued(&self.source)
            && !self.start_when_planned
    }

    /// Only the explicit button changes checks. Leave unrelated photos,
    /// earlier manual exclusions, videos and all uncertain groups untouched.
    fn uncheck_matches(&mut self, undo: bool) {
        if self.deep.skipped_view.is_some() {
            return;
        }
        let Some(report) = self.deep.current_results() else {
            return;
        };
        let ids = if undo {
            std::mem::take(&mut self.deep.undo)
        } else {
            report
                .rows
                .iter()
                .filter(|row| row.exact && self.selected.contains(&row.id))
                .map(|row| row.id)
                .collect()
        };
        if ids.is_empty() {
            return;
        }
        // Checks change, but the filtered grid and session boundaries stay
        // the same. Hidden matches have no visible counters to adjust.
        for &id in &ids {
            if let Some(&index) = self.lookup.get(&id) {
                self.set_checked(index, undo);
            }
        }
        self.clear_highlight_range();
        self.dismiss_confirmation();
        self.changed();
        if !undo {
            self.deep.undo = ids;
        }
        self.deep.recount(&self.selected);
    }
}

impl Workspace {
    pub(super) fn deep_action(&mut self, action: &str) {
        let page = &mut self.import_ui;
        match action {
            "back" => {
                page.leave_deep_check();
            }
            "cancel" => page.deep.cancel(),
            "skipped" => page.deep.toggle_skipped(),
            "open" | "again" if page.can_check_photos() => {
                page.active_field = None;
                page.menu = None;
                page.dismiss_confirmation();
                if action == "again" || (page.deep.results.is_none() && page.deep.error.is_none()) {
                    let scan = page.scan.clone().unwrap();
                    page.deep.start(scan, self.catalog_path.clone());
                }
                page.deep.viewing =
                    page.deep.running() || page.deep.results.is_some() || page.deep.error.is_some();
                page.deep.recount(&page.selected);
            }
            "uncheck" | "undo" if page.deep.viewing && page.can_check_photos() => {
                page.uncheck_matches(action == "undo");
            }
            "reveal" if page.deep.viewing && page.deep.skipped_view.is_none() => {
                let Some(id) = page
                    .deep
                    .current_results()
                    .and_then(|r| r.rows.get(page.deep.cursor))
                    .map(|r| r.id)
                else {
                    return;
                };
                page.deep.viewing = false;
                page.panel = ImportPanel::Photos;
                page.set_filters(false, ImportMedia::All);
                if let Some(pos) = page.visible_position(id) {
                    page.select_position(pos, GridPick::Focus);
                    self.ingest_scroll_to_position(pos);
                }
            }
            _ => {}
        }
    }

    pub(super) fn deep_key(&mut self, event: &KeyDownEvent, cx: &mut gpui::Context<Self>) {
        let key = &event.keystroke;
        let primary = key.modifiers.control || key.modifiers.platform;
        if primary
            && key.key == "c"
            && !event.is_held
            && let Some(view) = &self.import_ui.deep.skipped_view
        {
            self.copy_skipped_path(view.cursor, cx);
        } else if primary && key.key == "z" {
            self.deep_action("undo");
        } else if !key.modifiers.modified() {
            match key.key.as_str() {
                "enter" if !event.is_held => self.deep_action("reveal"),
                "d" if !event.is_held => self.deep_action("back"),
                "v" if !event.is_held => self.deep_action("skipped"),
                "u" if !event.is_held => self.deep_action("uncheck"),
                "r" if !event.is_held => self.deep_action("again"),
                "x" if !event.is_held && self.import_ui.deep.running() => {
                    self.deep_action("cancel")
                }
                other => self.import_ui.deep.navigate(other),
            }
        }
    }

    pub(super) fn deep_check_button(&self, cx: &gpui::Context<Self>) -> Option<Stateful<Div>> {
        let page = &self.import_ui;
        if !page.can_check_photos() {
            return None;
        }
        let (label, tip) = if page.deep.running() {
            ("Checking…", "Show progress or cancel Deep Check")
        } else if page.deep.results.is_some() || page.deep.error.is_some() {
            (
                "Check Results",
                "Review exact matches or run Deep Check again",
            )
        } else {
            (
                "Deep Check",
                "Read every photo on this source and compare its contents with previous imports and the local catalog. Large cards can take a while.",
            )
        };
        Some(
            self.button(
                "import-deep-check",
                label,
                "duplicates",
                Cmd::Ingest("deep:open".into()),
                false,
                cx,
            )
            .tooltip(self.tip(tip, "D")),
        )
    }

    pub(super) fn deep_check_view(&self, cx: &gpui::Context<Self>) -> AnyElement {
        let check = &self.import_ui.deep;
        let control = |id: &'static str, label: &str, action: &str, active| {
            self.button(
                id,
                label,
                "",
                Cmd::Ingest(format!("deep:{action}")),
                active,
                cx,
            )
        };
        let mut header = div()
            .flex()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .gap(px(space::MD))
            .child(
                div()
                    .text_size(ui::font(ui::text::DISPLAY))
                    .font_weight(FontWeight::MEDIUM)
                    .child("Deep Check"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(self.muted())
                    .child(self.import_ui.source.display().to_string()),
            );
        if !check.running() {
            header = header.child(
                control("deep-again", "Check Again", "again", false)
                    .tooltip(self.tip("Read the source again", "R")),
            );
        }
        header = header.child(if check.skipped_view.is_some() {
            control("deep-back", "Back to Results", "back", false)
                .tooltip(self.tip("Return to the photo results", "Esc"))
        } else {
            control("deep-back", "Back to Import", "back", false)
                .tooltip(self.tip("Return to the grid with your checks", "Esc"))
        });
        let mut view = div()
            .id("deep-check-view")
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .size_full()
            .p(px(ui::PANEL_INSET))
            .flex()
            .flex_col()
            .gap(px(space::MD))
            .overflow_hidden()
            .child(header);
        if let Some(error) = &check.error {
            return view.child(div().text_color(self.c("error", "#d46a6a")).child(error.clone()))
                .child(if check.results.is_some() {
                    "New still uses the last completed check. Reconnect the source or rescan, then try again."
                } else {
                    "Your selection hasn’t changed. Reconnect the source or rescan, then try again."
                }).into_any_element();
        }
        let Some(results) = check.current_results() else {
            let p = &check.progress;
            let title = if p.comparing {
                "Comparing library copies"
            } else {
                "Reading source photos"
            };
            return view.child(div().flex_1().min_h(px(0.)).flex().flex_col().items_center()
                .justify_center().gap(px(space::LG))
                .child(div().text_size(ui::font(ui::text::TITLE))
                    .child(format!("{title}   ·   {} / {}   ·   {} read",copy::count(p.checked),copy::count(p.total),copy::fmt_bytes(p.bytes_read))))
                .child(div().w_full().max_w(px(520.)).h(px(4.)).bg(self.border()).child(
                    div().h_full().bg(self.accent()).w(relative(p.checked as f32 / p.total.max(1) as f32))))
                .child(div().text_color(self.muted()).max_w(px(560.)).child(if check.results.is_some() {
                    "Checking all photos again. New keeps the last completed results until this check finishes. You can return to the grid while it runs."
                } else {
                    "Checking all photos, even hidden or unchecked ones, against previous imports and your local catalog. Videos are skipped. You can go back to the grid while this runs."
                }))
                .child(control("deep-cancel", "Cancel Check", "cancel", false).tooltip(self.tip("Stop checking and return to the grid", "X"))))
                .into_any_element();
        };
        if let Some(skipped) = &check.skipped_view {
            let list = uniform_list(
                "deep-skipped-rows",
                results.skipped.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .filter_map(|index| this.skipped_row(index, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(skipped.scroll.clone())
            .size_full()
            .into_any_element();
            return view
                .child(div().flex_shrink_0().text_size(ui::font(ui::text::TITLE)).font_weight(FontWeight::MEDIUM)
                    .child(plural(results.skipped.len(), "skipped library path", "skipped library paths")))
                .child(div().flex_shrink_0().text_color(self.muted()).child(
                    "Deep Check couldn’t verify these locations from your catalog or earlier imports. A file may have moved or a drive may be offline. Reconnect it and choose Check Again."))
                .child(div().flex_1().min_h(px(0.)).overflow_hidden()
                    .child(self.scrollable_list("deep-skipped-scrollbar", &skipped.scroll, list, cx)))
                .child(div().flex_shrink_0().text_color(self.muted()).child(
                    "These paths are separate from the source photo count. Your import selection hasn’t changed."))
                .into_any_element();
        }
        let uncertain = results.rows.len() - results.matches;
        let summary = format!(
            "{} checked   ·   {} exact   ·   {} to review",
            plural(results.checked, "source photo", "source photos"),
            copy::count(results.matches),
            copy::count(uncertain)
        );
        let mut counts = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(space::MD))
            .flex_shrink_0()
            .child(
                div()
                    .text_size(ui::font(ui::text::TITLE))
                    .font_weight(FontWeight::MEDIUM)
                    .child(summary),
            );
        if !results.skipped.is_empty() {
            let label = format!(
                "View {}",
                plural(
                    results.skipped.len(),
                    "skipped library path",
                    "skipped library paths"
                )
            );
            counts = counts.child(
                self.action_button(
                    "deep-skipped",
                    &label,
                    Cmd::Ingest("deep:skipped".into()),
                    ButtonKind::Secondary,
                    false,
                    cx,
                )
                .tooltip(self.tip("See each path and why Deep Check couldn’t verify it", "V")),
            );
        }
        view = view.child(counts)
            .child(div().flex_shrink_0().text_color(self.muted()).child(
                if !results.skipped.is_empty() {
                    "Skipped paths are possible copies in your catalog or import history. Only verified matches can be unchecked together."
                } else if uncertain > 0 {
                    "Review means we couldn’t verify a full copy. Open a row to inspect it in All media. Only exact matches can be unchecked together."
                } else {
                    "All source photos were checked, including hidden ones. An exact match includes any paired photo and sidecars. Videos were skipped."
                }));
        if results.rows.is_empty() {
            view = view.child(div().flex_1().flex().items_center().justify_center().child(
                "No exact matches found in available copies. Your selection hasn’t changed.",
            ));
        } else {
            let list = uniform_list(
                "deep-check-rows",
                results.rows.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .filter_map(|index| this.deep_row(index, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(check.scroll.clone())
            .size_full()
            .into_any_element();
            view = view.child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .child(self.scrollable_list("deep-check-scrollbar", &check.scroll, list, cx)),
            );
        }
        let mut footer = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(space::MD))
            .border_t_1()
            .border_color(self.border())
            .pt(px(space::MD));
        if !check.undo.is_empty() {
            footer = footer
                .child(div().flex_1().min_w(px(0.)).child(format!(
                    "{} unchecked. No files changed.",
                    copy::count(check.undo.len())
                )))
                .child(
                    control("deep-undo", "Undo", "undo", true)
                        .tooltip(self.tip("Restore the checks removed by Deep Check", "⌘Z")),
                );
        } else {
            footer = footer.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .child(if results.rows.is_empty() {
                        "No files were changed."
                    } else if results.matches > 0 {
                        "New hides exact matches. All keeps your checkmarks unless you uncheck them."
                    } else {
                        "Click a row or press Enter to show it in All media."
                    }),
            );
            if check.selected_matches > 0 {
                footer = footer.child(self.action_button("deep-skip", &format!("Uncheck {}", plural(check.selected_matches, "Match", "Matches")), Cmd::Ingest("deep:uncheck".into()), ButtonKind::Primary, false, cx)
                    .tooltip(self.tip("Uncheck every exact match, including hidden photos. No files are moved or deleted.", "U")));
            } else if results.matches > 0 {
                footer = footer.child(
                    div()
                        .text_color(self.muted())
                        .child("All matches are unchecked"),
                );
            }
        }
        view.child(footer).into_any_element()
    }

    fn copy_skipped_path(&mut self, index: usize, cx: &mut gpui::Context<Self>) {
        let check = &self.import_ui.deep;
        if !check.viewing || check.skipped_view.is_none() {
            return;
        }
        let Some((candidate, problem)) = check.current_results().and_then(|r| r.skipped.get(index))
        else {
            return;
        };
        let path = problem.related.as_ref().unwrap_or(candidate);
        let Some(text) = path.to_str() else {
            self.announce("This path cannot be copied as text", Tone::Info);
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        self.announce("Path copied", Tone::Info);
    }

    fn skipped_row(&self, index: usize, cx: &gpui::Context<Self>) -> Option<Stateful<Div>> {
        let check = &self.import_ui.deep;
        let current = check.skipped_view.as_ref()?.cursor == index;
        let (candidate, problem) = check.current_results()?.skipped.get(index)?;
        let path = problem.related.as_ref().unwrap_or(candidate);
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        // Keep the explanation visible even when a long name is clipped.
        let title = format!("{}   ·   {}   ·   {name}", problem.reason, problem.origin);
        let detail = path.display().to_string();
        let hint = if problem.related.is_some() {
            format!("{title}\n{detail}\nFor {}", candidate.display())
        } else {
            format!("{title}\n{detail}")
        };
        let hover = self.hover_bg();
        let clipped = || {
            div()
                .min_w(px(0.))
                .whitespace_normal()
                .line_clamp(1)
                .overflow_hidden()
                .text_ellipsis()
        };
        Some(
            div()
                .id(("skipped-copy", index))
                .w_full()
                .h(px(ui::scaled(58.)))
                .px(px(space::SM))
                .flex()
                .items_center()
                .gap(px(space::MD))
                .border_b_1()
                .border_color(self.border())
                .when(current, |s| s.bg(self.selected_bg()))
                .when(!current, |s| s.hover(move |s| s.bg(hover)))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(space::XS))
                        .child(clipped().child(title))
                        .child(clipped().text_color(self.muted()).child(detail)),
                )
                .child(
                    div()
                        .id(("copy-skipped-path", index))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .p(px(space::SM))
                        .text_color(self.accent())
                        .hover(move |s| s.bg(hover))
                        .child("Copy Path")
                        .tooltip(self.tip("Copy the affected path", "⌘C"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.copy_skipped_path(index, cx);
                            cx.notify();
                        })),
                )
                .tooltip(self.tip(&hint, ""))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(view) = &mut this.import_ui.deep.skipped_view {
                        view.cursor = index;
                        cx.notify();
                    }
                })),
        )
    }

    fn deep_row(&self, index: usize, cx: &gpui::Context<Self>) -> Option<Stateful<Div>> {
        let page = &self.import_ui;
        let row = page.deep.current_results()?.rows.get(index)?;
        let source = page.items.get(*page.lookup.get(&row.id)?)?;
        let path: SharedString = source
            .primary
            .path
            .strip_prefix(&page.source)
            .unwrap_or(&source.primary.path)
            .display()
            .to_string()
            .into();
        let hint = format!(
            "{}\n{}\nShow in All media",
            source.primary.path.display(),
            row.detail
        );
        let current = page.deep.cursor == index;
        let hover = self.hover_bg();
        let clipped = || {
            div()
                .min_w(px(0.))
                .whitespace_normal()
                .line_clamp(1)
                .overflow_hidden()
                .text_ellipsis()
        };
        Some(
            div()
                .id(("deep-row", index))
                .w_full()
                .h(px(ui::scaled(58.)))
                .px(px(space::SM))
                .flex()
                .items_center()
                .gap(px(space::MD))
                .border_b_1()
                .border_color(self.border())
                .cursor_pointer()
                .when(current, |s| s.bg(self.selected_bg()))
                .when(!current, |s| s.hover(move |s| s.bg(hover)))
                .child(
                    div()
                        .w(px(ui::scaled(64.)))
                        .flex_shrink_0()
                        .text_color(if row.exact {
                            self.text()
                        } else {
                            self.accent()
                        })
                        .child(if row.exact { "Exact" } else { "Review" }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(space::XS))
                        .child(clipped().child(path))
                        .child(clipped().text_color(self.muted()).child(row.detail.clone())),
                )
                .child(
                    div()
                        .text_color(self.muted())
                        .child(if page.selected.contains(&row.id) {
                            "Checked"
                        } else {
                            "Unchecked"
                        }),
                )
                .tooltip(self.tip(&hint, ""))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.import_ui.deep.cursor = index;
                    this.deep_action("reveal");
                    cx.notify();
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        ImportMedia, ImportUi, IngestConfirm, PlanSummary, TimelineRow, ingest,
        responsive_tests::import_fixture,
    };
    use super::{Job, Report, Results, Scan};
    use std::{
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };

    fn seen() -> ingest::store::SeenRecord {
        ingest::store::SeenRecord {
            record_id: 1,
            imported_at: 0,
            destination: Some("/library/copy.jpg".into()),
            job_id: "old".into(),
            matched_by: "capture".into(),
        }
    }

    fn results(page: &ImportUi, exact: &[usize], review: &[usize]) -> Results {
        let scan = Scan {
            groups: page.items.clone(),
            ..Default::default()
        };
        Results::new(
            &scan,
            Report {
                checked: scan.groups.len(),
                matches: exact
                    .iter()
                    .map(|&id| (id, "/library/copy.jpg".into()))
                    .collect(),
                uncertain: review
                    .iter()
                    .map(|&id| (id, "Missing sidecar".into()))
                    .collect(),
                ..Default::default()
            },
        )
    }

    fn finished_job(result: Result<Results, String>) -> Job {
        let worker = thread::spawn(move || result);
        while !worker.is_finished() {
            thread::yield_now();
        }
        Job {
            worker,
            stop: Arc::new(AtomicBool::new(false)),
            latest: Mutex::default().into(),
        }
    }

    #[test]
    fn skipped_paths_have_their_own_cursor_and_never_edit_photo_checks() {
        let mut page = import_fixture();
        let id = page.items[0].id;
        let mut report = results(&page, &[id], &[]);
        let selected = page.selected.clone();
        page.deep.viewing = true;
        page.deep.toggle_skipped();
        assert!(page.deep.skipped_view.is_none());
        for i in 0..273 {
            report.skipped.push((
                format!("/library/{i}.jpg").into(),
                super::SkippedCopy {
                    origin: "Catalog",
                    related: None,
                    reason: "Path not found".into(),
                },
            ));
        }
        page.apply_deep_results(report);
        let before = page.new_count;
        page.deep.toggle_skipped();
        page.deep.navigate("end");
        assert_eq!(page.deep.status()["skipped_cursor"], 272);
        assert_eq!(page.deep.status()["unavailable"], 273);
        assert_eq!(page.deep.cursor, 0);
        page.uncheck_matches(false);
        assert_eq!(page.selected, selected);
        assert!(page.deep.undo.is_empty());
        assert_eq!(page.new_count, before);
        assert!(page.leave_deep_check());
        assert!(page.deep.viewing);
        assert!(page.deep.skipped_view.is_none());
        page.uncheck_matches(false);
        assert!(!page.selected.contains(&id));
        page.deep.toggle_skipped();
        page.uncheck_matches(true);
        assert!(!page.selected.contains(&id));
        assert_eq!(page.deep.undo, vec![id]);
        page.apply_deep_results(results(&page, &[id], &[]));
        assert!(page.deep.skipped_view.is_none());
        assert_eq!(page.deep.status()["unavailable"], 0);
        page.deep.toggle_skipped();
        assert!(page.deep.skipped_view.is_none());
        assert!(page.leave_deep_check());
        assert!(!page.deep.viewing);
    }

    #[test]
    fn deep_matches_update_active_new_sessions_estimates_and_plan_without_losing_checks() {
        let mut page = import_fixture();
        let ids: Vec<_> = page.items.iter().map(|g| g.id).collect();
        let session = |label: &str, ids: &[usize]| ingest::TimeGroup {
            month: "2026-11".into(),
            day: "2026-11-27".into(),
            label: label.into(),
            ids: ids.to_vec(),
        };
        page.set_timeline(vec![
            session("09:00", &ids[..4]),
            session("11:00", &ids[4..]),
        ]);
        page.committed(vec![(ids[0], seen()), (ids[1], seen())]);
        page.toggle(ids[0]);
        page.toggle(ids[5]);
        let original = page.selected.clone();
        page.set_new_only(true);
        let scan = Scan {
            groups: page.items.clone(),
            ..Default::default()
        };
        let options = page.options();
        page.expected_plan = Some(options.clone());
        let old = Arc::new(PlanSummary {
            plan: ingest::plan(&scan, options, Default::default()).unwrap(),
            space: Vec::new(),
            ready: true,
            error: None,
        });
        page.plan = Some(old.clone());
        page.plan_due = None;
        page.arm(IngestConfirm::Mark);

        // One quick hit also has an exact match, one has only a partial copy.
        // A previously unseen partial copy must stay visible under New.
        let report = results(&page, &[ids[0], ids[2], ids[3]], &[ids[1], ids[4]]);
        page.deep.job = Some(finished_job(Ok(report)));
        assert!(page.poll_deep_check());
        assert_eq!((page.new_count, page.shown_len()), (8, 8));
        assert_eq!(page.deep.badge(ids[4]), Some("Review"));
        assert_eq!(page.timeline_days.len(), 1);
        assert_eq!(page.timeline_days[0].sessions.len(), 1);
        assert_eq!(page.timeline_days[0].sessions[0].ids, ids[4..]);
        assert_eq!(page.timeline_row_counts(TimelineRow::Day(0)), (7, 8));
        assert_eq!((page.photos, page.videos), (7, 0));
        let expected: Vec<_> = ids[4..]
            .iter()
            .copied()
            .filter(|&id| id != ids[5])
            .collect();
        let bytes: u64 = expected
            .iter()
            .map(|id| page.items[page.lookup[id]].bytes())
            .sum();
        assert_eq!(page.bytes, bytes);
        assert_eq!(page.import_ids(), expected);
        assert_eq!(page.options().selected_ids, Some(expected));
        assert!(page.confirm.is_none() && page.plan_due.is_some());
        assert!(page.expected_plan.is_none() && page.plan.is_none());
        assert!(!page.receive_plan(old, false));
        assert!(page.plan.is_none());
        page.set_new_only(false);
        assert_eq!(page.selected, original);
        assert_eq!((page.shown_len(), page.import_len()), (12, 10));
        assert!(page.included(ids[0]) && page.included(ids[2]));
    }

    #[test]
    fn quick_updates_and_commits_preserve_unrelated_deep_matches_and_never_subtract_twice() {
        let mut page = import_fixture();
        let ids: Vec<_> = page.items.iter().map(|g| g.id).collect();
        page.apply_deep_results(results(&page, &ids[..11], &[]));
        assert_eq!((page.new_count, page.import_len()), (1, 12));
        page.set_new_only(true);
        assert_eq!(page.import_ids(), [ids[11]]);
        page.committed(vec![(ids[11], seen())]);
        assert!(page.visible.is_empty() && page.timeline_days.is_empty());
        page.seen_changed(vec![(ids[0], Some(seen()))]);
        page.committed(vec![(ids[1], seen())]);
        assert_eq!((page.new_count, page.import_len(), page.bytes), (0, 0, 0));
        assert_eq!(page.deep.badge(ids[0]), None);
        assert_eq!(page.deep.badge(ids[2]), Some("Exact match"));
        assert_eq!(page.deep.results.as_ref().unwrap().matches, 9);
        page.seen_changed(vec![(ids[0], None)]);
        assert_eq!(page.new_count, 1);
        assert_eq!(page.import_ids(), [ids[0]]);
    }

    #[test]
    fn recheck_keeps_previous_results_until_success_even_when_match_count_is_unchanged() {
        let mut page = import_fixture();
        let ids: Vec<_> = page.items.iter().map(|g| g.id).collect();
        page.set_new_only(true);
        page.apply_deep_results(results(&page, &ids[..1], &[]));
        page.plan_due = None;
        let before = page.import_ids();
        page.deep.job = Some(finished_job(Ok(results(&page, &ids[1..2], &[]))));
        assert!(page.deep.running());
        assert!(page.deep.current_results().is_none());
        page.uncheck_matches(false);
        assert_eq!(page.selected.len(), 12);
        page.cancel_deep_check();
        assert!(page.poll_deep_check());
        assert_eq!(page.import_ids(), before);
        page.deep.job = Some(finished_job(Err("source disconnected".into())));
        page.deep.viewing = true;
        assert!(page.poll_deep_check());
        assert_eq!(page.deep.badge(ids[0]), Some("Exact match"));
        assert!(page.leave_deep_check());
        assert_eq!(page.import_ids(), before);
        assert!(page.plan_due.is_none());

        page.deep.job = Some(finished_job(Ok(results(&page, &ids[1..2], &[]))));
        assert!(page.poll_deep_check());
        assert_eq!(
            (page.new_count, page.shown_len(), page.photos),
            (11, 11, 11)
        );
        assert!(page.included(ids[0]) && !page.included(ids[1]));
        assert_eq!(page.visible[0], 0);
        assert!(page.plan_due.is_some());
        page.apply_deep_results(results(&page, &[], &[]));
        assert_eq!(
            (page.new_count, page.shown_len(), page.photos),
            (12, 12, 12)
        );
    }

    #[test]
    fn uncheck_uses_the_entire_scan_and_undo_restores_only_the_removed_checks() {
        let mut page = import_fixture();
        let mut groups = page.items.clone();
        groups[4].kind = "video".into();
        let ids: Vec<_> = groups.iter().map(|g| g.id).collect();
        let scan = Arc::new(Scan {
            groups,
            ..Default::default()
        });
        page.clear_items();
        for group in &scan.groups {
            page.append(group.clone());
        }
        page.set_timeline(shadowroom::ingest::timeline(&scan, 60));
        page.scan = Some(scan.clone());
        page.check_shown(true);
        page.toggle(ids[1]);
        let before = page.selected.clone();
        page.set_filters(true, ImportMedia::Videos);
        page.expected_plan = Some(page.options());
        page.plan_due = None;
        let report = Report {
            matches: ids[..3]
                .iter()
                .map(|&id| (id, "/library/copy.jpg".into()))
                .collect(),
            uncertain: [(ids[3], "Missing sidecar".into())].into_iter().collect(),
            ..Default::default()
        };
        page.apply_deep_results(Results::new(&scan, report));
        assert_eq!((page.new_count, page.new_videos), (9, 1));
        assert_eq!(page.import_ids(), [ids[4]]);
        assert!(page.plan_due.is_none() && page.expected_plan.is_some());
        assert_eq!(page.deep.selected_matches, 2);
        assert_eq!(page.deep.badge(ids[3]), Some("Review"));
        assert_eq!(page.deep.badge(ids[4]), None);
        page.uncheck_matches(false);
        assert_eq!(page.deep.undo, vec![ids[0], ids[2]]);
        assert_eq!(page.deep.selected_matches, 0);
        assert!(ids[..3].iter().all(|id| !page.selected.contains(id)));
        assert!(ids[3..].iter().all(|id| page.selected.contains(id)));
        assert_eq!((page.photos, page.videos), (0, 1));
        assert!(page.plan_due.is_some() && page.expected_plan.is_none());
        // A second press with nothing left to remove can't erase Undo.
        page.uncheck_matches(false);
        page.uncheck_matches(true);
        assert_eq!(page.selected, before);
        assert!(page.deep.undo.is_empty());
        assert_eq!(page.deep.selected_matches, 2);
        page.set_filters(false, ImportMedia::All);
        assert_eq!(
            page.timeline_selected
                .iter()
                .map(|row| row.0)
                .sum::<usize>(),
            before.len()
        );
        assert_eq!((page.photos, page.videos), (10, 1));
        // With matches visible, update every displayed counter in both
        // directions without rebuilding the session list.
        let bytes = page.bytes;
        let counts = page.timeline_selected.clone();
        page.uncheck_matches(false);
        assert_eq!((page.photos, page.videos), (8, 1));
        assert_eq!(
            page.bytes,
            bytes - page.items[0].bytes() - page.items[2].bytes()
        );
        assert_eq!(
            page.timeline_selected
                .iter()
                .map(|row| row.0)
                .sum::<usize>(),
            9
        );
        page.uncheck_matches(true);
        assert_eq!(page.bytes, bytes);
        assert_eq!(page.timeline_selected, counts);
        assert_eq!(page.selected, before);
    }

    #[test]
    fn replacing_a_scan_discards_a_finished_but_unpolled_check_with_reused_ids() {
        let mut page = import_fixture();
        let group = page.items[0].clone();
        let id = group.id;
        page.apply_deep_results(results(&page, &[id], &[]));
        page.set_new_only(true);
        let job = finished_job(Ok(results(&page, &[id], &[])));
        let stop = job.stop.clone();
        page.deep.job = Some(job);
        page.deep.viewing = true;
        page.clear_items();
        assert!(stop.load(Ordering::Acquire));
        page.append(group);
        assert!(page.poll_deep_check());
        assert_eq!((page.new_count, page.shown_len()), (1, 1));
        assert!(!page.deep.viewing && !page.deep.running());
        assert!(page.deep.results.is_none() && page.deep.error.is_none());
        assert_eq!(page.deep.badge(id), None);
    }
}
