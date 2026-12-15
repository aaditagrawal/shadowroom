//! Inspect a source in Import without adding it to the catalog. The grid owns
//! focus, filters and checks. Only the view transform belongs to this page.
use super::*;

pub(super) struct ImportLoupe {
    zoom: Option<f32>,
    pan: [f32; 2],
    geometry: Rc<Cell<PaneGeometry>>,
    prefetched: bool,
    requested: Option<PreviewKind>,
}

impl Default for ImportLoupe {
    fn default() -> Self {
        Self {
            zoom: None,
            pan: [0.5; 2],
            geometry: Rc::default(),
            prefetched: false,
            requested: None,
        }
    }
}

impl ImportLoupe {
    fn kind(&self) -> PreviewKind {
        if self.zoom.is_some() {
            PreviewKind::Full
        } else {
            PreviewKind::Fit
        }
    }

    /// Like Review, a click brings the detail to the centre. Wheel zoom
    /// keeps the source pixel under the pointer through each step.
    fn zoom_at(&mut self, step: i8, at: Option<Point<Pixels>>) {
        let g = self.geometry.get();
        if step == 0 && self.zoom.is_some() {
            self.zoom = None;
            self.pan = [0.5; 2];
            return;
        }
        let mut factor = 1.;
        if g.valid() {
            let before = self.zoom.map_or_else(|| g.fit_scale(), |z| g.zoom_scale(z));
            if step != 0 {
                factor = (before / g.zoom_scale(1.) * if step > 0 { 1.25 } else { 0.8 })
                    .clamp(0.125, 8.);
            }
            let center = g.bounds.center();
            let cursor = at.unwrap_or(center);
            if step == 0 && !g.image_bounds(None, self.pan).contains(&cursor) {
                return;
            }
            let u = g.image_point(cursor, before, self.pan);
            let target = if step == 0 { center } else { cursor } - g.bounds.origin;
            self.pan = g.pan_for(u, [target.x.into(), target.y.into()], g.zoom_scale(factor));
        }
        self.zoom = Some(factor);
    }

    fn pan_by(&mut self, delta: Point<Pixels>) {
        let g = self.geometry.get();
        if !g.valid() || self.zoom.is_none() {
            return;
        }
        let overflow = g.image_bounds(self.zoom, self.pan).size - g.bounds.size;
        for (axis, span, movement) in [(0, overflow.width, delta.x), (1, overflow.height, delta.y)]
        {
            if span > px(0.) {
                self.pan[axis] =
                    (self.pan[axis] - f32::from(movement) / f32::from(span)).clamp(0., 1.);
            }
        }
    }
}

impl ImportUi {
    pub(super) fn preview_focused(&mut self, first_visible: usize) {
        if self.visible.is_empty() || self.show_history || self.confirm.is_some() {
            return;
        }
        let position = self
            .focused_position()
            .unwrap_or(first_visible.min(self.visible.len() - 1));
        self.active_field = None;
        self.panel = ImportPanel::Photos;
        self.select_position(position, GridPick::Focus);
        self.loupe = Some(ImportLoupe::default());
    }

    pub(super) fn preview_navigate(&mut self, key: &str) {
        let before = self.focused;
        if self.loupe.is_some() && self.navigate(key, 1, false).is_some() && self.focused != before
        {
            self.loupe = Some(ImportLoupe::default());
        }
    }
}

impl Workspace {
    pub(in crate::desktop) fn close_ingest_loupe(&mut self) {
        if self.import_ui.loupe.take().is_none() {
            return;
        }
        self.import_ui.range = None;
        if let Some(position) = self.import_ui.focused_position() {
            // A non-strict scroll leaves an already visible row exactly where it was.
            self.import_ui
                .scroll
                .scroll_to_item(position / self.ingest_columns(), ScrollStrategy::Center);
        }
    }

    pub(super) fn ingest_loupe_action(&mut self, action: &str) {
        if action == "open" {
            let first = self
                .import_ui
                .range
                .map_or(0, |(row, _)| row * self.ingest_columns());
            self.import_ui.preview_focused(first);
            return;
        }
        let page = &mut self.import_ui;
        let Some(&index) = page.focused.and_then(|id| page.lookup.get(&id)) else {
            return;
        };
        let Some(view) = &mut page.loupe else { return };
        match action {
            "close" => self.close_ingest_loupe(),
            "left" | "right" | "up" | "down" | "home" | "end" => page.preview_navigate(action),
            "check" => {
                page.toggle_focused();
            }
            "retry" => self.media.retry_photo(&page.previews[index], view.kind()),
            "zoom" | "in" | "out" if page.cells[index].has_preview => {
                let step = match action {
                    "in" => 1,
                    "out" => -1,
                    _ => 0,
                };
                view.zoom_at(step, None);
            }
            _ => {}
        }
    }

