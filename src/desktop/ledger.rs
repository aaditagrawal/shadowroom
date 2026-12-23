//! Cull ledger: one thin track for every frame in the view, not just the
//! filmstrip's window, read like an account book. Unreviewed frames are a
//! hairline rail; reviewed frames without a flag a short grey bar on it; picks
//! stand above the line and rejects hang below it, so the two read apart by
//! shape as well as colour. A short accent playhead marks the current frame
//! (the accent's only use here); the selected frames (the multi-selection, or
//! the current frame alone) sit on a neutral grey plate, the same plate the
//! filmstrip puts behind selected thumbnails. When the track is not laid out over the
//! filmstrip's cells, a hairline bracket shows the visible strip or grid rows.
//! Clicking or dragging along the track jumps to that frame.
//!
//! Cost is bounded by the track's width, not the catalog: frames fold into at
//! most one cell per [`BUCKET`] pixels (majority vote, ties to the decided
//! state; a cell still holding an unreviewed frame keeps a 1 px notch), the
//! cells are cached per decision epoch, and one canvas paints them as
//! run-length quads, so 50k photos add no layout nodes.

use super::*;

/// Narrowest cell, in logical pixels, once frames share cells.
pub(super) const BUCKET: f32 = 2.;
/// A frame keeps its own cell, separated by a 1 px gap, while each frame gets
/// at least this many pixels.
pub(super) const FRAME_MIN: f32 = 4.;
/// The track's full extent: a pick's 4 px bar above the rail line through a
/// reject's 4 px bar below it (they share the rail's row).
pub(super) const TRACK: f32 = 7.;
/// Rows from the track's top edge to the rail line.
const RAIL: f32 = 3.;
/// The playhead's overshoot above and below the track.
const OVERSHOOT: f32 = 2.;
/// Height of the ledger's hit area: track plus breathing room. The Catalog
/// draws it as its own band under the decision bar; the filmstrip hosts it in
/// its top padding.
pub(super) const BAND: f32 = 16.;
/// Track's top edge inside the band.
pub(super) const TRACK_TOP: f32 = 4.;
/// Lights-out: the decision bar and filmstrip fold into this band along the
/// window's bottom edge.
pub(super) const LIGHTS_OUT_BAND: f32 = 8.;
/// A free-standing track keeps 1 px gaps between frames only while cells are
/// narrower than this; wider cells run together, so they never read as labels
/// for the thumbnails below (R4-review-01).
const GAP_BELOW: f32 = 12.;
/// The Catalog's band under the decision bar, hairline included.
pub(super) const ROW_HEIGHT: f32 = ui::HAIRLINE + BAND;

