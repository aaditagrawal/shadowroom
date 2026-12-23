use super::*;

/// At 100% text; the menu widens with the Text size preference.
const MENU_WIDTH: f32 = 312.;
const MENU_HEADER: f32 = 30.;
const MENU_ROW: f32 = 28.;
const MENU_PADDING: f32 = 5.;
/// A hairline rule with 4 px above and below.
const MENU_SEPARATOR: f32 = 2. * space::XS + 1.;
/// Rating and label chips inside their menu rows: 24 px targets (WCAG 2.5.8).
const MENU_CHIP: f32 = 24.;

/// Menu width at the current text size.
fn menu_width() -> f32 {
    (MENU_WIDTH * ui::text_scale()).round()
}

/// Start with the next shot, or the previous one at the end of the roll.
fn neighbour(current: usize, len: usize) -> Option<usize> {
    if current >= len || len < 2 {
        None
    } else if current + 1 < len {
        Some(current + 1)
    } else {
        Some(current - 1)
    }
}

/// A filter can temporarily hide either or both members of an explicit pair.
/// Remember the displayed order, including swaps, without pinning a hidden ID.
#[derive(Clone, Copy)]
pub(super) struct FilteredPair {
    left: i64,
    right: i64,
    focus_left: bool,
}

impl FilteredPair {
    fn capture(ids: &HashSet<i64>, left: i64, focus_left: bool) -> Option<Self> {
        if ids.len() != 2 || !ids.contains(&left) {
            return None;
        }
        Some(Self {
            left,
            right: ids.iter().copied().find(|&id| id != left)?,
            focus_left,
        })
    }

    fn matches(self, ids: &HashSet<i64>) -> bool {
        ids.len() == 2 && ids.contains(&self.left) && ids.contains(&self.right)
    }
}

pub(super) struct ImageContextMenu {
    photo_id: i64,
    /// Review and Survey focus the clicked photo when the menu opens.
    /// Keep the original pair for Compare without making edits target both.
    compare_pair: Option<[i64; 2]>,
    /// Freeze the visible batch before a right-click moves the review focus.
    export_ids: Vec<i64>,
    position: Point<Pixels>,
    /// Index into [`Workspace::image_menu_actions`].
    selected: usize,
}

/// The Catalog selection survives Review. A single visible edit can update
/// its counts in place. Other changes invalidate its saved order by epoch.
pub(super) struct SavedCatalog {
    selection: CatalogSelection,
    epoch: u64,
    previous: Option<CatalogView>,
}

impl SavedCatalog {
    fn reusable(&self, epoch: u64, membership_changed: bool) -> bool {
        self.epoch == epoch && !membership_changed
    }

    /// Swapping views changes the ledger epoch but preserves the decisions
    /// in a saved selection. Never revive a previously invalid summary.
    fn advance_epoch(&mut self, next: u64) {
        if let Some((when, _)) = self.selection.summary.get_mut()
            && *when == self.epoch
        {
            *when = next;
        }
        self.epoch = next;
    }

    pub(super) fn record_visible_edit(
        &mut self,
        epoch: u64,
        before: Decision,
        reviewed_before: bool,
        photo: &Photo,
    ) {
        if self.epoch != epoch {
            return;
        }
        if let Some(view) = &mut self.previous {
            view.reviewed = view.reviewed - usize::from(reviewed_before)
                + usize::from(!Filter::Unrated.accepts(photo));
            view.picks = view.picks - usize::from(before.flag == Flag::Pick)
                + usize::from(Filter::Picks.accepts(photo));
        }
        if let Some((when, summary)) = self.selection.summary.get_mut()
            && *when == epoch
            && self.selection.ids.contains(&photo.id)
        {
            summary.adjust(before, false);
            summary.add(photo);
        }
        self.advance_epoch(epoch.wrapping_add(1));
    }
}

struct CatalogView {
    rows: Vec<usize>,
    reviewed: usize,
    picks: usize,
}

