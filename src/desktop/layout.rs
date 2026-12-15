//! Logical-pixel layout rules shared by the workspace and its dialogs.
//!
//! Related items use 4 px, icon/label pairs 8 px, control groups 12 px,
//! panel content and section breaks 16 px, dialog content 24 px.
//! 2 px is reserved for compact badges and thumbnail group decoration;
//! 1 px borders and native platform chrome are optical/platform exceptions.
//! Edge controls use equal padding on every facing side, measured inside the
//! hairline. Bar height is control + twice its inset + the separator stroke;
//! text gutters are separate from the inset around a highlighted rectangle.

use std::sync::atomic::{AtomicU32, Ordering};

pub(super) mod space {
    pub const TINY: f32 = 2.;
    pub const XS: f32 = 4.;
    pub const SM: f32 = 8.;
    pub const MD: f32 = 12.;
    pub const LG: f32 = 16.;
    pub const XL: f32 = 24.;
    pub const XXL: f32 = 32.;
}

/// Five-step mono type scale. Roles, not sizes: hierarchy also comes from
/// weight (MEDIUM never reflows in Geist Mono) and colour.
/// MICRO is for glyph-like text only (thumbnail badges, keycaps, axis ticks);
/// readable copy never goes below LABEL. Nothing is drawn below 11 px, even
/// at 90%; every size passes through [`font`], so the Text size preference
/// scales the whole scale.
///
/// Each role is one distinct (size, weight, colour) tuple, so roles that
/// share the 11 px floor still differ by colour or weight:
///
/// | Role | Size | Weight | Colour |
/// | --- | --- | --- | --- |
/// | glyph (badge, keycap, tick) | MICRO 11 | regular or MEDIUM | on its plate or cap |
/// | section header | LABEL 11 | MEDIUM | `text` |
/// | field label, hint, caption | LABEL 11 | regular | `text.muted` |
/// | body (rows, buttons, tabs) | BODY 12 | regular | `text` |
/// | subhead (inspector filename) | TITLE 13 | MEDIUM | `text` |
/// | dialog and empty-state title | DISPLAY 16 | MEDIUM | `text` |
///
/// MICRO and LABEL share 11 px because 11 px is the floor; MICRO stays a
/// separate role so glyph text can move without touching copy.
pub(super) mod text {
    /// Thumbnail badges, keycaps, histogram axis ticks.
    pub const MICRO: f32 = 11.;
    /// Section headers, captions, secondary rows, status bar.
    pub const LABEL: f32 = 11.;
    /// UI default: rows, buttons, tabs.
    pub const BODY: f32 = 12.;
    /// Inspector filename, dialog subheads.
    pub const TITLE: f32 = 13.;
    /// Dialog and empty-state titles.
    pub const DISPLAY: f32 = 16.;
}

/// Text size, as a factor of the type scale (1.0 = 100%). One value for the
/// window, set from the Text size preference (or the desktop's text-scaling
/// factor) before each frame; see `Workspace::apply_ui_scale`.
static TEXT_SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// Text size choices offered in Preferences, in percent.
pub(super) const TEXT_SCALES: [u32; 5] = [90, 100, 110, 125, 150];

pub(super) fn text_scale() -> f32 {
    f32::from_bits(TEXT_SCALE.load(Ordering::Relaxed))
}

/// Sets the factor (clamped to the offered 90-150% range); true if it changed.
pub(super) fn set_text_scale(factor: f32) -> bool {
    let factor = if factor.is_finite() {
        factor.clamp(0.9, 1.5)
    } else {
        1.
    };
    TEXT_SCALE.swap(factor.to_bits(), Ordering::Relaxed) != factor.to_bits()
}

/// A type-scale size (or any font size) at the current text size. Sizes of
/// 11 px and up never scale below the 11 px floor (90% Text size).
pub(super) fn font(size: f32) -> gpui::Pixels {
    gpui::px(scaled_font(size, text_scale()))
}

fn scaled_font(size: f32, factor: f32) -> f32 {
    let scaled = size * factor;
    if size >= text::LABEL {
        scaled.max(text::LABEL)
    } else {
        scaled
    }
}