/// (decision epoch, frames, cells) a cached ledger was built for.
pub(super) type CacheKey = (u64, usize, usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Mark {
    Unreviewed = 0,
    /// Rated or labelled, no flag.
    Reviewed = 1,
    Pick = 2,
    Reject = 3,
}

/// By number, as the kernels write them.
const MARKS: [Mark; 4] = [Mark::Unreviewed, Mark::Reviewed, Mark::Pick, Mark::Reject];

impl Mark {
    /// Rows of the track this mark fills: (top offset, height).
    fn rows(self) -> (f32, f32) {
        match self {
            Self::Unreviewed => (RAIL, 1.),
            Self::Reviewed => (RAIL - 1., 3.),
            Self::Pick => (0., RAIL + 1.),
            Self::Reject => (RAIL, TRACK - RAIL),
        }
    }
    pub(super) fn of(photo: &Photo) -> Self {
        match photo.flag {
            Flag::Reject => Self::Reject,
            Flag::Pick => Self::Pick,
            Flag::None if Filter::Unrated.accepts(photo) => Self::Unreviewed,
            Flag::None => Self::Reviewed,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Ledger {
    pub frames: usize,
    /// One mark per cell; `cells.len() == frames` while frames keep their own cell.
    pub cells: Vec<Mark>,
    /// Bucketed cells only: how many frames of each mark a cell holds, so a
    /// decision updates its cell without another pass over the view.
    counts: Vec<[u32; 4]>,
    /// Per-frame cells only: a burst or duplicate set starts or ends before this cell.
    pub breaks: Vec<bool>,
    pub picks: usize,
    pub rejects: usize,
    pub reviewed: usize,
    painted: RefCell<Option<Rc<PaintedMarks>>>,
}

/// Cursor, selection, and theme changes leave mark geometry intact. A canvas
/// holds only this projection, so it never forces a copy of the decision ledger.
#[derive(Debug, PartialEq)]
struct PaintedMarks {
    track: Track,
    quads: Vec<(f32, f32, Mark)>,
    notches: Vec<f32>,
}

/// A filtered edit and Undo can restore the old length before a redraw.
/// Only advance the cached epoch for edits that keep the same rows.
pub(super) fn update_cached(
    cache: &mut Option<(CacheKey, Rc<Ledger>)>,
    epoch: u64,
    membership_changed: bool,
    changes: Vec<(usize, Mark, Mark)>,
) {
    if membership_changed {
        *cache = None;
    } else if let Some(((when, ..), ledger)) = cache
        && *when == epoch
    {
        let ledger = Rc::make_mut(ledger);
        for (position, before, after) in changes {
            ledger.update(position, before, after);
        }
        *when = epoch.wrapping_add(1);
    }
}

impl Ledger {
    fn painted_marks(&self, track: Track) -> Rc<PaintedMarks> {
        let mut cached = self.painted.borrow_mut();
        if let Some(marks) = &*cached
            && marks.track == track
        {
            return marks.clone();
        }
        let marks = Rc::new(PaintedMarks {
            track,
            quads: quads(self, track),
            notches: notches(self, track),
        });
        *cached = Some(marks.clone());
        marks
    }

    /// One frame's mark changed in place (same view, same order).
    pub(super) fn update(&mut self, frame: usize, before: Mark, after: Mark) {
        if before == after || frame >= self.frames || self.cells.is_empty() {
            return;
        }
        *self.painted.get_mut() = None;
        for (mark, delta) in [(before, -1isize), (after, 1)] {
            match mark {
                Mark::Pick => self.picks = self.picks.saturating_add_signed(delta),
                Mark::Reject => self.rejects = self.rejects.saturating_add_signed(delta),
                _ => {}
            }
            if mark != Mark::Unreviewed {
                self.reviewed = self.reviewed.saturating_add_signed(delta);
            }
        }
        if self.counts.is_empty() {
            self.cells[frame] = after;
            return;
        }
        let cell = cell_of(frame, self.frames, self.cells.len());
        let counts = &mut self.counts[cell];
        counts[before as usize] = counts[before as usize].saturating_sub(1);
        counts[after as usize] += 1;
        self.cells[cell] = majority(*counts);
    }
}

/// Cells for `frames` frames across `width` pixels.
pub(super) fn cell_count(frames: usize, width: f32) -> usize {
    if frames == 0 || width < 1. {
        return 0;
    }
    if frames as f32 * FRAME_MIN <= width {
        frames
    } else {
        ((width / BUCKET).floor() as usize).clamp(1, frames)
    }
}

/// First frame of cell `cell` (cells split frames as evenly as integers allow).
fn cell_start(cell: usize, frames: usize, cells: usize) -> usize {
    (cell as u128 * frames as u128 / cells.max(1) as u128) as usize
}

/// Cell holding `frame`.
fn cell_of(frame: usize, frames: usize, cells: usize) -> usize {
    if frames == 0 || cells == 0 {
        return 0;
    }
    // Inverse of cell_start: the last cell whose start is <= frame.
    let guess = ((frame as u128 * cells as u128) / frames as u128) as usize;
    let mut cell = guess.min(cells - 1);
    while cell + 1 < cells && cell_start(cell + 1, frames, cells) <= frame {
        cell += 1;
    }
    while cell > 0 && cell_start(cell, frames, cells) > frame {
        cell -= 1;
    }
    cell
}

/// Horizontal layout of a track: its width and the gap between per-frame
/// cells (1 px on a free-standing track; the filmstrip's gap when the track
/// sits exactly over the strip's frames). Bucketed tracks have no gaps.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Track {
    pub width: f32,
    pub gap: f32,
}

impl Track {
    /// A track that is not laid out over the filmstrip's cells.
    pub(super) fn free(width: f32, frames: usize) -> Self {
        let pitch = width / frames.max(1) as f32;
        Self {
            width,
            gap: if pitch < GAP_BELOW { 1. } else { 0. },
        }
    }
    /// x-range of frames `start..end` on this track, for the window bracket.
    pub(super) fn span(self, start: usize, end: usize, frames: usize, cells: usize) -> (f32, f32) {
        if self.per_frame(frames, cells) {
            let pitch = self.pitch(frames);
            (
                (start as f32 * pitch).round(),
                (end as f32 * pitch - self.gap).round(),
            )
        } else {
            let edge = |frame: usize| (self.width * frame as f32 / frames.max(1) as f32).round();
            (edge(start), edge(end))
        }
    }
    /// Whether `frames` frames keep their own cells (and gaps) at this width.
    fn per_frame(self, frames: usize, cells: usize) -> bool {
        cells == frames && frames > 0 && self.width / frames as f32 >= FRAME_MIN
    }
    /// Keep both ends of the bracket legible even when a whole screen of
    /// thumbnails maps to less than one pixel in a large library.
    fn bracket(self, start: usize, end: usize, frames: usize, cells: usize) -> (f32, f32) {
        let (left, right) = self.span(start, end, frames, cells);
        let width = 7_f32.min(self.width);
        if right - left >= width {
            return (left, right);
        }
        let x = ((left + right - width) / 2.)
            .round()
            .clamp(0., self.width - width);
        (x, x + width)
    }
    /// Distance between per-frame cell starts.
    fn pitch(self, frames: usize) -> f32 {
        (self.width + self.gap) / frames.max(1) as f32
    }
    /// Frame under `x` pixels from the track's left edge (clamped to the ends).
    pub(super) fn frame_at(self, x: f32, frames: usize) -> usize {
        if frames == 0 || self.width <= 0. {
            return 0;
        }
        let pitch = self.pitch(frames);
        // A click in a gap belongs to the nearer frame.
        (((x + self.gap / 2.) / pitch).floor().max(0.) as usize).min(frames - 1)
    }
    /// Playhead for `frame`: (x, width), centred on the frame's own cell.
    pub(super) fn playhead(self, frame: usize, frames: usize) -> (f32, f32) {
        let pitch = self.pitch(frames);
        let centre = frame as f32 * pitch + (pitch - self.gap) / 2.;
        let w = 2.;
        (
            (centre - w / 2.)
                .round()
                .clamp(0., (self.width - w).max(0.)),
            w,
        )
    }
}

/// A uniform view only needs a pass over the visible buckets. Keep their
/// exact sizes so a later in-place edit can change the majority.
fn uniform_buckets(frames: usize, cells: usize, mark: Mark) -> Ledger {
    debug_assert!(cells > 0 && cells < frames);
    Ledger {
        frames,
        picks: if mark == Mark::Pick { frames } else { 0 },
        rejects: if mark == Mark::Reject { frames } else { 0 },
        reviewed: if mark == Mark::Unreviewed { 0 } else { frames },
        cells: vec![mark; cells],
        counts: (0..cells)
            .map(|i| {
                let n = cell_start(i + 1, frames, cells) - cell_start(i, frames, cells);
                let mut counts = [0; 4];
                counts[mark as usize] = n as u32;
                counts
            })
            .collect(),
        ..Ledger::default()
    }
}

/// [`build`] for cells that share the photos at `rows` of the catalog.
fn shared_cells(rows: &[usize], marks: &[u16], cells: usize) -> Option<Ledger> {
    let found = kernels::ledger_cells(rows, marks, cells)?;
    let [picks, rejects, reviewed] = found.totals.map(|n| n as usize);
    Some(Ledger {
        frames: rows.len(),
        cells: found
            .kinds
            .iter()
            .map(|&kind| MARKS[kind as usize])
            .collect(),
        counts: found.counts,
        picks,
        rejects,
        reviewed,
        ..Ledger::default()
    })
}

/// Folds `frames` marks into `cells` cells. `group` is called only while frames
/// keep their own cell, so bucketed catalogs never look up burst membership.
pub(super) fn build(
    frames: usize,
    cells: usize,
    mark: impl Fn(usize) -> Mark,
    group: impl Fn(usize) -> Option<usize>,
) -> Ledger {
    let mut ledger = Ledger {
        frames,
        cells: Vec::with_capacity(cells),
        ..Ledger::default()
    };
    if frames == 0 || cells == 0 {
        return ledger;
    }
    let per_frame = cells == frames;
    let mut counts = [0usize; 4];
    let mut cell = 0;
    let mut end = cell_start(1, frames, cells);
    let mut previous_group = None;
    for frame in 0..frames {
        let m = mark(frame);
        match m {
            Mark::Pick => ledger.picks += 1,
            Mark::Reject => ledger.rejects += 1,
            _ => {}
        }
        ledger.reviewed += usize::from(m != Mark::Unreviewed);
        if per_frame {
            let g = group(frame);
            ledger.breaks.push(frame > 0 && g != previous_group);
            previous_group = g;
            ledger.cells.push(m);
            continue;
        }
        counts[m as usize] += 1;
        if frame + 1 == end {
            ledger.cells.push(majority(counts));
            ledger.counts.push(counts.map(|n| n as u32));
            counts = [0; 4];
            cell += 1;
            end = cell_start(cell + 1, frames, cells);
        }
    }
    ledger
}

/// The most common mark; ties go to the more decided state.
fn majority<T: PartialOrd + Copy>(counts: [T; 4]) -> Mark {
    let mut best = Mark::Unreviewed;
    for (i, mark) in [Mark::Reviewed, Mark::Pick, Mark::Reject]
        .into_iter()
        .enumerate()
    {
        if counts[i + 1] >= counts[best as usize] {
            best = mark;
        }
    }
    best
}

/// x of a 1 px notch for every bucketed cell that still holds an unreviewed
/// frame under a decided majority (R4-review-05): one skipped frame in a run
/// of picks never disappears from the rail. Per-frame cells need none.
pub(super) fn notches(ledger: &Ledger, track: Track) -> Vec<f32> {
    let cells = ledger.cells.len();
    if ledger.counts.is_empty() || cells == 0 || track.width < 1. {
        return Vec::new();
    }
    ledger
        .cells
        .iter()
        .zip(&ledger.counts)
        .enumerate()
        .filter(|(_, (mark, counts))| **mark != Mark::Unreviewed && counts[0] > 0)
        .map(|(i, _)| (track.width * i as f32 / cells as f32).round())
        .collect()
}

/// Painted rectangles as (x, width, mark) from the track's left edge.
/// Per-frame cells keep their gaps (3 px where a burst starts or ends on a
/// free-standing track); bucketed cells merge into edge-to-edge runs with
/// integral edges, so neighbours never overlap or leave sub-pixel seams.
pub(super) fn quads(ledger: &Ledger, track: Track) -> Vec<(f32, f32, Mark)> {
    let cells = ledger.cells.len();
    let mut out: Vec<(f32, f32, Mark)> = Vec::new();
    if cells == 0 || track.width < 1. {
        return out;
    }
    if track.per_frame(ledger.frames, cells) {
        let pitch = track.pitch(cells);
        for (i, &mark) in ledger.cells.iter().enumerate() {
            let mut x0 = (i as f32 * pitch).round();
            let x1 = (i as f32 * pitch + pitch - track.gap).round();
            if track.gap < 2. && ledger.breaks.get(i).copied().unwrap_or(false) && x1 - x0 >= 8. {
                x0 += 2.;
            }
            if x1 > x0 {
                out.push((x0, x1 - x0, mark));
            }
        }
        return out;
    }
    let kinds: Vec<u8> = ledger.cells.iter().map(|&mark| mark as u8).collect();
    let Some((edges, kinds)) = kernels::ledger_quads(&kinds, track.width) else {
        return shared_quads(&ledger.cells, track.width);
    };
    let quads = edges.into_iter().zip(kinds);
    quads
        .map(|([x, w], kind)| (x, w, MARKS[kind as usize]))
        .collect()
}

fn shared_quads(cells: &[Mark], width: f32) -> Vec<(f32, f32, Mark)> {
    let mut out: Vec<(f32, f32, Mark)> = Vec::new();
    let edge = |c: usize| (width * c as f32 / cells.len() as f32).round();
    for (i, &mark) in cells.iter().enumerate() {
        let (x0, x1) = (edge(i), edge(i + 1));
        if x1 <= x0 {
            continue;
        }
        match out.last_mut() {
            Some((x, w, m)) if *m == mark && (*x + *w - x0).abs() < 0.5 => *w = x1 - *x,
            _ => out.push((x0, x1 - x0, mark)),
        }
    }
    out
}

/// Sorted frame positions folded into maximal runs `[start, end)`.
pub(super) fn selection_runs(positions: impl IntoIterator<Item = usize>) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for position in positions {
        match runs.last_mut() {
            Some((_, end)) if position <= *end => *end = (*end).max(position + 1),
            _ => runs.push((position, position + 1)),
        }
    }
    runs
}

/// x-ranges (x, width) of the selection plate behind the track: one per run,
/// so a contiguous selection reads as one grey band across per-frame gaps.
/// A run narrower than [`BUCKET`] on a bucketed track keeps a 2 px plate
/// centred on it, so one selected frame among thousands never vanishes.
pub(super) fn selection_quads(
    runs: &[(usize, usize)],
    track: Track,
    frames: usize,
    cells: usize,
) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = Vec::new();
    if frames == 0 || track.width < 1. {
        return out;
    }
    for &(start, end) in runs {
        let (start, end) = (start.min(frames), end.min(frames));
        if end <= start {
            continue;
        }
        let (mut x0, mut x1) = track.span(start, end, frames, cells);
        if x1 - x0 < BUCKET {
            let centre = (x0 + x1) / 2.;
            x0 = (centre - BUCKET / 2.)
                .round()
                .clamp(0., (track.width - BUCKET).max(0.));
            x1 = x0 + BUCKET;
        }
        match out.last_mut() {
            Some((x, w)) if x0 <= *x + *w => *w = (*w).max(x1 - *x),
            _ => out.push((x0, x1 - x0)),
        }
    }
    out
}

/// The selection owns this projection. Membership changes and view rebuilds
/// drop it, while the cursor or a resize can change the projection alone.
pub(super) struct SelectionPlates {
    key: (Track, usize, usize, usize),
    quads: Vec<(f32, f32)>,
    count: usize,
}

impl CatalogSelection {
    fn selection_plates(
        &self,
        track: Track,
        frames: usize,
        cells: usize,
        current: usize,
        id_at: impl Fn(usize) -> i64,
        visible_position: impl Fn(i64) -> Option<usize>,
    ) -> Rc<SelectionPlates> {
        let key = (track, frames, cells, current);
        let mut cache = self.plates.borrow_mut();
        if let Some(plates) = &*cache
            && plates.key == key
        {
            return plates.clone();
        }
        let runs = if frames == 0 {
            Vec::new()
        } else if self.len() < 2 {
            vec![(current, current + 1)]
        } else if let Some(runs) = self.known_runs(Some(current)) {
            runs
        } else if self.len() >= frames / 4 {
            selection_runs((0..frames).filter(|&pos| pos == current || self.contains(&id_at(pos))))
        } else {
            let mut positions: Vec<_> = self
                .iter()
                .copied()
                .filter_map(visible_position)
                .chain([current])
                .collect();
            positions.sort_unstable();
            selection_runs(positions)
        };
        let count = runs.iter().map(|(start, end)| end - start).sum();
        let plates = Rc::new(SelectionPlates {
            key,
            quads: selection_quads(&runs, track, frames, cells),
            count,
        });
        *cache = Some(plates.clone());
        plates
    }
}

impl Workspace {
    /// Group publication can change breaks without changing any decisions
    /// or the visible order. Bucketed tracks never draw those breaks.
    pub(super) fn invalidate_ledger_groups(&mut self) {
        let cached = self.ledger_cache.get_mut();
        if !self.duplicates_only
            && cached
                .as_ref()
                .is_some_and(|((_, frames, cells), _)| frames == cells)
        {
            *cached = None;
        }
    }

    /// Neutral plate behind selected frames, on the track and the filmstrip
    /// alike: the muted icon ink washed over `surface` until it stands 1.5:1
    /// from it (the rail's own step), so it reads as "selected" in any theme
    /// without borrowing the accent (current frame) or pick/reject colours.
    pub(super) fn selection_plate(&self, surface: Hsla) -> Hsla {
        let ink = self.icon_muted();
        [0.18, 0.24, 0.3, 0.38, 0.46]
            .into_iter()
            .map(|alpha| surface.blend(ink.opacity(alpha)))
            .find(|plate| contrast(*plate, surface) >= 1.5)
            .unwrap_or_else(|| surface.blend(ink.opacity(0.55)))
    }

    /// The ledger for the current view at `cells` cells, cached until a
    /// decision, filter or catalog change bumps the decision epoch.
    fn ledger_data(&self, cells: usize) -> Rc<Ledger> {
        let key = (self.decision_epoch, self.filtered.len(), cells);
        if let Some((cached, ledger)) = &*self.ledger_cache.borrow()
            && *cached == key
        {
            return ledger.clone();
        }
        let frames = self.filtered.len();
        let uniform = if self.filtered_reviewed == 0 {
            Some(Mark::Unreviewed)
        } else if self.filtered_picks == frames {
            Some(Mark::Pick)
        } else if self.filter == Filter::Rejects && !self.decision_membership_changed {
            Some(Mark::Reject)
        } else {
            None
        };
        let shared = cells > 0 && cells < frames;
        let ledger = Rc::new(
            if let Some(mark) = uniform
                && shared
            {
                uniform_buckets(frames, cells, mark)
            } else if shared
                && let Some(ledger) = shared_cells(&self.filtered, &self.columns.marks, cells)
            {
                ledger
            } else {
                build(
                    frames,
                    cells,
                    |frame| Mark::of(&self.photos[self.filtered[frame]]),
                    |frame| {
                        self.burst_slot(self.photos[self.filtered[frame]].id)
                            .map(|(group, ..)| group)
                    },
                )
            },
        );
        *self.ledger_cache.borrow_mut() = Some((key, ledger.clone()));
        ledger
    }

    /// Jump to the frame under the pointer (click or drag along the track).
    fn ledger_jump(&mut self, x: f32, cx: &mut Context<Self>) {
        let (left, track) = self.ledger_track.get();
        let frame = track.frame_at(x - left, self.filtered.len());
        if frame == self.selected && self.multi.len() < 2 {
            if self.mode == ViewMode::Grid {
                self.reveal_grid_row(frame / self.grid_cols(), true);
                cx.notify();
            }
            return;
        }
        self.select(frame, false, false, cx);
        if self.mode == ViewMode::Grid {
            self.reveal_grid_row(frame / self.grid_cols().max(1), true);
        }
    }

    /// Decisions are what the ledger shows, so the Trash (which has none to
    /// make) goes without it.
    pub(super) fn ledger_visible(&self) -> bool {
        !self.filtered.is_empty() && self.filter != Filter::Trash
    }

    /// Track width for the centre pane: the filmstrip's and Catalog band's
    /// content box.
    pub(super) fn ledger_width(&self) -> f32 {
        (self.center_size.0 - 2. * ui::PANEL_INSET).floor().max(0.)
    }

    /// Catalog band: the ledger on the panel under the decision bar, where the
    /// filmstrip's top edge carries it in the other views.
    pub(super) fn ledger_band(&self, cx: &mut Context<Self>) -> AnyElement {
        let width = self.ledger_width();
        div()
            .h(px(ROW_HEIGHT))
            .flex_shrink_0()
            .px(px(ui::PANEL_INSET))
            .border_t_1()
            .border_color(self.border())
            .bg(self.panel())
            .child(
                self.ledger(
                    Track::free(width, self.filtered.len()),
                    self.grid_window()
                        .filter(|&range| range != (0, self.filtered.len())),
                    TRACK_TOP,
                    BAND,
                    cx,
                ),
            )
            .into_any_element()
    }

    /// Lights-out (a second Focus press): the decision bar and filmstrip fold
    /// into an 8 px ledger along the window's bottom edge, on the canvas
    /// colour, so nothing around the photo is brighter than its surround in
    /// a light palette (R5-design-08).
    pub(super) fn lights_out_band(&self, cx: &mut Context<Self>) -> AnyElement {
        let width = (self.center_size.0 - 2. * ui::PANEL_INSET).floor().max(0.);
        let canvas = self.canvas_bg();
        let (rail, reviewed) = self.canvas_ledger_inks(canvas);
        div()
            .id("lights-out-ledger")
            .h(px(LIGHTS_OUT_BAND))
            .flex_shrink_0()
            .px(px(ui::PANEL_INSET))
            .bg(canvas)
            .child(self.ledger_on(
                Track::free(width, self.filtered.len()),
                None,
                ((LIGHTS_OUT_BAND - TRACK) / 2.).floor(),
                LIGHTS_OUT_BAND,
                (canvas, rail, reviewed),
                cx,
            ))
            .into_any_element()
    }

    /// Rail and reviewed inks for a track on the canvas: the ledger tokens
    /// where they hold (rail 1.5:1 on the canvas, reviewed 3:1 from the
    /// rail), else the first chrome role that does, so a light canvas keeps
    /// the shape code readable.
    fn canvas_ledger_inks(&self, canvas: Hsla) -> (Hsla, Hsla) {
        let rail = [
            self.c("shadowroom.ledger.rail", "#3a3a3a"),
            self.border(),
            self.c("text.disabled", "#666666"),
            self.muted(),
        ]
        .into_iter()
        .find(|ink| contrast(*ink, canvas) >= 1.5)
        .unwrap_or_else(|| self.muted());
        let reviewed = [
            self.c("shadowroom.ledger.reviewed", "#8a8a8a"),
            self.muted(),
            self.text(),
        ]
        .into_iter()
        .find(|ink| contrast(*ink, rail) >= 3.)
        .unwrap_or_else(|| self.text());
        (rail, reviewed)
    }

    /// The track, `height` tall and transparent so it sits on whatever band
    /// hosts it (always a panel), with its extent `top` px down. `window`
    /// (first frame, end) brackets the frames the filmstrip shows when the
    /// track is not laid out over them.
    pub(super) fn ledger(
        &self,
        track: Track,
        window: Option<(usize, usize)>,
        top: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let inks = (
            self.panel(),
            self.c("shadowroom.ledger.rail", "#3a3a3a"),
            self.c("shadowroom.ledger.reviewed", "#8a8a8a"),
        );
        self.ledger_on(track, window, top, height, inks, cx)
    }

    /// [`Self::ledger`] on a given surface with its (surface, rail, reviewed)
    /// inks: the panel bands use the ledger tokens, lights-out the canvas.
    fn ledger_on(
        &self,
        track: Track,
        window: Option<(usize, usize)>,
        top: f32,
        height: f32,
        (surface, rail, reviewed): (Hsla, Hsla, Hsla),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let frames = self.filtered.len();
        let width = track.width;
        let ledger = self.ledger_data(cell_count(frames, width));
        // Bucketed tracks have no gaps, for painting and for hit-testing alike.
        let track = if track.per_frame(frames, ledger.cells.len()) {
            track
        } else {
            Track { width, gap: 0. }
        };
        let current = self.selected.min(frames.saturating_sub(1));
        let colors = [rail, reviewed, self.pick_color(), self.reject_color()];
        let accent = self.accent();
        let bracket_color = self.muted();
        let geometry = self.ledger_track.clone();
        let painted = ledger.painted_marks(track);
        let bracket =
            window.map(|(start, end)| track.bracket(start, end, frames, ledger.cells.len()));
        let selection = self.multi.selection_plates(
            track,
            frames,
            ledger.cells.len(),
            current,
            |pos| self.photos[self.filtered[pos]].id,
            |id| self.visible_position(id),
        );
        let selected = selection.count;
        let plate = self.selection_plate(surface);
        let track = canvas(
            move |bounds, _, _| {
                geometry.set((f32::from(bounds.left()), track));
            },
            move |bounds, (), window, _| {
                let left = f32::from(bounds.left()).round();
                let top = (f32::from(bounds.top()) + top).round();
                let quad = |window: &mut Window, x: f32, y: f32, w: f32, h: f32, color| {
                    window.paint_quad(fill(
                        Bounds::new(point(px(left + x), px(top + y)), size(px(w), px(h))),
                        color,
                    ));
                };
                // The rail runs the whole view, so progress reads as the line
                // filling up; decided frames stand on it or hang from it.
                quad(window, 0., RAIL, width, 1., colors[0]);
                // Selected frames sit on a neutral plate; the rail crossing it
                // is knocked out to the surface so unreviewed frames still
                // read as a line, and decided marks paint over it as usual.
                for &(x, w) in &selection.quads {
                    quad(window, x, -1., w, TRACK + 2., plate);
                    quad(window, x, RAIL, w, 1., surface);
                }
                for &(x, w, mark) in &painted.quads {
                    // The rail under it already draws an unreviewed cell.
                    if mark == Mark::Unreviewed {
                        continue;
                    }
                    let (y, h) = mark.rows();
                    quad(window, x, y, w, h, colors[mark as usize]);
                }
                // Both lists are ordered. Walk the plates once even when
                // a scattered selection intersects hundreds of notches.
                let mut plates = selection.quads.iter().peekable();
                for &x in &painted.notches {
                    while plates
                        .peek()
                        .is_some_and(|&&(left, width)| left + width <= x)
                    {
                        plates.next();
                    }
                    let (gap, line) = if plates.peek().is_some_and(|&&(left, _)| left <= x) {
                        (plate, surface)
                    } else {
                        (surface, colors[0])
                    };
                    quad(window, x, 0., 1., TRACK, gap);
                    quad(window, x, RAIL, 1., 1., line);
                }
                // The visible grid or filmstrip, independent of selection.
                if let Some((x0, x1)) = bracket
                    && x1 - x0 >= 3.
                {
                    let (y, h) = (-2., TRACK + 4.);
                    for x in [x0, x1 - 1.] {
                        quad(window, x, y, 1., h, bracket_color);
                    }
                    for (x, serif) in [(x0 + 1., 2.), (x1 - 3., 2.)] {
                        quad(window, x, y, serif, 1., bracket_color);
                        quad(window, x, y + h - 1., serif, 1., bracket_color);
                    }
                }
                if frames > 0 {
                    let (x, w) = track.playhead(current, frames);
                    // A 1 px knockout keeps the playhead distinct from the
                    // tick under it (accent on pick green is ~1:1 in light).
                    quad(window, x - 1., 0., w + 2., TRACK, surface);
                    quad(window, x, -OVERSHOOT, w, TRACK + 2. * OVERSHOOT, accent);
                }
            },
        )
        .size_full();
        let selected_count = if selected > 1 {
            format!(" · {} selected", copy::count(selected))
        } else {
            String::new()
        };
        let tip = format!(
            "Cull ledger · {} of {} reviewed · {} · {}{selected_count} · click to jump",
            copy::count(ledger.reviewed),
            copy::count(frames),
            plural(ledger.picks, "pick", "picks"),
            plural(ledger.rejects, "reject", "rejects"),
        );
        div()
            .id("cull-ledger")
            .w(px(width))
            .h(px(height))
            .flex_shrink_0()
            .cursor_pointer()
            .child(track)
            .tooltip(self.tip(&tip, ""))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.ledger_jump(f32::from(event.position.x), cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.ledger_jump(f32::from(event.position.x), cx);
                }
            }))
            .into_any_element()
    }
}