impl CatalogView {
    /// Preserve the displayed order, including duplicate sets. A small
    /// selection can use the inverse index instead of visiting every row.
    fn subset(
        ids: &HashSet<i64>,
        runs: Option<Vec<(usize, usize)>>,
        filtered: &[usize],
        positions: &[usize],
        photos: &[Photo],
        index: &HashMap<i64, usize>,
    ) -> Self {
        let rows = if let Some(runs) = runs {
            let mut rows = Vec::with_capacity(ids.len());
            for (start, end) in runs {
                rows.extend_from_slice(&filtered[start..end]);
            }
            rows
        } else if ids.len() < filtered.len() / 4 {
            let mut rows: Vec<_> = ids
                .iter()
                .filter_map(|id| index.get(id).copied())
                .filter(|&i| positions[i] != usize::MAX)
                .collect();
            rows.sort_unstable_by_key(|&i| positions[i]);
            rows
        } else {
            filtered
                .iter()
                .copied()
                .filter(|&i| ids.contains(&photos[i].id))
                .collect()
        };
        let (mut reviewed, mut picks) = (0, 0);
        for &i in &rows {
            reviewed += usize::from(!Filter::Unrated.accepts(&photos[i]));
            picks += usize::from(Filter::Picks.accepts(&photos[i]));
        }
        Self {
            rows,
            reviewed,
            picks,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageAction {
    Review,
    Survey,
    Compare,
    Pick,
    Reject,
    Reset,
    ExportOne {
        video: bool,
        batch: bool,
    },
    ExportSelection,
    Reveal,
    Rename,
    Trash,
    PermanentDelete,
    /// Chip rows; reached with their digit keys, not Up/Down.
    Rating(u8),
    Label(ColorLabel),
}

/// One row of the image menu, top to bottom.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuRow {
    Action(ImageAction),
    Ratings,
    Labels,
    Separator,
}

impl MenuRow {
    fn height(self) -> f32 {
        match self {
            Self::Separator => MENU_SEPARATOR,
            _ => MENU_ROW,
        }
    }
}

/// Every image-menu label, for the Getting Started copy test.
#[cfg(test)]
pub(super) fn image_action_labels() -> Vec<&'static str> {
    use ImageAction as A;
    let actions = [
        A::Review,
        A::Survey,
        A::Compare,
        A::Pick,
        A::Reject,
        A::Reset,
        A::ExportOne {
            video: false,
            batch: false,
        },
        A::ExportOne {
            video: true,
            batch: false,
        },
        A::ExportSelection,
        A::Reveal,
        A::Rename,
        A::Trash,
        A::PermanentDelete,
        A::Rating(0),
        A::Label(ColorLabel::None),
    ];
    let mut labels: Vec<_> = actions.iter().map(|a| a.label(false)).collect();
    labels.push(A::Survey.label(true));
    labels
}

impl ImageAction {
    fn label(self, in_burst: bool) -> &'static str {
        match self {
            Self::Review => copy::OPEN_IN_REVIEW,
            Self::Survey if in_burst => "Survey Burst",
            Self::Survey => "Survey",
            Self::Compare => "Compare",
            Self::Pick => "Pick",
            Self::Reject => "Reject",
            Self::Reset => copy::RESET_DECISION,
            Self::ExportOne { video: true, .. } => "Export Video…",
            Self::ExportOne { .. } => copy::EXPORT_PHOTO,
            Self::ExportSelection => copy::EXPORT_SELECTION,
            Self::Reveal => reveal_label(),
            Self::Rename => copy::RENAME_PHOTOS,
            Self::Trash => copy::MOVE_TO_TRASH,
            Self::PermanentDelete => copy::DELETE_PERMANENTLY,
            Self::Rating(_) => "Rating",
            Self::Label(_) => "Label",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Reveal => "folder-opened",
            Self::Rename => "files",
            Self::Review => "loupe",
            Self::Survey => "group",
            Self::Compare => "compare",
            Self::Pick => "pick",
            Self::Reject => "reject",
            Self::Reset => "reset",
            Self::ExportOne { .. } | Self::ExportSelection => "export",
            Self::Trash => "trash",
            Self::PermanentDelete => "warning",
            Self::Rating(_) => "star",
            Self::Label(_) => "symbol-color",
        }
    }

    /// The key that runs it from the open menu and from the view beneath.
    fn keys(self) -> &'static str {
        match self {
            Self::Review => "Enter",
            Self::Survey => "S",
            Self::Compare => "C",
            Self::Pick => "P",
            Self::Reject => "X",
            Self::Reset => "R",
            Self::ExportOne { batch: true, .. } => "",
            Self::ExportOne { .. } | Self::ExportSelection => "⌘E",
            Self::Reveal => "",
            Self::Rename => "⇧F2",
            Self::Trash => "Delete",
            Self::PermanentDelete => "⇧Delete",
            Self::Rating(_) => "0–5",
            Self::Label(_) => "6–9",
        }
    }

    /// Accelerators while the menu is open: the same keys as the view.
    fn for_key(key: &str, shift: bool) -> Option<Self> {
        Some(match key {
            "delete" | "backspace" if shift => Self::PermanentDelete,
            "f2" if shift => Self::Rename,
            _ if shift => return None,
            "s" => Self::Survey,
            "c" => Self::Compare,
            "p" => Self::Pick,
            "x" => Self::Reject,
            "r" => Self::Reset,
            "delete" | "backspace" => Self::Trash,
            "0" | "1" | "2" | "3" | "4" | "5" => Self::Rating(key.parse().unwrap_or(0)),
            "6" => Self::Label(ColorLabel::Red),
            "7" => Self::Label(ColorLabel::Yellow),
            "8" => Self::Label(ColorLabel::Green),
            "9" => Self::Label(ColorLabel::Blue),
            _ => return None,
        })
    }
}

impl CatalogSelection {
    /// Reuse the Inspector's summary as the menu cursor moves. A decision
    /// outside a selected Catalog batch applies only to the clicked photo.
    fn image_menu_checks(
        &self,
        mode: ViewMode,
        id: i64,
        epoch: u64,
        photos: &[Photo],
        index: &HashMap<i64, usize>,
    ) -> (Option<Flag>, Option<u8>, Option<ColorLabel>) {
        if mode == ViewMode::Grid
            && self.contains(&id)
            && let Some(summary) = self.summary(epoch, photos, index)
        {
            if summary.count == 0 {
                return (None, None, None);
            }
            return (
                summary.common_flag(),
                summary.common_rating(),
                summary.common_label(),
            );
        }
        let Some(&i) = index.get(&id) else {
            return (None, None, None);
        };
        let p = &photos[i];
        (Some(p.flag), Some(p.rating), Some(p.label))
    }
}

impl Workspace {
    /// Switching between the Catalog and a subset keeps the same folder,
    /// rating and camera counts. Eye results may have arrived in Review.
    fn replace_catalog_view(&mut self, view: CatalogView) -> CatalogView {
        let previous = CatalogView {
            rows: std::mem::replace(&mut self.filtered, view.rows),
            reviewed: std::mem::replace(&mut self.filtered_reviewed, view.reviewed),
            picks: std::mem::replace(&mut self.filtered_picks, view.picks),
        };
        for &i in &previous.rows {
            self.filtered_positions[i] = usize::MAX;
        }
        self.eyes.visible_checked = 0;
        self.eyes.visible_closed = 0;
        for (position, &i) in self.filtered.iter().enumerate() {
            self.filtered_positions[i] = position;
            if !self.eyes.reports.is_empty() {
                let id = self.photos[i].id;
                if self.eyes.reports.contains_key(&id) {
                    self.eyes.visible_checked += 1;
                    self.eyes.visible_closed += usize::from(self.eyes.closed.contains(&id));
                }
            }
        }
        self.grid_contents_changed = true;
        self.decision_epoch = self.decision_epoch.wrapping_add(1);
        previous
    }