/// A text-bearing length (line box, field or section height) at the current
/// text size, on whole pixels so 1 px rules stay crisp. Controls keep their
/// 24/28 px boxes: a 150% line (24 px) still fits inside them.
pub(super) fn scaled(length: f32) -> f32 {
    (length * text_scale()).round()
}

/// The one elevation of floating surfaces (menus, tooltips, the error toast):
/// flat chrome, one soft shadow, defined once so it cannot drift.
pub(super) fn floating_shadow() -> Vec<gpui::BoxShadow> {
    shadow(4., 14.)
}

/// Dialogs sit one step higher than menus.
pub(super) fn dialog_shadow() -> Vec<gpui::BoxShadow> {
    shadow(8., 24.)
}

fn shadow(offset: f32, blur: f32) -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow {
        color: gpui::hsla(0., 0., 0., 0.35),
        offset: gpui::point(gpui::px(0.), gpui::px(offset)),
        blur_radius: gpui::px(blur),
        spread_radius: gpui::px(0.),
    }]
}

pub(super) const CONTROL_HEIGHT: f32 = 28.;
pub(super) const COMPACT_CONTROL_HEIGHT: f32 = 24.;
pub(super) const ROW_HEIGHT: f32 = 32.;
pub(super) const SECTION_HEIGHT: f32 = 24.;
pub(super) const PANEL_INSET: f32 = space::LG;
pub(super) const DIALOG_INSET: f32 = space::XL;
pub(super) const TEXT_LINE_HEIGHT: f32 = 16.;
pub(super) const HAIRLINE: f32 = 1.;
pub(super) const BAR_INSET: f32 = space::SM;
pub(super) const STATUS_INSET: f32 = space::TINY;
pub(super) const CONTROL_ROW_HEIGHT: f32 = CONTROL_HEIGHT + 2. * BAR_INSET;
pub(super) const FIELD_INSET: f32 = space::SM;
pub(super) const FIELD_HEIGHT: f32 = TEXT_LINE_HEIGHT + 2. * FIELD_INSET + 2. * HAIRLINE;
pub(super) const INSPECTOR_SECTION_HEIGHT: f32 = SECTION_HEIGHT + space::LG + space::SM + 1.;