    pub(super) fn ingest_loupe_key(&mut self, event: &KeyDownEvent) -> bool {
        let m = event.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return false;
        }
        let action = match event.keystroke.key.as_str() {
            "tab" | "j" => return false,
            "enter" if !event.is_held => "close",
            "space" if !event.is_held => "check",
            "z" if !event.is_held => "zoom",
            "=" | "+" => "in",
            "-" => "out",
            key @ ("left" | "right" | "up" | "down" | "home" | "end") => key,
            _ => return true,
        };
        self.ingest_loupe_action(action);
        true
    }

    pub(super) fn ingest_loupe_state(&self) -> Option<Value> {
        let page = &self.import_ui;
        let view = page.loupe.as_ref()?;
        let position = page.focused_position()?;
        let i = page.visible[position];
        let photo = &page.previews[i];
        Some(json!({
            "position": position, "filename":photo.filename,
            "available":page.cells[i].has_preview, "zoom":view.zoom, "pan":view.pan,
            "ready":self.has_texture(photo, view.kind()),
            "error":self.media.photo_error(photo, view.kind()).map(|e| e.message),
        }))
    }

    pub(super) fn ingest_preview_button(&self, cx: &gpui::Context<Self>) -> Stateful<Div> {
        let label = if self.center_size.0 >= ui::scaled(610.) {
            "Preview"
        } else {
            ""
        };
        self.button(
            "ingest-preview",
            label,
            "loupe",
            Cmd::Ingest("preview:open".into()),
            false,
            cx,
        )
        .tooltip(self.tip("Preview the current item or double-click a tile", "Enter"))
    }

    /// Use the same cached thumbnail, camera companion and asynchronous decode
    /// queue as the grid and Review. Ask for full pixels only for inspection.
    pub(super) fn ingest_loupe(
        &mut self,
        position: usize,
        cx: &mut gpui::Context<Self>,
    ) -> AnyElement {
        let index = self.import_ui.visible[position];
        let cell = self.import_ui.cells[index].clone();
        let view = self.import_ui.loupe.as_mut().unwrap();
        let kind = view.kind();
        let zoom = view.zoom;
        let foreground = view.requested != Some(kind);
        let texture = if cell.has_preview {
            // Lend the array out, as in ingest_grid. No cloning source paths.
            let previews = std::mem::take(&mut self.import_ui.previews);
            let photo = &previews[index];
            if foreground {
                if self.media.request_navigation(
                    std::iter::once((photo, kind)),
                    std::iter::empty(),
                    true,
                    false,
                ) {
                    view.requested = Some(kind);
                } else {
                    self.texture_retry = true;
                }
            } else {
                self.request_preview(photo, kind);
            }
            let texture = self.texture_photo(photo, kind, cx);
            self.import_ui.previews = previews;
            texture
        } else {
            None
        };
        let actual = texture.as_ref().map(|(.., k, _)| *k);
        let loading = actual.is_none_or(|k| {
            k == PreviewKind::Thumbnail || (zoom.is_some() && k != PreviewKind::Full)
        });
        let error = self
            .media
            .photo_error(&self.import_ui.previews[index], kind);
        // Nonblocking media lookups can miss the last completion on a busy
        // queue. Keep polling until we can display the result or an error.
        if cell.has_preview && loading && error.is_none() && self.texture_inflight.is_empty() {
            let stats = self.media.stats();
            if stats.active + stats.queued == 0 {
                self.texture_retry = true;
            }
        }
        if (!loading || !cell.has_preview) && !self.import_ui.loupe.as_ref().unwrap().prefetched {
            // After the foreground pixels arrive, warm just the two adjacent
            // filtered items. Never decode neighbouring full-size images.
            self.import_ui.loupe.as_mut().unwrap().prefetched = true;
            for offset in [-1, 1] {
                if let Some(other) = position.checked_add_signed(offset)
                    && let Some(&i) = self.import_ui.visible.get(other)
                    && self.import_ui.cells[i].has_preview
                {
                    self.request_preview(&self.import_ui.previews[i], PreviewKind::Fit);
                }
            }
        }
        let page = &self.import_ui;
        let checked = page.selected.contains(&cell.id);
        let narrow = self.center_size.0 < ui::scaled(610.);
        let control = |id: &'static str, label: &str, glyph, action: &str, tip: &str, key: &str| {
            self.button(
                id,
                label,
                glyph,
                Cmd::Ingest(format!("preview:{action}")),
                false,
                cx,
            )
            .tooltip(self.tip(tip, key))
        };
        let header = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .p(px(ui::BAR_INSET))
            .gap(px(space::XS))
            .border_b_1()
            .border_color(self.border())
            .child(control(
                "ingest-back",
                if narrow { "" } else { "Grid" },
                "grid",
                "close",
                "Back to the Import grid",
                "Esc",
            ))
            .child(self.control_divider())
            .child(
                control("ingest-prev", "", "previous", "left", "Previous item", "←")
                    .when(position == 0, |s| s.opacity(0.4)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(self.muted())
                    .child(format!(
                        "{} / {}",
                        copy::count(position + 1),
                        copy::count(page.visible.len())
                    )),
            )
            .child(
                control("ingest-next", "", "next", "right", "Next item", "→")
                    .when(position + 1 == page.visible.len(), |s| s.opacity(0.4)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .overflow_hidden()
                    .child(cell.name.clone()),
            )
            .when(texture.is_some() || zoom.is_some(), |s| {
                s.when(!narrow, |s| {
                    s.child(control(
                        "ingest-zoom-out",
                        "",
                        "zoom-out",
                        "out",
                        "Zoom out",
                        "-",
                    ))
                })
                .child(control(
                    "ingest-zoom",
                    if zoom.is_some() { "Fit" } else { "100%" },
                    "",
                    "zoom",
                    if zoom.is_some() {
                        "Fit to window"
                    } else {
                        "View at 100% or click a detail"
                    },
                    "Z",
                ))
                .when(!narrow, |s| {
                    s.child(control("ingest-zoom-in", "", "zoom", "in", "Zoom in", "="))
                })
            });
        let mut pane = div()
            .id("ingest-preview-image")
            .relative()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_hidden()
            .bg(self.canvas_bg())
            .flex()
            .flex_col()
            .items_center()
            .justify_center();
        let mut detail = if !cell.has_preview {
            "This video has no still preview.".to_owned()
        } else if let Some(error) = &error {
            let reason = if texture.is_some() && zoom.is_some() {
                "Full size unavailable"
            } else {
                "Preview unavailable"
            };
            format!("{reason} · {}", error.message)
        } else if loading {
            if zoom.is_some() {
                "Loading full size…"
            } else {
                "Loading preview…"
            }
            .to_owned()
        } else {
            zoom.map_or_else(|| "Fit".to_owned(), |z| format!("{:.0}%", z * 100.))
        };
        if let Some((image, w, h, source, _, _)) = texture {
            if !loading {
                let origin = if page.items[index].kind == "video" {
                    " · video still"
                } else if source.rendered_raw {
                    " · sensor RAW"
                } else if source.embedded_raw {
                    " · embedded JPEG"
                } else if let Some(path) = page.previews[index].companion_path.as_deref() {
                    if shadowroom::heif::is_heif(path) {
                        " · paired HEIF"
                    } else {
                        " · paired JPEG"
                    }
                } else {
                    ""
                };
                detail.push_str(&format!(" · {w} × {h}{origin}"));
            }
            pane = self.ingest_image(pane, image, (w, h), source, cx);
        } else {
            pane = pane.child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .px(px(ui::PANEL_INSET))
                    .text_center()
                    .whitespace_normal()
                    .text_color(self.muted())
                    .child(detail.clone()),
            );
            detail = format!("{} · {}", cell.name, cell.detail);
        }
        let footer = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(space::SM))
            .p(px(ui::BAR_INSET))
            .border_t_1()
            .border_color(self.border())
            .child(control(
                "ingest-preview-check",
                if checked { "Checked" } else { "Unchecked" },
                if checked { "selected" } else { "select" },
                "check",
                "Include or leave out this item",
                "Space",
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .overflow_hidden()
                    .text_color(self.muted())
                    .child(detail),
            )
            .when(error.is_some(), |s| {
                s.child(control(
                    "ingest-preview-retry",
                    "Retry",
                    "refresh",
                    "retry",
                    "Try reading this source again",
                    "",
                ))
            });
        div()
            .id("ingest-loupe")
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .h_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(header)
            .child(pane)
            .child(footer)
            .into_any_element()
    }

    fn ingest_image(
        &self,
        pane: Stateful<Div>,
        image: Arc<RenderImage>,
        (w, h): (u32, u32),
        source: TextureSource,
        cx: &gpui::Context<Self>,
    ) -> Stateful<Div> {
        let view = self.import_ui.loupe.as_ref().unwrap();
        let geometry = view.geometry.clone();
        let pan = view.pan;
        let zoom = view.zoom;
        let source_scale =
            (source.width.max(w) as f32 / w as f32).max(source.height.max(h) as f32 / h as f32);
        pane.child(
            gpui::canvas(
                move |bounds, window, _| {
                    let pane = PaneGeometry {
                        bounds,
                        width: w,
                        height: h,
                        source_scale,
                        scale_factor: window.scale_factor(),
                    };
                    geometry.set(pane);
                    pane
                },
                move |_, pane, window, _| {
                    let _ = window.paint_image(
                        pane.image_bounds(zoom, pan),
                        Corners::default(),
                        image.clone(),
                        0,
                        false,
                    );
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
        .cursor(if zoom.is_none() {
            CursorStyle::PointingHand
        } else if self.pan_drag.holds(false) {
            CursorStyle::ClosedHand
        } else {
            CursorStyle::OpenHand
        })
        .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
            if let ClickEvent::Mouse(click) = event
                && click.down.button == MouseButton::Left
                && let Some(view) = &mut this.import_ui.loupe
            {
                let delta = click.up.position - click.down.position;
                if f32::from(delta.x).abs() < 4. && f32::from(delta.y).abs() < 4. {
                    view.zoom_at(0, Some(click.up.position));
                    cx.notify();
                }
            }
        }))
        .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _, cx| {
            let Some(view) = &mut this.import_ui.loupe else {
                return;
            };
            let delta = event.delta.pixel_delta(px(24.));
            if event.modifiers.control || event.modifiers.platform {
                if delta.y != px(0.) {
                    view.zoom_at(if delta.y > px(0.) { 1 } else { -1 }, Some(event.position));
                }
            } else if view.zoom.is_some() {
                view.pan_by(delta);
            } else {
                return;
            }
            cx.notify();
        }))
        .when(zoom.is_some(), |s| {
            s.on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.pan_drag = PanDrag::press(false, event.position);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some(delta) = this
                    .pan_drag
                    .motion(false, event.position, event.dragging())
                    && let Some(view) = &mut this.import_ui.loupe
                {
                    view.pan_by(delta);
                    cx.notify();
                }
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Bounds, ImportLoupe, PaneGeometry, PreviewKind, point, px, size};

    #[test]
    fn import_loupe_centres_a_clicked_detail_and_pans_at_source_resolution() {
        let mut view = ImportLoupe::default();
        let mut g = PaneGeometry {
            bounds: Bounds::new(point(px(80.), px(44.)), size(px(600.), px(400.))),
            width: 1200,
            height: 600,
            source_scale: 4.,
            scale_factor: 2.,
        };
        view.geometry.set(g);
        view.zoom_at(0, Some(point(px(100.), px(60.))));
        assert_eq!(view.zoom, None, "letterbox is outside the image");
        view.zoom_at(0, Some(point(px(530.), px(244.))));
        assert_eq!(view.kind(), PreviewKind::Full);
        let placed = g.image_bounds(view.zoom, view.pan);
        assert_eq!(placed.size, size(px(2400.), px(1200.)));
        assert_eq!(
            g.image_point(g.bounds.center(), g.zoom_scale(1.), view.pan),
            [0.75, 0.5]
        );
        g.width *= 4;
        g.height *= 4;
        g.source_scale = 1.;
        view.geometry.set(g);
        assert_eq!(
            placed,
            g.image_bounds(view.zoom, view.pan),
            "refine in place"
        );
        let cursor = point(px(500.), px(210.));
        let before = g.image_point(cursor, g.zoom_scale(1.), view.pan);
        view.zoom_at(1, Some(cursor));
        let after = g.image_point(cursor, g.zoom_scale(view.zoom.unwrap()), view.pan);
        for i in 0..2 {
            assert!((before[i] - after[i]).abs() < 0.0001);
        }
        view.pan_by(point(px(8000.), px(-8000.)));
        assert_eq!(view.pan, [0., 1.]);
        view.zoom_at(0, None);
        assert_eq!(view.kind(), PreviewKind::Fit);
        assert_eq!(view.pan, [0.5; 2]);
    }
}