    /// Recheck both panes after a filter, edit or refresh moves either one.
    pub(super) fn reconcile_comparison(&mut self) {
        let subset = self
            .review_subset
            .as_ref()
            .filter(|_| self.review_folder == self.scope);
        let saved = self
            .filtered_pair
            .take()
            .filter(|pair| self.reference.is_none() && subset.is_some_and(|ids| pair.matches(ids)));
        let Some(other) = neighbour(self.selected, self.filtered.len()) else {
            self.filtered_pair = saved
                .or_else(|| FilteredPair::capture(subset?, self.reference?, self.reference_focus));
            self.reference = None;
            self.reference_focus = false;
            return;
        };
        // Undo selects the edited photo. Its position in the collection
        // doesn't say which side it occupied before the edit.
        if let Some(pair) = saved
            && self.visible_position(pair.left).is_some()
            && let Some(right) = self.visible_position(pair.right)
        {
            self.reference = Some(pair.left);
            self.reference_focus = pair.focus_left;
            self.selected = right;
            return;
        }
        if self
            .reference
            .is_some_and(|id| self.visible_position(id).is_none())
        {
            // The filter hid the left photo. Keep the right photo active.
            self.reference = Some(self.photos[self.filtered[other]].id);
            self.reference_focus = false;
        }
        if self.reference.is_none() {
            self.reference = self.selected_id();
            self.pans[0] = self.pans[1];
        }
        if self.reference == self.selected_id() {
            self.navigation_direction = if other > self.selected { 1 } else { -1 };
            self.selected = other;
        }
    }

    pub(super) fn change_photo_view(&mut self, mode: ViewMode, selected_subset: bool) {
        let pair = if mode == ViewMode::Compare {
            self.multi.compare_pair(|id| self.visible_position(id))
        } else {
            None
        };
        self.enter_photo_view(mode, selected_subset, pair);
    }

    fn enter_photo_view(&mut self, mode: ViewMode, selected_subset: bool, pair: Option<[i64; 2]>) {
        self.rating_filter_open = false;
        self.catalog_hover = None;
        if self.mode != ViewMode::Compare || mode != ViewMode::Compare || pair.is_some() {
            self.filtered_pair = None;
        }
        if self.mode == ViewMode::Compare && mode != ViewMode::Compare {
            if self.reference_focused()
                && let Some(pos) = self.reference.and_then(|id| self.visible_position(id))
            {
                self.selected = pos;
                self.pans[1] = self.pans[0];
                self.settings.last_photo_id = self.selected_id();
            }
            // A completed comparison is not a request to pin that photo for
            // the next one. A fresh B outside Compare still sets a manual pin.
            self.reference = None;
            self.reference_focus = false;
            self.withdraw_notice("comparison");
        }
        let keep = pair.map(|[_, right]| right).or_else(|| self.selected_id());
        let was_subset = self.mode != ViewMode::Grid
            && self.review_folder == self.scope
            && self.review_subset.is_some();
        let leaving_grid = self.mode == ViewMode::Grid && mode != ViewMode::Grid;
        let mut restored_selection = false;
        let mut restored_unchanged = false;
        if leaving_grid {
            self.review_subset = (pair.is_none() && selected_subset && self.multi.len() > 1)
                .then(|| self.multi.clone());
            self.review_selection = Some(SavedCatalog {
                selection: std::mem::take(&mut self.multi),
                epoch: self.decision_epoch,
                previous: None,
            });
            self.review_folder = self.scope.clone();
        } else if mode == ViewMode::Grid {
            if self.review_folder == self.scope {
                if let Some(mut saved) = self.review_selection.take() {
                    restored_unchanged =
                        saved.reusable(self.decision_epoch, self.decision_membership_changed);
                    if restored_unchanged && let Some(previous) = saved.previous.take() {
                        self.replace_catalog_view(previous);
                        saved.advance_epoch(self.decision_epoch);
                    }
                    self.multi = saved.selection;
                    restored_selection = true;
                }
            } else {
                self.review_selection = None;
            }
            self.review_subset = None;
        }
        if mode == ViewMode::Compare {
            if let Some([left, right]) = pair {
                self.reference = Some(left);
                self.review_subset = Some(HashSet::from([left, right]));
                self.review_folder = self.scope.clone();
                self.pans[0] = self.pans[1];
            } else if self.mode != ViewMode::Compare
                && self.reference.is_some_and(|id| {
                    self.visible_position(id).is_none()
                        || self
                            .review_subset
                            .as_ref()
                            .is_some_and(|ids| !ids.contains(&id))
                })
            {
                self.reference = None;
            }
            // A comparison edits one pane. The saved Catalog selection
            // stays available for restoration when returning to the grid.
            self.multi.clear();
            self.reference_focus = false;
        }
        self.mode = mode;
        // Switching presentation does not change filters or sort order.
        // Only entering/leaving a selection subset changes membership.
        let is_subset = mode != ViewMode::Grid
            && self.review_folder == self.scope
            && self.review_subset.is_some();
        let entering_subset = !self.decision_membership_changed && leaving_grid && is_subset;
        if entering_subset {
            let ids = self.review_subset.as_ref().expect("active review subset");
            // A context menu pair can override the saved Catalog selection.
            let runs = self
                .review_selection
                .as_ref()
                .filter(|_| pair.is_none())
                .and_then(|saved| saved.selection.known_runs(None));
            if runs.as_deref() != Some(&[(0, self.filtered.len())]) {
                let view = CatalogView::subset(
                    ids,
                    runs,
                    &self.filtered,
                    &self.filtered_positions,
                    &self.photos,
                    &self.photo_index,
                );
                let previous = self.replace_catalog_view(view);
                let saved = self.review_selection.as_mut().expect("saved Catalog");
                saved.previous = Some(previous);
                saved.advance_epoch(self.decision_epoch);
            }
        }
        if entering_subset || restored_unchanged {
            self.film.follow();
            self.survey_cache = None;
            self.retain_selection(keep);
        } else if was_subset != is_subset || pair.is_some() || self.decision_membership_changed {
            self.rebuild(keep);
        } else {
            if restored_selection {
                // Ratings, folder contents or filters may have changed in Review.
                self.retain_visible_selection();
            }
            if mode == ViewMode::Compare {
                self.reconcile_comparison();
            }
        }
        if restored_selection && self.multi.len() < 2 {
            // Only restore an actual batch. A previous singleton must not
            // receive the next rating instead of the outlined Catalog photo.
            self.multi.clear();
            if let Some(id) = self.selected_id() {
                self.multi.insert(id);
                self.selection_anchor = Some(id);
            }
        }
        if self.review_subset.is_some()
            && self
                .reference
                .is_some_and(|id| self.visible_position(id).is_none())
        {
            self.reference = None;
        }
        if mode == ViewMode::Compare {
            if self.filtered.len() < 2 {
                self.announce("Compare needs two photos in this view", Tone::Warning);
            }
            self.film.follow();
            self.selection_anchor = self.selected_id();
            self.settings.last_photo_id = self.selected_id();
        }
        self.settings.view_mode = format!("{mode:?}").to_lowercase();
        self.save_settings();
        self.read_ahead();
    }

