//! One control and one persisted scale for both virtualized thumbnail grids.
use super::*;

pub(super) fn initial_step(extra: &std::collections::BTreeMap<String, Value>) -> usize {
    match extra.get("grid_size_step").and_then(Value::as_u64) {
        Some(n) if n <= ui::GRID_SIZE_MAX as u64 => n as usize,
        _ => match extra.get("grid_size").and_then(Value::as_str) {
            Some("s") => ui::GRID_SIZE_SMALL,
            Some("l") => ui::GRID_SIZE_LARGE,
            _ => ui::GRID_SIZE_DEFAULT,
        },
    }
}

/// Keep the old settings and automation field usable by older clients.
pub(super) fn preset(step: usize) -> &'static str {
    match step {
        0..=4 => "s",
        12.. => "l",
        _ => "m",
    }
}

#[derive(Clone, Copy)]
struct Viewport {
    columns: usize,
    row: f32,
    count: usize,
    focus: Option<usize>,
}

impl Viewport {
    /// Keep the image under the wheel, or the visible selection, at its
    /// current vertical position. With neither, preserve the top visible item.
    fn resized_offset(
        self,
        next: Self,
        scroll: f32,
        bounds: Bounds<Pixels>,
        pointer: Option<Point<Pixels>>,
    ) -> f32 {
        let height = f32::from(bounds.size.height);
        let width = f32::from(bounds.size.width);
        if self.count == 0 || height <= 0. || width <= 0. {
            return 0.;
        }
        let top = scroll.max(0.);
        let (item, y) = if let Some(p) = pointer {
            let x = (f32::from(p.x - bounds.left()) / width).clamp(0., 1.);
            let col = ((x * self.columns as f32) as usize).min(self.columns - 1);
            let y = f32::from(p.y - bounds.top()).clamp(0., height);
            let row = ((top + y) / self.row).floor() as usize;
            ((row * self.columns + col).min(self.count - 1), y)
        } else if let Some((item, y)) = self
            .focus
            .map(|item| {
                (
                    item,
                    (item / self.columns) as f32 * self.row + self.row * 0.5 - top,
                )
            })
            .filter(|&(item, y)| item < self.count && (0.0..height).contains(&y))
        {
            (item, y)
        } else {
            let row = (top / self.row).floor() as usize;
            (
                (row * self.columns).min(self.count - 1),
                row as f32 * self.row - top,
            )
        };
        let old_row_top = (item / self.columns) as f32 * self.row;
        let fraction = ((top + y - old_row_top) / self.row).clamp(0., 1.);
        let new_row = (item / next.columns) as f32;
        let maximum = (next.count.div_ceil(next.columns) as f32 * next.row - height).max(0.);
        ((new_row + fraction) * next.row - y).clamp(0., maximum)
    }
}

impl Workspace {
    fn thumbnail_viewport(&self) -> Viewport {
        if self.import_ui.open {
            Viewport {
                columns: self.ingest_columns(),
                row: ui::thumbnail_metrics(self.grid_size, true).2,
                count: self.import_ui.visible.len(),
                focus: self.import_ui.focused_position(),
            }
        } else {
            Viewport {
                columns: self.grid_cols(),
                row: self.grid_metrics().2,
                count: self.filtered.len(),
                focus: Some(self.selected),
            }
        }
    }

    pub(super) fn set_grid_size(
        &mut self,
        step: usize,
        commit: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        self.resize_thumbnails(step, commit, None, cx);
    }

    fn resize_thumbnails(
        &mut self,
        step: usize,
        commit: bool,
        pointer: Option<Point<Pixels>>,
        cx: &mut gpui::Context<Self>,
    ) {
        let step = step.min(ui::GRID_SIZE_MAX);
        if step != self.grid_size {
            let old = self.thumbnail_viewport();
            self.grid_size = step;
            let new = self.thumbnail_viewport();
            let handle = if self.import_ui.open {
                self.import_ui.range = None;
                &self.import_ui.scroll
            } else {
                self.grid_contents_changed = true;
                // The window resize path normally recentres the selection.
                // This resize already preserves the current viewport below.
                self.last_grid_cols = new.columns;
                &self.grid_scroll
            };
            let scroll = &handle.0.borrow().base_handle;
            let offset =
                old.resized_offset(new, -f32::from(scroll.offset().y), scroll.bounds(), pointer);
            scroll.set_offset(point(px(0.), px(-offset)));
            cx.notify();
        }
        if commit && step != initial_step(&self.settings.extra) {
            self.settings
                .extra
                .insert("grid_size".into(), json!(preset(step)));
            self.settings
                .extra
                .insert("grid_size_step".into(), json!(step));
            // Reuse navigation's coalesced write and synchronous quit flush.
            self.save_navigation();
        }
    }