pub(super) const TITLE_HEIGHT: f32 = CONTROL_ROW_HEIGHT + HAIRLINE;
pub(super) const TOOLBAR_HEIGHT: f32 = CONTROL_ROW_HEIGHT + HAIRLINE;
pub(super) const DECISION_HEIGHT: f32 = CONTROL_ROW_HEIGHT + HAIRLINE;
pub(super) const STATUS_HEIGHT: f32 = COMPACT_CONTROL_HEIGHT + 2. * STATUS_INSET + HAIRLINE;
pub(super) const FILMSTRIP_HEIGHT: f32 = 96.;
/// Below this window height the photo views trade the filmstrip for the
/// ledger's own band.
pub(super) const FILMSTRIP_MIN_WINDOW_HEIGHT: f32 = 600.;
pub(super) const LIBRARY_WIDTH: f32 = 224.;
pub(super) const INFO_WIDTH: f32 = 288.;
pub(super) const LIBRARY_MIN_WIDTH: f32 = 180.;
pub(super) const INFO_MIN_WIDTH: f32 = 240.;
pub(super) const DOCK_MAX_WIDTH: f32 = 480.;
pub(super) const CENTER_MIN_WIDTH: f32 = 416.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DockSide {
    Library,
    Inspector,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct DockLayout {
    pub library: f32,
    pub inspector: f32,
    pub center: f32,
}

/// Fit preferred widths without overwriting them. The photo keeps a useful
/// minimum width; both docks shrink to their minimum before one is tucked away.
/// The most recently opened dock wins only when both minimums cannot fit.
pub(super) fn fit_docks(
    width: f32,
    library: Option<f32>,
    inspector: Option<f32>,
    priority: DockSide,
    minimum_center: f32,
) -> DockLayout {
    let width = width.max(0.);
    let available = (width - minimum_center.max(0.)).max(0.);
    let mut left = library
        .map(|w| w.clamp(LIBRARY_MIN_WIDTH, DOCK_MAX_WIDTH))
        .unwrap_or(0.);
    let mut right = inspector
        .map(|w| w.clamp(INFO_MIN_WIDTH, DOCK_MAX_WIDTH))
        .unwrap_or(0.);
    let mut left_min = if left > 0. { LIBRARY_MIN_WIDTH } else { 0. };
    let mut right_min = if right > 0. { INFO_MIN_WIDTH } else { 0. };
    if left_min + right_min > available {
        match priority {
            DockSide::Library => {
                right = 0.;
                right_min = 0.;
            }
            DockSide::Inspector => {
                left = 0.;
                left_min = 0.;
            }
        }
    }
    if left_min + right_min > available {
        left = 0.;
        right = 0.;
        left_min = 0.;
        right_min = 0.;
    }
    let excess = (left + right - available).max(0.);
    let slack = left - left_min + right - right_min;
    if excess > 0. && slack > 0. {
        let take_left = excess * (left - left_min) / slack;
        left -= take_left;
        right -= excess - take_left;
    }
    // Integral edges keep controls and 1 px dividers on the pixel grid.
    left = left.floor();
    right = right.floor();
    DockLayout {
        library: left,
        inspector: right,
        center: (width - left - right).max(0.),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_size_never_drops_readable_roles_below_eleven_px() {
        for role in [text::MICRO, text::LABEL, text::BODY, text::TITLE] {
            assert!(scaled_font(role, 0.9) >= 11.);
        }
        assert_eq!(scaled_font(text::DISPLAY, 0.9), 16. * 0.9);
        assert_eq!(scaled_font(text::BODY, 1.5), 18.);
        assert_eq!(
            scaled_font(8., 0.9),
            8. * 0.9,
            "glyph sizes below the floor scale freely"
        );
    }

    #[test]
    fn dock_width_matrix_keeps_photo_space_and_restores_preferences() {
        for width in [640., 800., 960., 1024., 1280., 1600., 2400.] {
            for left in [None, Some(180.), Some(224.), Some(480.)] {
                for right in [None, Some(240.), Some(288.), Some(480.)] {
                    for priority in [DockSide::Library, DockSide::Inspector] {
                        let fit = fit_docks(width, left, right, priority, CENTER_MIN_WIDTH);
                        assert!(fit.center >= CENTER_MIN_WIDTH);
                        assert_eq!(fit.center + fit.library + fit.inspector, width);
                        assert!(fit.library == 0. || fit.library >= LIBRARY_MIN_WIDTH);
                        assert!(fit.inspector == 0. || fit.inspector >= INFO_MIN_WIDTH);
                        if width >= 1600. {
                            assert_eq!(fit.library, left.unwrap_or(0.));
                            assert_eq!(fit.inspector, right.unwrap_or(0.));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn decision_bar_drops_lowest_value_items_first() {
        assert_eq!(fit_prefix(100., 50., &[20., 20., 20.]), 2);
        assert_eq!(fit_prefix(40., 50., &[20.]), 0);
        assert_eq!(fit_prefix(1000., 50., &[20., 500., 20.]), 3);
        // A wide low-priority item never displaces a narrower, more valuable one.
        assert_eq!(fit_prefix(100., 50., &[20., 500., 20.]), 1);
    }

    #[test]
    fn small_windows_hide_the_catalog_before_the_inspector() {
        assert_eq!(culling_docks(true, false, 1024.), (false, true));
        assert_eq!(culling_docks(true, true, 1024.), (false, false));
        assert_eq!(culling_docks(true, true, 1200.), (false, true));
        assert_eq!(culling_docks(true, true, 1440.), (true, true));
        assert_eq!(culling_docks(false, false, 1024.), (true, true));
        // Review at 800 px: the photo gets the whole width.
        assert_eq!(culling_docks(true, false, 800.), (false, false));
        assert_eq!(culling_docks(false, false, 800.), (true, true));
        // Compare at 1024 px with both docks requested: two usable panes.
        let (library, inspector) = culling_docks(true, true, 1024.);
        let fit = fit_docks(
            1024.,
            library.then_some(LIBRARY_WIDTH),
            inspector.then_some(INFO_WIDTH),
            DockSide::Library,
            560.,
        );
        assert!((fit.center - 2. * PANEL_INSET - space::SM) / 2. >= 440.);
    }

    #[test]
    fn recent_dock_has_priority_only_when_both_cannot_fit() {
        let fit = fit_docks(
            800.,
            Some(224.),
            Some(288.),
            DockSide::Inspector,
            CENTER_MIN_WIDTH,
        );
        assert_eq!(fit.library, 0.);
        assert_eq!(fit.inspector, 288.);
        let fit = fit_docks(
            960.,
            Some(480.),
            Some(480.),
            DockSide::Inspector,
            CENTER_MIN_WIDTH,
        );
        assert!(fit.library >= 180. && fit.inspector >= 240.);
    }
}

pub(super) const FILM_WIDTH: f32 = 96.;
pub(super) const FILM_HEIGHT: f32 = 64.;
// One constant gap, the same as the grid's inner padding rhythm; the selection
// ring is drawn inside the image, so every cell has the same outer box.
pub(super) const FILM_GAP: f32 = space::SM;
pub(super) const FILM_CELL_BUDGET: f32 = FILM_WIDTH + FILM_GAP;
/// The neutral selection plate's reach past a filmstrip frame: half the gap,
/// so neighbouring selected frames join into one band.
pub(super) const FILM_PLATE: f32 = FILM_GAP / 2.;

pub(super) const GRID_GAP: f32 = space::MD;
/// Shared slider positions. The old S, M and L presets keep their exact sizes.
pub(super) const GRID_SIZE_SMALL: usize = 2;
pub(super) const GRID_SIZE_DEFAULT: usize = 8;
pub(super) const GRID_SIZE_LARGE: usize = 14;
pub(super) const GRID_SIZE_MAX: usize = 16;
pub(super) const GRID_ROW_CHROME: f32 = 56.;

/// Minimum cell width and image height. Labels and controls stay legible at
/// every step. Import has its own original proportions and room for checks.
pub(super) fn thumbnail_metrics(step: usize, import: bool) -> (f32, f32, f32) {
    let distance = step.min(GRID_SIZE_MAX) as f32 - GRID_SIZE_DEFAULT as f32;
    let (dw, dh) = if distance < 0. {
        (64., 56.)
    } else {
        (80., 64.)
    };
    let width = 208. + distance * dw / 6.;
    let height = 160. + distance * dh / 6.;
    let (width, height, chrome) = if import {
        (width * 180. / 208., height * 120. / 160., 64.)
    } else {
        (width, height, GRID_ROW_CHROME)
    };
    (width.round(), height.round(), height.round() + chrome)
}

/// How many optional controls fit, as a prefix of `optional` (most valuable
/// first): the bar always keeps `base` and drops the lowest-value items first.
pub(super) fn fit_prefix(available: f32, base: f32, optional: &[f32]) -> usize {
    let mut used = base;
    optional
        .iter()
        .take_while(|&&width| {
            used += width;
            used <= available
        })
        .count()
}

/// Small windows give the photo room: in Review, Compare and Survey the
/// catalog yields first below 1280 px; the inspector also yields below
/// 1100 px in Compare/Survey and below 960 px in Review, so the photo keeps
/// at least 30% of a small window (R4-design-07). Settings are untouched;
/// Catalog restores both.
pub(super) fn culling_docks(photo_view: bool, side_by_side: bool, width: f32) -> (bool, bool) {
    let library = !(photo_view && width < 1280.);
    let inspector = !(photo_view && (width < 960. || side_by_side && width < 1100.));
    (library, inspector)
}

// Fit a complete session range and a separate four-digit group count.
pub(super) const INGEST_TIMELINE_WIDTH: f32 = 192.;
pub(super) const INGEST_DESTINATION_WIDTH: f32 = 304.;
pub(super) const SURVEY_HEADER_HEIGHT: f32 = 32.;