    /// Enter/L open the outlined (selected) photo. The pointer can rest on a
    /// different cell, and arrow navigation recentres the grid under it, so
    /// following the hover made Enter land on a photo the user never chose.
    /// Double-click opens the photo under the pointer.
    pub(super) fn activate_review(&mut self) {
        self.change_photo_view(ViewMode::Loupe, true);
    }

    pub(super) fn hover_catalog_photo(
        &mut self,
        id: i64,
        hovered: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        if hovered {
            self.catalog_hover = Some(id);
        } else if self.catalog_hover == Some(id) {
            self.catalog_hover = None;
        }
        cx.notify();
    }

    pub(super) fn open_image_context(
        &mut self,
        id: i64,
        position: Point<Pixels>,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.other_overlay_open() || self.quit.closing() || self.recovery_pending {
            return;
        }
        let Some(visible) = self.visible_position(id) else {
            return;
        };
        let export_ids = self.export_ids_for(id);
        let compare_pair = self
            .multi
            .compare_pair(|id| self.visible_position(id))
            .filter(|pair| pair.contains(&id));
        if self.mode == ViewMode::Compare && self.reference == Some(id) {
            self.multi.clear();
            self.reference_focus = true;
        } else if self.mode == ViewMode::Grid && self.multi.contains(&id) {
            // Keep a deliberate batch selection only when the clicked image
            // belongs to it. An unrelated old selection must never receive an
            // action requested on a different photograph.
            self.selected = visible;
            self.reference_focus = false;
        } else {
            self.select(visible, false, false, cx);
        }
        self.settings.last_photo_id = self.selected_id();
        self.save_navigation();
        self.read_ahead();
        self.rating_filter_open = false;
        self.image_context = Some(ImageContextMenu {
            photo_id: id,
            compare_pair,
            export_ids,
            position,
            selected: 0,
        });
        cx.notify();
    }

    /// Shift+F10 or the Menu key: the same menu for the current photo, placed
    /// over the middle of the photo area (there is no pointer position).
    pub(super) fn open_image_context_from_keyboard(&mut self, cx: &mut gpui::Context<Self>) {
        let Some(id) = self.review_photo().map(|photo| photo.id) else {
            return;
        };
        let left = self.docks.library;
        let width = menu_width();
        let center = self.docks.center.max(width);
        let x = left + ((center - width) / 2.).max(0.);
        let y = (self.workspace_size.1 / 3.).max(ui::TITLE_HEIGHT + ui::TOOLBAR_HEIGHT);
        self.open_image_context(id, point(px(x), px(y)), cx);
    }

