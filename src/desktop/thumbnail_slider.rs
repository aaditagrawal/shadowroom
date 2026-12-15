//! One thumbnail size control for Catalog and Import. The track and its
//! pointer mapping use the same logical-pixel bounds, including at HiDPI.
use super::*;

const RADIUS: f32 = 6.;
const STEP_BUTTON: f32 = ui::COMPACT_CONTROL_HEIGHT;

#[derive(Clone, Copy)]
struct Track {
    start: f32,
    travel: f32,
}

impl Track {
    fn new(bounds: Bounds<Pixels>) -> Self {
        Self {
            start: f32::from(bounds.left()) + RADIUS,
            travel: (f32::from(bounds.size.width) - 2. * RADIUS).max(1.),
        }
    }

    fn thumb(self, index: usize) -> f32 {
        self.start + self.travel * index.min(ui::GRID_SIZE_MAX) as f32 / ui::GRID_SIZE_MAX as f32
    }

    fn press(self, index: usize, x: f32) -> Drag {
        let offset = x - self.thumb(index);
        Drag {
            track: self,
            // Dragging the edge of the knob must not move it on press.
            grab: if offset.abs() <= RADIUS { offset } else { 0. },
        }
    }
}

#[derive(Clone, Copy)]
struct Drag {
    track: Track,
    grab: f32,
}

impl Drag {
    fn index(self, x: f32) -> usize {
        let fraction = (x - self.grab - self.track.start) / self.track.travel;
        (fraction.clamp(0., 1.) * ui::GRID_SIZE_MAX as f32).round() as usize
    }
}

#[derive(Default)]
pub(super) struct Slider {
    painted: Rc<Cell<Option<Bounds<Pixels>>>>,
    drag: Option<Drag>,
}

impl Slider {
    pub(super) fn begin_frame(&self) {
        self.painted.set(None);
    }

    pub(super) fn bounds(&self) -> Option<[f32; 4]> {
        let b = self.painted.get()?;
        Some([
            b.left().into(),
            b.top().into(),
            b.size.width.into(),
            b.size.height.into(),
        ])
    }

    pub(super) fn dragging(&self) -> bool {
        self.drag.is_some()
    }
}

impl Workspace {
    pub(super) fn grid_slider_width(&self) -> f32 {
        // Keep both buttons at full size even when the track must shrink.
        let step = if self.center_size.0 < 560. {
            2.
        } else if self.center_size.0 < 760. {
            4.
        } else {
            6.
        };
        2. * (ui::HAIRLINE + STEP_BUTTON + RADIUS) + step * ui::GRID_SIZE_MAX as f32
    }