    fn thumbnail_input(&self) -> bool {
        self.top_overlay().is_none()
            && !self.grid_slider.dragging()
            && if self.import_ui.open {
                self.ingest_grid_active() && self.import_ui.active_field.is_none()
            } else {
                self.mode == ViewMode::Grid
            }
    }

    pub(super) fn thumbnail_key(
        &mut self,
        key: &str,
        primary: bool,
        alt: bool,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        if alt || !(primary || self.import_ui.open) {
            return false;
        }
        let delta = match key {
            "+" | "=" | "plus" | "kp_add" => 1,
            "-" | "minus" | "kp_subtract" => -1,
            _ => return false,
        };
        if !self.thumbnail_input() {
            return false;
        }
        self.set_grid_size(self.grid_size.saturating_add_signed(delta), true, cx);
        true
    }

    /// A normal hitbox painted after the list sees the wheel first. Only a
    /// modified vertical wheel stops propagation to the list's own scroll.
    pub(super) fn thumbnail_grid(&self, list: AnyElement, cx: &gpui::Context<Self>) -> AnyElement {
        div()
            .relative()
            .size_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .child(list)
            .child(div().absolute().inset_0().on_scroll_wheel(cx.listener(
                |this, event: &ScrollWheelEvent, _, cx| {
                    let m = event.modifiers;
                    if !(m.control || m.platform) || m.alt || !this.thumbnail_input() {
                        return;
                    }
                    let delta = f32::from(filmstrip::StepWheel::pixels(event.delta).y);
                    if delta == 0. {
                        return;
                    }
                    cx.stop_propagation();
                    let steps = this.grid_wheel.steps(delta);
                    if steps != 0 {
                        this.resize_thumbnails(
                            this.grid_size.saturating_add_signed(steps),
                            true,
                            Some(event.position),
                            cx,
                        );
                    }
                },
            )))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Bounds, Viewport, initial_step, json, point, preset, px, size, ui};

    #[test]
    fn scale_preserves_presets_and_the_original_import_layout() {
        for (name, step, width, height) in [
            ("s", 2, 144., 104.),
            ("m", 8, 208., 160.),
            ("l", 14, 288., 224.),
        ] {
            let mut settings =
                std::collections::BTreeMap::from([("grid_size".to_owned(), json!(name))]);
            assert_eq!(initial_step(&settings), step);
            assert_eq!(preset(step), name);
            assert_eq!(
                ui::thumbnail_metrics(step, false),
                (width, height, height + 56.)
            );
            settings.insert("grid_size_step".into(), json!(13));
            assert_eq!(initial_step(&settings), 13);
            settings.insert("grid_size_step".into(), json!(999));
            assert_eq!(initial_step(&settings), step);
        }
        assert_eq!(initial_step(&Default::default()), 8);
        assert_eq!(ui::thumbnail_metrics(8, true), (180., 120., 184.));
        for import in [true, false] {
            for i in 1..=ui::GRID_SIZE_MAX {
                let a = ui::thumbnail_metrics(i - 1, import);
                let b = ui::thumbnail_metrics(i, import);
                assert!(b.0 > a.0 && b.1 > a.1 && b.2 > a.2);
            }
        }
    }

    #[test]
    fn reflow_keeps_visible_anchor_and_does_not_jump_to_offscreen_selection() {
        let b = Bounds::new(point(px(200.), px(100.)), size(px(800.), px(600.)));
        let old = Viewport {
            columns: 4,
            row: 100.,
            count: 1000,
            focus: Some(46),
        };
        let next = Viewport {
            columns: 3,
            row: 150.,
            ..old
        };
        // Frame 46 was centred 150px from the top and lands in row 15.
        assert_eq!(old.resized_offset(next, 1000., b, None), 2175.);
        let off = Viewport {
            focus: Some(0),
            ..old
        };
        // Preserve frame 40 at the top when focus is out of sight.
        assert_eq!(off.resized_offset(next, 1000., b, None), 1950.);
        // A pointer on frame 51 (last column) takes precedence over focus.
        assert_eq!(
            old.resized_offset(next, 1000., b, Some(point(px(950.), px(350.)))),
            2375.
        );
        let tiny = Viewport {
            count: 1,
            focus: None,
            ..old
        };
        assert_eq!(tiny.resized_offset(tiny, 0., b, None), 0.);
        let empty = Viewport { count: 0, ..tiny };
        assert_eq!(empty.resized_offset(empty, 0., b, None), 0.);
    }
}