    fn run_image_action(
        &mut self,
        action: ImageAction,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(menu) = self.image_context.take() else {
            return;
        };
        match action {
            ImageAction::ExportOne { .. } => self.choose_selected_export(vec![menu.photo_id], cx),
            ImageAction::ExportSelection => self.choose_selected_export(menu.export_ids, cx),
            ImageAction::Reveal => {
                if let Some(photo) = self
                    .photo_index
                    .get(&menu.photo_id)
                    .map(|&i| &self.photos[i])
                {
                    if let Err(error) = photo.require_local(reveal_label()) {
                        self.error = Some(error.to_string().into());
                    } else {
                        cx.reveal_path(&photo.path);
                    }
                }
            }
            ImageAction::Review | ImageAction::Survey => {
                // Explicit image actions always open the complete collection.
                // Enter/L on a multi-selection are the subset-review gesture.
                if self.review_subset.take().is_some() {
                    self.rebuild(Some(menu.photo_id));
                }
                if let Some(position) = self.visible_position(menu.photo_id) {
                    self.selected = position;
                    self.reference_focus = false;
                }
                self.change_photo_view(
                    if matches!(action, ImageAction::Review) {
                        ViewMode::Loupe
                    } else {
                        ViewMode::Survey
                    },
                    false,
                );
            }
            ImageAction::Compare => {
                if self.visible_position(menu.photo_id).is_none()
                    || menu.compare_pair.is_some_and(|ids| {
                        ids.iter().any(|&id| self.visible_position(id).is_none())
                    })
                {
                    self.announce(
                        "The photos to compare are no longer in this view",
                        Tone::Warning,
                    );
                } else {
                    self.enter_photo_view(ViewMode::Compare, true, menu.compare_pair);
                }
            }
            ImageAction::Pick
            | ImageAction::Reject
            | ImageAction::Reset
            | ImageAction::Trash
            | ImageAction::PermanentDelete
            | ImageAction::Rename
            | ImageAction::Rating(_)
            | ImageAction::Label(_)
                if !self.target_context_photo(menu.photo_id) =>
            {
                self.announce("That photo is no longer in this view", Tone::Warning);
            }
            ImageAction::Pick => self.execute(Cmd::Flag(Flag::Pick), window, cx),
            ImageAction::Reject => self.execute(Cmd::Flag(Flag::Reject), window, cx),
            ImageAction::Reset => self.execute(Cmd::ResetDecision, window, cx),
            ImageAction::Trash => self.execute(Cmd::Trash(true), window, cx),
            ImageAction::PermanentDelete => self.execute(Cmd::PermanentDelete, window, cx),
            ImageAction::Rename => self.execute(Cmd::Rename, window, cx),
            ImageAction::Rating(stars) => self.execute(Cmd::Rating(stars), window, cx),
            ImageAction::Label(label) => self.execute(Cmd::Label(label), window, cx),
        }
        cx.notify();
    }

    /// Decision actions act on the review target or the batch selection.
    /// The catalog may rebuild while the menu is open (writes, imports,
    /// filters), so re-aim at the clicked photo first; false when it left
    /// the view.
    fn target_context_photo(&mut self, id: i64) -> bool {
        if self.mode == ViewMode::Grid && self.multi.contains(&id) {
            return true;
        }
        if self.review_photo().map(|p| p.id) == Some(id) {
            return true;
        }
        if self.mode == ViewMode::Compare && self.reference == Some(id) {
            self.multi.clear();
            self.reference_focus = true;
            return self.review_photo().is_some();
        }
        let Some(position) = self.visible_position(id) else {
            return false;
        };
        self.multi.clear();
        if self.mode == ViewMode::Grid {
            self.multi.insert(id);
        }
        self.selected = position;
        self.reference_focus = false;
        self.selection_anchor = Some(id);
        true
    }

    /// The menu's rows: open / decide / export and files / delete.
    /// Survey is named for the burst only when the photo is in one, and
    /// "Open in Review" is offered only outside Review (R4-catalog-06).
    fn image_menu_rows(&self) -> Vec<MenuRow> {
        use ImageAction as A;
        let open = (self.mode != ViewMode::Loupe).then_some(MenuRow::Action(A::Review));
        let export = self.filter != Filter::Trash;
        let batch = self
            .image_context
            .as_ref()
            .is_some_and(|menu| menu.export_ids.len() > 1);
        let video = self
            .image_context
            .as_ref()
            .and_then(|menu| self.photo_index.get(&menu.photo_id))
            .is_some_and(|&i| shadowroom::videos::is_video(&self.photos[i].path));
        open.into_iter()
            .chain([
                MenuRow::Action(A::Survey),
                MenuRow::Action(A::Compare),
                MenuRow::Separator,
                MenuRow::Action(A::Pick),
                MenuRow::Action(A::Reject),
                MenuRow::Ratings,
                MenuRow::Labels,
                MenuRow::Action(A::Reset),
                MenuRow::Separator,
            ])
            .chain(export.then_some(MenuRow::Action(A::ExportOne { video, batch })))
            .chain((export && batch).then_some(MenuRow::Action(A::ExportSelection)))
            .chain([
                MenuRow::Action(A::Reveal),
                MenuRow::Action(A::Rename),
                MenuRow::Separator,
                MenuRow::Action(A::Trash),
                MenuRow::Action(A::PermanentDelete),
            ])
            .collect()
    }

    /// The rows Up/Down/Enter move through, in order.
    fn image_menu_actions(&self) -> Vec<ImageAction> {
        self.image_menu_rows()
            .into_iter()
            .filter_map(|row| match row {
                MenuRow::Action(action) => Some(action),
                _ => None,
            })
            .collect()
    }