    pub(super) fn grid_size_control(&self, cx: &gpui::Context<Self>) -> AnyElement {
        let index = self.grid_size.min(ui::GRID_SIZE_MAX);
        let inner = ui::CONTROL_HEIGHT - 2. * ui::HAIRLINE;
        let step = |id, label, delta, tip, key| {
            self.button(id, label, "", Cmd::GridSizeStep(delta), false, cx)
                .w(px(STEP_BUTTON))
                .h(px(inner))
                .px(px(0.))
                .text_size(ui::font(ui::text::TITLE))
                .when(
                    (delta < 0 && index == 0) || (delta > 0 && index == ui::GRID_SIZE_MAX),
                    |s| s.opacity(0.45),
                )
                .tooltip(self.tip(tip, key))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        // A fresh press can follow a missed release outside the window.
                        this.commit_grid_drag(None, cx);
                    }),
                )
                .on_mouse_move(cx.listener(|this, event, _, cx| this.move_grid_slider(event, cx)))
        };
        let painted = self.grid_slider.painted.clone();
        let rail = self.control_border();
        let accent = self.accent();
        let thumb = if self.grid_slider.dragging() {
            accent
        } else {
            self.text()
        };
        let track = div()
            .id("grid-size-track")
            .h(px(inner))
            .flex_1()
            .cursor(CursorStyle::ResizeLeftRight)
            .tooltip(self.tip(
                &format!(
                    "Thumbnail size · {} of {} · drag, use {} or press + / −",
                    index + 1,
                    ui::GRID_SIZE_MAX + 1,
                    shortcut("⌘scroll"),
                ),
                "",
            ))
            .child(
                canvas(
                    move |bounds, _, _| {
                        painted.set(Some(bounds));
                        Track::new(bounds)
                    },
                    move |bounds, track, window, _| {
                        let y = bounds.center().y;
                        let x = track.thumb(index);
                        let line = |width: f32| {
                            Bounds::new(point(px(track.start), y - px(1.)), size(px(width), px(2.)))
                        };
                        window.paint_quad(fill(line(track.travel), rail));
                        if index > 0 {
                            window.paint_quad(fill(line(x - track.start), accent));
                        }
                        let knob = Bounds::new(
                            point(px(x - RADIUS), y - px(RADIUS)),
                            size(px(2. * RADIUS), px(2. * RADIUS)),
                        );
                        window.paint_quad(fill(knob, thumb).corner_radii(px(RADIUS)));
                    },
                )
                .size_full(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let Some(bounds) = this.grid_slider.painted.get() else {
                        return;
                    };
                    if this.top_overlay().is_some() || this.quit.closing() {
                        return;
                    }
                    cx.stop_propagation();
                    this.commit_grid_drag(None, cx);
                    let x = f32::from(event.position.x);
                    let drag = Track::new(bounds).press(this.grid_size, x);
                    this.grid_slider.drag = Some(drag);
                    this.set_grid_size(drag.index(x), false, cx);
                    cx.notify();
                }),
            );
        div()
            .id("grid-size")
            .flex()
            .items_center()
            .flex_shrink_0()
            .w(px(self.grid_slider_width()))
            .h(px(ui::CONTROL_HEIGHT))
            .border_1()
            .border_color(self.group_border())
            .child(step("grid-size-down", "−", -1, "Smaller thumbnails", "-"))
            .child(track)
            .child(step("grid-size-up", "+", 1, "Larger thumbnails", "="))
            .into_any_element()
    }

    pub(super) fn move_grid_slider(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(drag) = self.grid_slider.drag else {
            return;
        };
        if !event.dragging() {
            self.commit_grid_drag(None, cx);
            return;
        }
        cx.stop_propagation();
        let index = drag.index(event.position.x.into());
        if index != self.grid_size {
            self.set_grid_size(index, false, cx);
        }
    }

    pub(super) fn finish_grid_slider(
        &mut self,
        event: &MouseUpEvent,
        cx: &mut gpui::Context<Self>,
    ) {
        self.commit_grid_drag(Some(event.position.x.into()), cx);
    }

    pub(super) fn finish_hidden_grid_slider(&mut self, cx: &mut gpui::Context<Self>) {
        if self.grid_slider.dragging() && self.grid_slider.painted.get().is_none() {
            self.commit_grid_drag(None, cx);
        }
    }

    // Releasing beyond the rail clamps to an endpoint. Losing the pointer or
    // hiding the footer keeps the last visible size. Only the first event saves.
    pub(super) fn commit_grid_drag(&mut self, x: Option<f32>, cx: &mut gpui::Context<Self>) {
        if let Some(drag) = self.grid_slider.drag.take() {
            self.set_grid_size(x.map_or(self.grid_size, |x| drag.index(x)), true, cx);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Bounds, RADIUS, Track, point, px, size, ui::GRID_SIZE_MAX};

    fn track(step: f32) -> Track {
        Track::new(Bounds::new(
            point(px(82.5), px(20.)),
            size(px(2. * RADIUS + step * GRID_SIZE_MAX as f32), px(26.)),
        ))
    }

    #[test]
    fn thumbnail_slider_reaches_every_step_and_clamps_outside_the_track() {
        for step in [2., 4., 6.] {
            let t = track(step);
            let drag = t.press(0, t.thumb(0));
            for index in 0..=GRID_SIZE_MAX {
                assert_eq!(drag.index(t.thumb(index)), index);
            }
            assert_eq!(drag.index(-100.), 0);
            assert_eq!(drag.index(400.), GRID_SIZE_MAX);
            let click = t.thumb(7) + step * 0.6;
            assert_eq!(t.press(0, click).index(click), 8);
        }
    }

    #[test]
    fn thumbnail_slider_keeps_the_grab_point_while_reversing_direction() {
        let t = track(2.);
        for offset in [-5., 5.] {
            let drag = t.press(8, t.thumb(8) + offset);
            for index in [8, 10, 16, 5, 0, 8] {
                assert_eq!(drag.index(t.thumb(index) + offset), index);
            }
        }
    }
}
