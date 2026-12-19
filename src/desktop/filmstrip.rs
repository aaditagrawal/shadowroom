//! Browse the bounded strip without moving the active photo or its reference.
use super::*;

#[derive(Clone, Copy)]
struct PaintedStrip {
    bounds: Bounds<Pixels>,
    start: usize,
    end: usize,
}

#[derive(Default)]
pub(super) struct Filmstrip {
    first: Option<usize>,
    // Recenter when the selected photo changes outside the strip (e.g. auto-advance).
    target: Option<(ViewMode, usize, i64)>,
    wheel: StepWheel,
    direct: bool,
    painted: Rc<Cell<Option<PaintedStrip>>>,
}

impl Filmstrip {
    pub(super) fn follow(&mut self) {
        self.first = None;
        // The old coordinates can now refer to different photos. Wait for
        // the next paint before advertising clickable cells to automation.
        self.painted.set(None);
    }

    pub(super) fn begin_frame(&self) {
        self.painted.set(None);
    }

    pub(super) fn snapshot(&self) -> Value {
        let Some(PaintedStrip { bounds, start, end }) = self.painted.get() else {
            return Value::Null;
        };
        let width = f32::from(bounds.size.width);
        let center = f32::from(bounds.left()) + width / 2.;
        let first = center - (end - start).saturating_sub(1) as f32 * ui::FILM_CELL_BUDGET / 2.;
        let cells: Vec<_> = (0..end - start)
            .map(|i| first + i as f32 * ui::FILM_CELL_BUDGET)
            .collect();
        json!({"start":start, "end":end, "cells":cells, "bounds":[
            f32::from(bounds.left()), f32::from(bounds.top()), width, f32::from(bounds.size.height)
        ]})
    }

    fn range(&self, count: usize, selected: usize, available: f32) -> (usize, usize) {
        let slots = ((available / ui::FILM_CELL_BUDGET).floor() as usize)
            .clamp(1, 129)
            .min(count);
        let centered = selected.saturating_sub(slots.saturating_sub(1) / 2);
        let start = self.first.unwrap_or(centered).min(count - slots);
        (start, start + slots)
    }

    fn browse(&mut self, delta: isize, count: usize, selected: usize, width: f32) -> bool {
        let (start, end) = self.range(count, selected, width);
        let next = start
            .saturating_add_signed(delta)
            .min(count - (end - start));
        if next == start {
            return false;
        }
        self.first = Some(next);
        true
    }
}

/// Retain small trackpad deltas across events,
/// dropping stale motion and reversing immediately when the direction changes.
#[derive(Default)]
pub(super) struct StepWheel {
    remainder: f32,
    last: Option<Instant>,
}

impl StepWheel {
    pub(super) fn pixels(delta: ScrollDelta) -> Point<Pixels> {
        // GPUI's X11 and Wayland backends report three lines per physical
        // detent. Pixel events already carry the trackpad's movement.
        delta.pixel_delta(px(if cfg!(target_os = "linux") { 8. } else { 24. }))
    }

    pub(super) fn steps(&mut self, delta: f32) -> isize {
        if !delta.is_finite() || delta == 0. {
            return 0;
        }
        let now = Instant::now();
        if self.remainder.signum() != delta.signum()
            || self
                .last
                .is_some_and(|t| now.duration_since(t) > Duration::from_millis(350))
        {
            self.remainder = 0.;
        }
        self.last = Some(now);
        self.remainder += delta;
        let steps = (self.remainder / 24.).trunc() as isize;
        self.remainder %= 24.;
        steps
    }
}

impl Workspace {
    pub(super) fn filmstrip_window(&mut self, available: f32) -> (usize, usize) {
        let target = self.selected_id().map(|id| (self.mode, self.selected, id));
        let strip = &mut self.film;
        if target != strip.target {
            strip.follow();
            strip.target = target;
        }
        strip.range(self.filtered.len(), self.selected, available)
    }

    pub(super) fn filmstrip_events(
        &self,
        strip: Div,
        start: usize,
        end: usize,
        cx: &gpui::Context<Self>,
    ) -> Div {
        let painted = self.film.painted.clone();
        strip
            .child(
                canvas(
                    move |bounds, _, _| painted.set(Some(PaintedStrip { bounds, start, end })),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _, cx| {
                let m = event.modifiers;
                if m.control
                    || m.platform
                    || m.alt
                    || this.top_overlay().is_some()
                    || this.import_ui.open
                {
                    return;
                }
                let delta = StepWheel::pixels(event.delta);
                let x = f32::from(delta.x);
                let y = f32::from(delta.y);
                // X11 converts Shift+vertical wheel into horizontal events.
                let pixels = if x.abs() > y.abs() { x } else { y };
                if pixels == 0. {
                    return;
                }
                cx.stop_propagation();
                if this.film.direct != m.shift {
                    this.film.wheel = StepWheel::default();
                    this.film.direct = m.shift;
                }
                let steps = this.film.wheel.steps(-pixels);
                if steps == 0 {
                    return;
                }
                if m.shift {
                    this.navigate_quietly(steps, cx);
                } else if this.film.browse(
                    steps,
                    this.filtered.len(),
                    this.selected,
                    this.center_size.0 - 2. * ui::PANEL_INSET,
                ) {
                    cx.notify();
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, Filmstrip, Instant, StepWheel, ui};

    #[test]
    fn strip_clamps_and_follows_again_after_navigation() {
        let mut film = Filmstrip::default();
        let width = 4. * ui::FILM_CELL_BUDGET;
        assert_eq!(film.range(12, 4, width), (3, 7));
        assert!(film.browse(2, 12, 4, width));
        assert_eq!(film.range(12, 4, width), (5, 9));
        assert!(film.browse(99, 12, 4, width));
        assert_eq!(film.range(12, 4, width), (8, 12));
        assert!(!film.browse(1, 12, 4, width));
        assert_eq!(film.range(3, 2, width), (0, 3));
        assert_eq!(film.range(0, 0, width), (0, 0));
        assert!(film.browse(-99, 12, 4, width));
        assert_eq!(film.range(12, 4, width), (0, 4));
        film.follow();
        assert_eq!(film.range(12, 8, width), (7, 11));
    }

    #[test]
    fn fractional_wheel_events_accumulate_and_reverse() {
        let mut w = StepWheel::default();
        assert_eq!(w.steps(7.), 0);
        assert_eq!(w.steps(17.), 1);
        assert_eq!(w.steps(61.), 2);
        assert_eq!(w.steps(-6.), 0);
        assert_eq!(w.steps(-18.), -1);
        assert_eq!(w.steps(-12.), 0);
        w.last = Some(Instant::now() - Duration::from_secs(1));
        assert_eq!(w.steps(-12.), 0);
    }
}