    pub(super) fn image_context_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let actions = self.image_menu_actions();
        let Some(menu) = self.image_context.as_mut() else {
            return;
        };
        let keystroke = &event.keystroke;
        let plain = !keystroke.modifiers.control
            && !keystroke.modifiers.platform
            && !keystroke.modifiers.alt;
        let last = actions.len().saturating_sub(1);
        match keystroke.key.as_str() {
            "e" if (keystroke.modifiers.control || keystroke.modifiers.platform)
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.shift
                && self.filter != Filter::Trash =>
            {
                self.run_image_action(ImageAction::ExportSelection, window, cx);
            }
            // Shift+F10 / Menu again closes it, as GTK and macOS menus do.
            "escape" | "menu" => self.image_context = None,
            "f10" if keystroke.modifiers.shift => self.image_context = None,
            "up" => menu.selected = menu.selected.checked_sub(1).unwrap_or(last),
            "down" => {
                menu.selected = if menu.selected >= last {
                    0
                } else {
                    menu.selected + 1
                }
            }
            "home" => menu.selected = 0,
            "end" => menu.selected = last,
            "enter" | "space" => {
                if let Some(&action) = actions.get(menu.selected) {
                    self.run_image_action(action, window, cx);
                }
            }
            key if plain => {
                if let Some(action) = ImageAction::for_key(key, keystroke.modifiers.shift) {
                    self.run_image_action(action, window, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn image_context_bounds(&self) -> (f32, f32, f32, f32) {
        let rows: f32 = self.image_menu_rows().iter().map(|row| row.height()).sum();
        let height = MENU_HEADER + MENU_PADDING * 2. + rows;
        let width = menu_width();
        let position = self.image_context.as_ref().map(|menu| menu.position);
        let x = position.map_or(0., |p| f32::from(p.x));
        let y = position.map_or(0., |p| f32::from(p.y));
        (
            x.clamp(0., (self.workspace_size.0 - width - 2.).max(0.)),
            y.clamp(0., (self.workspace_size.1 - height - 2.).max(0.)),
            width,
            height,
        )
    }

    pub(super) fn image_context_state(&self) -> Value {
        let Some(menu) = &self.image_context else {
            return Value::Null;
        };
        let (x, y, width, height) = self.image_context_bounds();
        let in_burst = self.burst_slot(menu.photo_id).is_some();
        let mut top = y + MENU_PADDING + MENU_HEADER;
        let mut actions = Vec::new();
        for row in self.image_menu_rows() {
            if let MenuRow::Action(action) = row {
                actions.push(
                    json!({"label":action.label(in_burst),"keys":shortcut(action.keys()),
                    "x":x+width/2.,"y":top+MENU_ROW/2.}),
                );
            }
            top += row.height();
        }
        json!({"photo_id":menu.photo_id,"selection_count":self.multi.len().max(1),
            "bounds":{"x":x,"y":y,"width":width,"height":height},"selected":menu.selected,
            "actions":actions})
    }

    /// One action row: icon, label, check for the current flag, keycap.
    fn image_menu_row(
        &self,
        action: ImageAction,
        index: usize,
        selected: bool,
        checked: bool,
        in_burst: bool,
        cx: &mut gpui::Context<Self>,
    ) -> Stateful<Div> {
        let destructive = action == ImageAction::PermanentDelete;
        let error = self.c("error", "#d46a6a");
        div()
            .id(("image-action", index))
            .h(px(MENU_ROW))
            .flex_shrink_0()
            .px(px(space::SM))
            .flex()
            .items_center()
            .gap(px(space::SM))
            .cursor_pointer()
            .when(selected, |row| row.bg(self.selected_bg()))
            .when(!selected, |row| row.hover(|row| row.bg(self.hover_bg())))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    if let Some(menu) = this.image_context.as_mut() {
                        menu.selected = index;
                    }
                    cx.notify();
                }
            }))
            .child(
                icon(
                    action.icon(),
                    if destructive {
                        error
                    } else {
                        self.icon_muted()
                    },
                )
                .size(px(14.)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    // On the selection fill the error colour falls below 4.5:1
                    // in dark themes, so the highlighted row's label turns to
                    // text colour; the warning icon keeps the error colour.
                    .when(destructive && !selected, |s| s.text_color(error))
                    .child(action.label(in_burst)),
            )
            .child(div().w(px(16.)).flex_shrink_0().when(checked, |s| {
                s.child(icon("check", self.text()).size(px(14.)))
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .child(self.keycaps(action.keys())),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.run_image_action(action, window, cx);
            }))
    }

    /// The Rating or Label row: a caption, one chip per value (the current
    /// one outlined), and the digit keys that set it.
    fn image_menu_chips(
        &self,
        ratings: bool,
        current: Option<u8>,
        cx: &mut gpui::Context<Self>,
    ) -> Div {
        let action = if ratings {
            ImageAction::Rating(0)
        } else {
            ImageAction::Label(ColorLabel::None)
        };
        let mut chips = div().flex().items_center().gap(px(space::XS));
        let values: Vec<ImageAction> = if ratings {
            (0..=5).map(ImageAction::Rating).collect()
        } else {
            [
                ColorLabel::None,
                ColorLabel::Red,
                ColorLabel::Yellow,
                ColorLabel::Green,
                ColorLabel::Blue,
                ColorLabel::Purple,
            ]
            .map(ImageAction::Label)
            .to_vec()
        };
        for value in values {
            let (id, on, tip) = match value {
                ImageAction::Rating(stars) => (
                    stars as usize,
                    current == Some(stars),
                    if stars == 0 {
                        "No stars".to_string()
                    } else {
                        plural(stars as usize, "star", "stars")
                    },
                ),
                ImageAction::Label(label) => (
                    10 + label as usize,
                    current == Some(label as u8),
                    Self::label_tip(label),
                ),
                _ => continue,
            };
            // A box means "a key" everywhere, so the current rating takes
            // the selected fill (as choice-group segments do) and the current
            // label the inspector swatch's ring with an inset gap.
            let ring = on && matches!(value, ImageAction::Label(_));
            let mut chip = div()
                .id(("image-menu-chip", id))
                .size(px(MENU_CHIP))
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(if ring {
                    self.text()
                } else {
                    transparent_black()
                })
                .cursor_pointer()
                .when(on && !ring, |s| s.bg(self.selected_bg()))
                .when(!on, |s| s.hover(|s| s.bg(self.hover_bg())))
                .tooltip(self.tip(&tip, ""));
            chip = match value {
                ImageAction::Rating(0) => chip
                    .text_color(if on { self.text() } else { self.muted() })
                    .child("–"),
                ImageAction::Rating(stars) => chip
                    .text_size(ui::font(ui::text::LABEL))
                    .text_color(if on { self.text() } else { self.muted() })
                    .child(stars.to_string()),
                // The same mark as the inspector's swatch: the key, or
                // Purple's dot (R5-design-01).
                ImageAction::Label(label) => match self.label_color(label) {
                    Some(color) => chip.child(
                        div()
                            .size(px(MENU_CHIP - 2. * space::XS))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(color)
                            .text_size(ui::font(ui::text::MICRO))
                            .line_height(ui::font(ui::text::MICRO))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(self.c("shadowroom.label.text", "#0f0f0f"))
                            .child(self.label_mark(label)),
                    ),
                    None => chip.child(
                        div()
                            .size(px(MENU_CHIP - 2. * space::XS))
                            .border_1()
                            .border_color(self.control_border()),
                    ),
                },
                _ => chip,
            };
            chips = chips.child(chip.on_click(cx.listener(move |this, _, window, cx| {
                this.run_image_action(value, window, cx);
            })));
        }
        div()
            .h(px(MENU_ROW))
            .flex_shrink_0()
            .px(px(space::SM))
            .flex()
            .items_center()
            .gap(px(space::SM))
            .child(icon(action.icon(), self.icon_muted()).size(px(14.)))
            .child(
                div()
                    .w(px(ui::scaled(48.)))
                    .flex_shrink_0()
                    .text_color(self.muted())
                    .child(action.label(false)),
            )
            .child(div().flex_1().flex().child(chips))
            .child(self.keycaps(action.keys()))
    }

    pub(super) fn image_context_view(&self, cx: &mut gpui::Context<Self>) -> AnyElement {
        let menu = self.image_context.as_ref().expect("open image menu");
        let (x, y, width, _) = self.image_context_bounds();
        let title = if self.multi.len() > 1 {
            format!("{} selected", plural(self.multi.len(), "photo", "photos"))
        } else {
            self.photo_index
                .get(&menu.photo_id)
                .map(|&i| self.photos[i].filename.clone())
                .unwrap_or_else(|| "Image actions".into())
        };
        self.multi
            .summarise(self.decision_epoch, &self.columns, &self.photo_index);
        let (flag, rating, label) = self.multi.image_menu_checks(
            self.mode,
            menu.photo_id,
            self.decision_epoch,
            &self.photos,
            &self.photo_index,
        );
        let in_burst = self.burst_slot(menu.photo_id).is_some();
        let mut contents = self
            .menu_surface()
            .id("image-context-menu")
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(width))
            .p(px(MENU_PADDING))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h(px(MENU_HEADER))
                    .px(px(space::SM))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(self.muted())
                    .child(title),
            );
        let mut index = 0;
        for row in self.image_menu_rows() {
            contents = match row {
                MenuRow::Action(action) => {
                    let checked = match action {
                        ImageAction::Pick => flag == Some(Flag::Pick),
                        ImageAction::Reject => flag == Some(Flag::Reject),
                        _ => false,
                    };
                    let row = self.image_menu_row(
                        action,
                        index,
                        menu.selected == index,
                        checked,
                        in_burst,
                        cx,
                    );
                    index += 1;
                    contents.child(row)
                }
                MenuRow::Ratings => contents.child(self.image_menu_chips(true, rating, cx)),
                MenuRow::Labels => {
                    contents.child(self.image_menu_chips(false, label.map(|l| l as u8), cx))
                }
                MenuRow::Separator => contents.child(
                    div()
                        .flex_shrink_0()
                        .my(px(space::XS))
                        .h(px(ui::HAIRLINE))
                        .bg(self.c("border.variant", "#333333")),
                ),
            };
        }
        let menu = div()
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.image_context = None;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.image_context = None;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(contents);
        menu.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CatalogSelection, CatalogView, ColorLabel, Flag, Photo, SavedCatalog, ViewMode, neighbour,
    };

    #[test]
    fn review_subsets_preserve_visible_order_and_exclude_hidden_catalog_rows() {
        let photos: Vec<_> = (0..32)
            .map(|id| Photo {
                id,
                flag: if id == 7 { Flag::Pick } else { Flag::None },
                rating: u8::from(id == 2),
                ..Default::default()
            })
            .collect();
        let index = shadowroom::snapshot::positions(&photos);
        // A scoped duplicate view need not be in catalog order.
        let filtered = [7, 4, 11, 1, 2, 8, 3, 9, 6, 5, 10, 12, 15, 17, 20, 14];
        let mut positions = Vec::new();
        super::index_filtered_positions(&mut positions, photos.len(), &filtered);
        let subset = |ids: &[i64]| {
            CatalogView::subset(
                &ids.iter().copied().collect(),
                None,
                &filtered,
                &positions,
                &photos,
                &index,
            )
        };
        let pair = subset(&[2, 7]);
        assert_eq!(pair.rows, [7, 2]);
        assert_eq!((pair.reviewed, pair.picks), (2, 1));
        assert_eq!(subset(&[2, 25]).rows, [2]);
        let batch = subset(&[2, 4, 7, 12, 14, 25, 99]);
        assert_eq!(batch.rows, [7, 4, 2, 12, 14]);
        assert_eq!((batch.reviewed, batch.picks), (2, 1));
        let mut chosen = CatalogSelection::default();
        chosen.select_range(0..filtered.len(), false, 1, |i| &photos[filtered[i]]);
        for pos in [0, 3, 4, 9, 15] {
            chosen.toggle(pos, 1, &photos[filtered[pos]]);
            let fast = CatalogView::subset(
                &chosen,
                chosen.known_runs(None),
                &filtered,
                &positions,
                &photos,
                &index,
            );
            let expected = subset(&chosen.iter().copied().collect::<Vec<_>>());
            assert_eq!(fast.rows, expected.rows);
            assert_eq!(
                (fast.reviewed, fast.picks),
                (expected.reviewed, expected.picks)
            );
        }
    }

    #[test]
    fn filtered_comparison_preserves_displayed_order_only_for_the_exact_pair() {
        let ids = [5, 2].into_iter().collect();
        for (left, right, focus_left) in [(5, 2, false), (2, 5, true)] {
            let saved = super::FilteredPair::capture(&ids, left, focus_left).unwrap();
            assert_eq!(
                (saved.left, saved.right, saved.focus_left),
                (left, right, focus_left)
            );
            assert!(saved.matches(&ids));
            assert!(!saved.matches(&[left, 7].into_iter().collect()));
            assert!(!saved.matches(&[left, right, 7].into_iter().collect()));
        }
        assert!(super::FilteredPair::capture(&ids, 7, false).is_none());
        assert!(super::FilteredPair::capture(&[5, 2, 7].into_iter().collect(), 5, true).is_none());
    }

    #[test]
    fn catalog_restoration_requires_unchanged_membership_and_epoch() {
        let saved = SavedCatalog {
            selection: [1, 2].into_iter().collect(),
            epoch: 5,
            previous: None,
        };
        assert!(saved.reusable(5, false));
        assert!(!saved.reusable(6, false));
        assert!(!saved.reusable(5, true));
    }

    #[test]
    fn saved_catalog_tracks_visible_decisions_and_stops_after_a_view_change() {
        let mut photos: Vec<_> = (1..=3)
            .map(|id| Photo {
                id,
                ..Photo::default()
            })
            .collect();
        let mut selection = CatalogSelection::default();
        selection.select_range(0..2, false, 4, |i| &photos[i]);
        let mut saved = SavedCatalog {
            selection,
            epoch: 4,
            previous: Some(CatalogView {
                rows: vec![0, 1, 2],
                reviewed: 0,
                picks: 0,
            }),
        };
        saved.advance_epoch(5); // Enter the subset.
        for (epoch, i, flag, rating, reviewed, picks) in [
            (5, 0, Flag::Pick, 0, 1, 1),
            (6, 1, Flag::Reject, 0, 2, 1),
            (7, 0, Flag::None, 4, 2, 0),
            (8, 1, Flag::None, 0, 1, 0),
            (9, 0, Flag::None, 0, 0, 0),
        ] {
            let before = super::Decision::from(&photos[i]);
            let was_reviewed = !super::Filter::Unrated.accepts(&photos[i]);
            photos[i].rating = rating;
            photos[i].flag = flag;
            saved.record_visible_edit(epoch, before, was_reviewed, &photos[i]);
            assert!(saved.reusable(epoch + 1, false));
            let view = saved.previous.as_ref().unwrap();
            assert_eq!((view.reviewed, view.picks), (reviewed, picks));
            let actual = saved
                .selection
                .summary(epoch + 1, &photos, &Default::default());
            let mut expected = super::SelectionSummary::default();
            expected.add(&photos[0]);
            expected.add(&photos[1]);
            assert_eq!(actual, Some(expected));
        }
        let before = super::Decision::from(&photos[0]);
        photos[0].flag = Flag::Pick;
        saved.record_visible_edit(11, before, false, &photos[0]);
        assert!(!saved.reusable(12, false));
        assert_eq!(saved.previous.unwrap().picks, 0);
    }

    #[test]
    fn image_menu_checks_follow_the_batch_and_its_decision_epoch() {
        let mut photos: Vec<_> = (1..=3)
            .map(|id| Photo {
                id,
                flag: Flag::Pick,
                rating: 4,
                label: ColorLabel::Red,
                ..Default::default()
            })
            .collect();
        photos[2].flag = Flag::Reject;
        photos[2].label = ColorLabel::None;
        let index = shadowroom::snapshot::positions(&photos);
        let mut selected: CatalogSelection = [1, 2].into_iter().collect();
        let checks = |batch: &CatalogSelection, mode, id, epoch, photos: &[Photo]| {
            batch.image_menu_checks(mode, id, epoch, photos, &index)
        };
        let picked = (Some(Flag::Pick), Some(4), Some(ColorLabel::Red));
        assert_eq!(checks(&selected, ViewMode::Grid, 1, 0, &photos), picked);
        assert!(selected.summary.borrow().is_some());
        assert_eq!(
            checks(&selected, ViewMode::Grid, 3, 0, &photos),
            (Some(Flag::Reject), Some(4), Some(ColorLabel::None))
        );

        // Same selection size, clicked ID and epoch, different members.
        selected.remove(&2);
        selected.insert(3);
        assert_eq!(
            checks(&selected, ViewMode::Grid, 1, 0, &photos),
            (None, Some(4), None)
        );
        for mode in [ViewMode::Loupe, ViewMode::Compare, ViewMode::Survey] {
            assert_eq!(checks(&selected, mode, 1, 0, &photos), picked);
        }
        photos[2].rating = 0;
        assert_eq!(
            checks(&selected, ViewMode::Grid, 1, 1, &photos),
            (None, None, None)
        );
    }

    #[test]
    fn image_menu_checks_distinguish_an_unmarked_photo_from_missing_targets() {
        let photos = [Photo {
            id: 1,
            ..Default::default()
        }];
        let index = shadowroom::snapshot::positions(&photos);
        for ids in [vec![1], vec![2], vec![2, 3]] {
            let id = ids[0];
            let selected: CatalogSelection = ids.into_iter().collect();
            let expected = if id == 1 {
                (Some(Flag::None), Some(0), Some(ColorLabel::None))
            } else {
                (None, None, None)
            };
            assert_eq!(
                selected.image_menu_checks(ViewMode::Grid, id, 0, &photos, &index),
                expected
            );
        }
    }

    #[test]
    fn comparison_needs_a_distinct_neighbour_even_at_the_end() {
        assert_eq!(neighbour(0, 0), None);
        assert_eq!(neighbour(0, 1), None);
        assert_eq!(neighbour(2, 2), None);
        assert_eq!(neighbour(0, 2), Some(1));
        assert_eq!(neighbour(1, 2), Some(0));
        assert_eq!(neighbour(4, 8), Some(5));
        assert_eq!(neighbour(7, 8), Some(6));
    }
}