/// WCAG contrast ratio between two opaque colours.
fn contrast(a: Hsla, b: Hsla) -> f32 {
    let luminance = |c: Hsla| {
        let c = gpui::Rgba::from(c);
        let lin = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that glob brings in gpui's `test` attribute.
    use super::{
        Mark, Track, build, cell_count, cell_of, cell_start, majority, notches, quads,
        selection_quads, selection_runs, shared_cells, shared_quads,
    };
    use shadowroom::model::{Flag, Photo};
    use std::time::Instant;

    fn marks(pattern: &[Mark]) -> impl Fn(usize) -> Mark + '_ {
        move |i| pattern[i % pattern.len()]
    }

    #[test]
    fn shared_cells_and_quads_match_the_photo_records() {
        if !shadowroom::kernels::available() {
            return;
        }
        let mut random = super::random_numbers(6);
        for round in 0..300 {
            let count = 2 + random(if round % 10 == 0 { 20_000 } else { 90 });
            let photos = super::columns::tests::photos(&mut random, count);
            let columns = super::Columns::new(&photos);
            let kept = 1 + random(3);
            let rows: Vec<usize> = (0..count).filter(|_| random(kept) == 0).collect();
            if rows.len() < 2 {
                continue;
            }
            let cells = 1 + random((rows.len() - 1).min(1_500));
            let expected = build(
                rows.len(),
                cells,
                |frame| Mark::of(&photos[rows[frame]]),
                |_| None,
            );
            let ledger = shared_cells(&rows, &columns.marks, cells).unwrap();
            assert_eq!(ledger, expected);
            for width in [0.5, 1., 7.3, 320., 1_799.6] {
                let track = Track { width, gap: 0. };
                if width >= 1. && !track.per_frame(rows.len(), cells) {
                    assert_eq!(quads(&ledger, track), shared_quads(&ledger.cells, width));
                }
            }
        }
    }

    #[test]
    fn small_views_keep_one_cell_per_frame_with_burst_breaks() {
        let pattern = [Mark::Pick, Mark::Reject, Mark::Unreviewed, Mark::Reviewed];
        let ledger = build(7, cell_count(7, 900.), marks(&pattern), |i| {
            (2..5).contains(&i).then_some(0)
        });
        assert_eq!(ledger.cells.len(), 7);
        assert_eq!(ledger.cells[0], Mark::Pick);
        assert_eq!(ledger.cells[2], Mark::Unreviewed);
        assert_eq!(
            ledger.breaks,
            [false, false, true, false, false, true, false]
        );
        assert_eq!((ledger.picks, ledger.rejects, ledger.reviewed), (2, 2, 5));
        // Separate quads with gaps, never overlapping, inside the track.
        let track = Track {
            width: 900.,
            gap: 1.,
        };
        let quads = quads(&ledger, track);
        assert_eq!(quads.len(), 7);
        for pair in quads.windows(2) {
            assert!(pair[0].0 + pair[0].1 < pair[1].0);
        }
        let last = quads.last().unwrap();
        assert_eq!(last.0 + last.1, 900.);
    }

    #[test]
    fn a_track_over_the_filmstrip_puts_each_cell_over_its_frame() {
        // Seven 96 px frames 8 px apart, as the filmstrip lays them out.
        let ledger = build(7, cell_count(7, 720.), |_| Mark::Pick, |_| Some(0));
        let track = Track {
            width: 7. * 104. - 8.,
            gap: 8.,
        };
        for (i, (x, w, _)) in quads(&ledger, track).into_iter().enumerate() {
            assert_eq!((x, w), (i as f32 * 104., 96.));
        }
        // Clicks land on the frame below, gaps going to the nearer frame.
        assert_eq!(track.frame_at(0., 7), 0);
        assert_eq!(track.frame_at(99., 7), 0);
        assert_eq!(track.frame_at(101., 7), 1);
        assert_eq!(track.frame_at(700., 7), 6);
        assert_eq!(track.playhead(1, 7), (151., 2.));
    }

    #[test]
    fn selection_runs_merge_neighbours_and_duplicates() {
        assert_eq!(selection_runs([]), []);
        assert_eq!(selection_runs([4]), [(4, 5)]);
        assert_eq!(
            selection_runs([1, 2, 3, 3, 7, 9, 10]),
            [(1, 4), (7, 8), (9, 11)]
        );
    }

    #[test]
    fn selection_projection_reuses_dense_membership_until_mutation_or_resize() {
        use super::CatalogSelection;
        use std::rc::Rc;

        let mut selected: CatalogSelection = (0..100).step_by(2).collect();
        let track = Track::free(1_000., 100);
        let project = |selection: &CatalogSelection, track| {
            selection.selection_plates(track, 100, 100, 98, |i| i as i64, |_| unreachable!())
        };
        let dense = project(&selected, track);
        assert_eq!(dense.count, 50);
        let cached = selected.selection_plates(
            track,
            100,
            100,
            98,
            |_| panic!("rescanned the view"),
            |_| unreachable!(),
        );
        assert!(Rc::ptr_eq(&dense, &cached));
        selected.remove(&0);
        selected.insert(1);
        let changed = project(&selected, track);
        assert_eq!(changed.count, 50);
        assert_ne!(dense.quads, changed.quads);
        let resized = project(&selected, Track::free(800., 100));
        assert_ne!(changed.quads, resized.quads);
        let outside =
            selected.selection_plates(track, 100, 100, 99, |i| i as i64, |_| unreachable!());
        assert_eq!(outside.count, 51);
    }

    #[test]
    fn selection_projection_uses_a_single_known_range_without_visiting_frames() {
        let photos: Vec<_> = (0..100)
            .map(|id| Photo {
                id,
                ..Photo::default()
            })
            .collect();
        let mut selected = super::CatalogSelection::default();
        let track = Track::free(1_000., photos.len());
        for end in [80, 81, 79] {
            selected.select_range(10..end, false, 0, |i| &photos[i]);
            let projected = selected.selection_plates(
                track,
                100,
                100,
                end - 1,
                |_| unreachable!(),
                |_| unreachable!(),
            );
            assert_eq!(projected.count, end - 10);
            assert_eq!(
                projected.quads,
                selection_quads(&[(10, end)], track, 100, 100)
            );
        }
    }

    #[test]
    fn unchecked_positions_project_like_full_membership_without_visiting_frames() {
        let photos: Vec<_> = (0..100)
            .rev()
            .map(|id| Photo {
                id,
                ..Photo::default()
            })
            .collect();
        let mut selected = super::CatalogSelection::default();
        let frames = photos.len();
        for range in [0..frames, 10..80] {
            selected.select_range(range.clone(), false, 1, |i| &photos[i]);
            for position in [11, range.start, range.end - 1, 66, 65, 11, 18] {
                selected.toggle(position, 1, &photos[position]);
                for current in [13, position] {
                    let runs = selection_runs(
                        (0..frames).filter(|&i| i == current || selected.contains(&photos[i].id)),
                    );
                    for (width, cells) in [(1_000., 100), (80., 40)] {
                        let track = Track::free(width, frames);
                        let projection = selected.selection_plates(
                            track,
                            frames,
                            cells,
                            current,
                            |_| panic!("walked the visible frames"),
                            |_| panic!("walked selected IDs"),
                        );
                        assert_eq!(
                            projection.quads,
                            selection_quads(&runs, track, frames, cells)
                        );
                        assert_eq!(
                            projection.count,
                            runs.iter().map(|(a, b)| b - a).sum::<usize>()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn selection_plates_band_across_filmstrip_gaps() {
        // Over the filmstrip: frames 1..4 form one band from the start of
        // frame 1 to the end of frame 3, crossing the 8 px gaps between them.
        let track = Track {
            width: 7. * 104. - 8.,
            gap: 8.,
        };
        let plates = selection_quads(&selection_runs([1, 2, 3, 5]), track, 7, 7);
        assert_eq!(plates, [(104., 3. * 104. - 8.), (520., 96.)]);
    }

    #[test]
    fn one_selected_frame_in_a_huge_view_keeps_a_visible_plate() {
        let frames = 50_000;
        let track = Track {
            width: 1_000.,
            gap: 0.,
        };
        let cells = cell_count(frames, track.width);
        let plates = selection_quads(&selection_runs([25_000]), track, frames, cells);
        assert_eq!(plates.len(), 1);
        let (x, w) = plates[0];
        assert_eq!(w, 2.);
        assert!((499. ..=501.).contains(&x), "{x}");
        // Ends clamp inside the track; a selection of everything is one plate.
        let last = selection_quads(&selection_runs([frames - 1]), track, frames, cells);
        assert_eq!(last, [(998., 2.)]);
        let all = selection_quads(&selection_runs(0..frames), track, frames, cells);
        assert_eq!(all, [(0., 1_000.)]);
    }

    #[test]
    fn large_catalogs_fold_into_width_bounded_cells() {
        let frames = 50_000;
        let cells = cell_count(frames, 1_000.);
        assert_eq!(cells, 500);
        // First fifth picked, last fifth rejected, the rest unreviewed.
        let ledger = build(
            frames,
            cells,
            |i| match i * 5 / frames {
                0 => Mark::Pick,
                4 => Mark::Reject,
                _ => Mark::Unreviewed,
            },
            |_| unreachable!("bucketed ledgers never look up groups"),
        );
        assert_eq!(ledger.cells.len(), cells);
        assert!(ledger.breaks.is_empty());
        assert_eq!(ledger.cells[0], Mark::Pick);
        assert_eq!(ledger.cells[250], Mark::Unreviewed);
        assert_eq!(ledger.cells[cells - 1], Mark::Reject);
        assert_eq!(ledger.picks, 10_000);
        // Run-length quads: three runs, edge to edge across the whole width.
        let quads = quads(
            &ledger,
            Track {
                width: 1_000.,
                gap: 0.,
            },
        );
        assert_eq!(quads.len(), 3);
        assert_eq!(quads[0].0, 0.);
        assert_eq!(quads[0].0 + quads[0].1, quads[1].0);
        assert_eq!(quads[2].0 + quads[2].1, 1_000.);
    }

    #[test]
    fn uniform_buckets_match_a_full_pass_before_and_after_edits() {
        for (frames, cells) in [(2, 1), (997, 101), (1_001, 1_000), (100_003, 701)] {
            for mark in [Mark::Unreviewed, Mark::Pick, Mark::Reject] {
                let mut ledger = super::uniform_buckets(frames, cells, mark);
                let mut marks = vec![mark; frames];
                assert_eq!(ledger, build(frames, cells, |i| marks[i], |_| None));
                for i in [0, frames / 2, frames - 1] {
                    ledger.update(i, marks[i], Mark::Reviewed);
                    marks[i] = Mark::Reviewed;
                }
                assert_eq!(ledger, build(frames, cells, |i| marks[i], |_| None));
            }
        }
    }

    #[test]
    fn filtered_reject_then_undo_without_a_paint_cannot_reuse_a_stale_mark() {
        let ledger = build(8, 8, |_| Mark::Unreviewed, |_| None);
        let mut cache = Some(((1, 8, 8), std::rc::Rc::new(ledger)));
        // Reject hides the row. Undo brings it back without an in-place mark
        // change, since at the start of Undo it has no visible position.
        super::update_cached(
            &mut cache,
            1,
            true,
            vec![(2, Mark::Unreviewed, Mark::Reject)],
        );
        super::update_cached(&mut cache, 2, true, Vec::new());
        assert!(cache.is_none());
    }

    #[test]
    fn decisions_update_the_cached_ledger_like_a_rebuild() {
        for (frames, width) in [(7usize, 900.), (50_000, 1_000.)] {
            let cells = cell_count(frames, width);
            let mut marks = vec![Mark::Unreviewed; frames];
            let mut ledger = build(frames, cells, |i| marks[i], |_| None);
            for (step, frame) in (0..frames).step_by((frames / 13).max(1)).enumerate() {
                let after = [Mark::Pick, Mark::Reject, Mark::Reviewed][step % 3];
                // A run of decisions inside one cell can flip its majority.
                for f in frame..(frame + 120).min(frames) {
                    ledger.update(f, marks[f], after);
                    marks[f] = after;
                }
                assert_eq!(ledger, build(frames, cells, |i| marks[i], |_| None));
            }
        }
    }

    #[test]
    fn ledger_paint_tracks_decision_and_geometry_changes_without_repainting_unchanged_marks() {
        use std::rc::Rc;

        let mut ledger = build(2_000, 450, |_| Mark::Pick, |_| None);
        let track = Track::free(900., 2_000);
        let first = ledger.painted_marks(track);
        assert!(first.notches.is_empty());
        assert!(Rc::ptr_eq(&first, &ledger.painted_marks(track)));
        ledger.update(1_234, Mark::Pick, Mark::Unreviewed);
        let changed = ledger.painted_marks(track);
        assert_eq!(changed.notches.len(), 1);
        assert_eq!(changed.notches, notches(&ledger, track));
        assert_eq!(changed.quads, quads(&ledger, track));
        let resized = ledger.painted_marks(Track::free(800., 2_000));
        assert_ne!(changed.quads, resized.quads);
    }

    #[test]
    fn a_skipped_frame_inside_a_bucket_leaves_a_notch() {
        let (frames, cells) = (2_000, 450);
        let mark = |i: usize| {
            if i == 1_234 {
                Mark::Unreviewed
            } else {
                Mark::Pick
            }
        };
        let ledger = build(frames, cells, mark, |_| None);
        let track = Track {
            width: 900.,
            gap: 0.,
        };
        // The majority stays Pick, so the run is one quad...
        assert_eq!(quads(&ledger, track).len(), 1);
        // ...but the cell holding frame 1,234 keeps a notch, and clicking it
        // lands within 4 frames of the skipped one.
        let notches = notches(&ledger, track);
        assert_eq!(notches.len(), 1);
        let frame = track.frame_at(notches[0] + 0.5, frames);
        assert!(frame.abs_diff(1_234) <= 4, "{frame}");
        // Reviewing it removes the notch; per-frame ledgers never notch.
        let mut ledger = ledger;
        ledger.update(1_234, Mark::Unreviewed, Mark::Pick);
        assert!(super::notches(&ledger, track).is_empty());
        let small = build(7, 7, |i| [Mark::Pick, Mark::Unreviewed][i % 2], |_| None);
        assert!(
            super::notches(
                &small,
                Track {
                    width: 900.,
                    gap: 1.
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn picks_stand_above_the_rail_and_rejects_hang_below() {
        let (pick_top, pick_h) = Mark::Pick.rows();
        let (reject_top, reject_h) = Mark::Reject.rows();
        let (rail, rail_h) = Mark::Unreviewed.rows();
        let (reviewed, reviewed_h) = Mark::Reviewed.rows();
        // Shape, not only hue: 3 px apart vertically, all on the rail row.
        assert_eq!(reject_top - pick_top, 3.);
        assert_eq!((pick_h, reject_h, rail_h), (4., 4., 1.));
        assert!(pick_top + pick_h > rail && reject_top <= rail);
        assert!(reviewed < rail && reviewed + reviewed_h > rail + rail_h);
        assert_eq!(reject_top + reject_h, super::TRACK);
    }

    #[test]
    fn free_tracks_drop_gaps_once_cells_are_wide_and_bracket_the_window() {
        // 7 frames on a 704 px free-standing track: 100 px cells, no gaps.
        assert_eq!(Track::free(704., 7).gap, 0.);
        assert_eq!(Track::free(704., 200).gap, 1.);
        let track = Track::free(700., 7);
        assert_eq!(track.span(1, 6, 7, 7), (100., 600.));
        // Bucketed: the bracket covers the window's share of the width.
        let wide = Track {
            width: 1_000.,
            gap: 0.,
        };
        assert_eq!(wide.span(0, 10, 50_000, 500), (0., 0.));
        assert_eq!(wide.span(25_000, 30_000, 50_000, 500), (500., 600.));
    }

    #[test]
    fn window_bracket_stays_visible_and_inside_the_track_at_both_edges() {
        let track = Track::free(1_000., 50_000);
        assert_eq!(track.bracket(0, 25, 50_000, 500), (0., 7.));
        assert_eq!(track.bracket(49_980, 50_000, 50_000, 500), (993., 1_000.));
        assert_eq!(track.bracket(25_000, 30_000, 50_000, 500), (500., 600.));
        assert_eq!(Track::free(2., 100).bracket(1, 8, 100, 1), (0., 2.));
    }

    #[test]
    fn ties_go_to_the_decided_state() {
        assert_eq!(majority([2, 2, 0, 0]), Mark::Reviewed);
        assert_eq!(majority([1, 0, 1, 1]), Mark::Reject);
        assert_eq!(majority([3, 0, 1, 0]), Mark::Unreviewed);
        assert_eq!(majority([0, 0, 0, 0]), Mark::Reject);
    }

    #[test]
    fn positions_round_trip_between_frames_cells_and_pixels() {
        for (frames, width) in [(7usize, 900.), (1_000, 333.), (50_000, 1_187.)] {
            let cells = cell_count(frames, width);
            let track = Track { width, gap: 0. };
            let mut previous = 0;
            for frame in (0..frames).step_by((frames / 97).max(1)) {
                let cell = cell_of(frame, frames, cells);
                assert!(cell >= previous && cell < cells);
                assert!(cell_start(cell, frames, cells) <= frame);
                previous = cell;
                let x = width * (frame as f32 + 0.5) / frames as f32;
                assert_eq!(track.frame_at(x, frames), frame);
                let (head, w) = track.playhead(frame, frames);
                assert!(head >= 0. && head + w <= width);
            }
            assert_eq!(track.frame_at(-5., frames), 0);
            assert_eq!(track.frame_at(width + 5., frames), frames - 1);
        }
    }

    /// Run with `--ignored --nocapture bench_ledger` for the 50k rebuild cost.
    #[test]
    #[ignore]
    fn bench_ledger() {
        use std::hint::black_box;
        let photos: Vec<Photo> = (0..50_000i64)
            .map(|id| Photo {
                id,
                filename: format!("frame{id:06}.nef"),
                rating: (id % 7) as u8 % 6,
                flag: match id % 11 {
                    0 => Flag::Pick,
                    1 => Flag::Reject,
                    _ => Flag::None,
                },
                ..Photo::default()
            })
            .collect();
        let filtered: Vec<usize> = (0..photos.len()).collect();
        let track = Track {
            width: 1_120.,
            gap: 0.,
        };
        let best = (0..9)
            .map(|_| {
                let started = Instant::now();
                let cells = cell_count(filtered.len(), track.width);
                let ledger = build(
                    filtered.len(),
                    cells,
                    |f| super::Mark::of(&photos[filtered[f]]),
                    |_| None,
                );
                black_box(quads(&ledger, track).len());
                started.elapsed()
            })
            .min()
            .unwrap();
        println!("BENCH ledger 50k photos, 1120 px: rebuild + quads {best:?}");
        let columns = super::Columns::new(&photos);
        let cells = cell_count(filtered.len(), track.width);
        if shadowroom::kernels::available() {
            let best = (0..9)
                .map(|_| {
                    let started = Instant::now();
                    let ledger = shared_cells(&filtered, &columns.marks, cells).unwrap();
                    black_box(quads(&ledger, track).len());
                    started.elapsed()
                })
                .min()
                .unwrap();
            println!("BENCH ledger 50k photos, 1120 px: from the columns {best:?}");
        }
        let mut ledger = build(
            filtered.len(),
            cell_count(filtered.len(), track.width),
            |f| super::Mark::of(&photos[filtered[f]]),
            |_| None,
        );
        let started = Instant::now();
        for frame in (0..50_000).step_by(50) {
            ledger.update(frame, super::Mark::of(&photos[frame]), Mark::Pick);
        }
        println!(
            "BENCH ledger 50k: one decision {:?}",
            started.elapsed() / 1_000
        );
        let started = Instant::now();
        for _ in 0..100 {
            black_box(quads(&ledger, track).len());
        }
        println!(
            "BENCH ledger 50k: quads per paint {:?}",
            started.elapsed() / 100
        );
    }
}
