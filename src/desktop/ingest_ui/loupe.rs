//! Inspect a source in Import without adding it to the catalog. The grid owns
//! focus, filters and checks. The preview owns its transform and Properties panel.
use super::*;

fn neighbour_budget(stats: &MediaStats, texture_bytes: usize, pressure: usize) -> Option<usize> {
    if pressure != 0 || stats.active != 0 || stats.queued != 0 || stats.memory_budget_bytes == 0 {
        return None;
    }
    let spare = stats
        .memory_budget_bytes
        .saturating_sub(stats.memory_bytes.saturating_add(stats.inflight_bytes));
    Some(spare.min((stats.memory_budget_bytes / 3).saturating_sub(texture_bytes)))
}

/// One prospective open. Never put a speculative Full request in the grid.
#[derive(Clone, Copy)]
pub(super) enum GridFit {
    Waiting(Instant),
    Requested,
}

fn grid_fit_source(photo: &Photo, drives: &[Drive]) -> bool {
    let path = photo.preview_path();
    let bytes = if photo.companion_path.is_some() {
        photo.companion_size_bytes
    } else {
        photo.size_bytes
    };
    !photo.is_remote()
        && (1..=32 * 1024 * 1024).contains(&bytes)
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg"))
        && !drives
            .iter()
            .any(|d| d.removable && path.starts_with(&d.path))
}

fn grid_fit_budget(stats: &MediaStats, texture_bytes: usize, pressure: usize) -> bool {
    // Leave room both for a maximum-size Fit and for the decoder. The
    // pipeline still applies exact admission after reading the JPEG header.
    neighbour_budget(stats, texture_bytes, pressure).is_some_and(|spare| spare >= 2560 * 2560 * 4)
        && stats
            .memory_budget_bytes
            .saturating_sub(stats.memory_bytes.saturating_add(stats.inflight_bytes))
            >= 128 * 1024 * 1024
}

pub(super) struct ImportLoupe {
    zoom: Option<f32>,
    pan: [f32; 2],
    /// Follow the window size until the user explicitly toggles the panel.
    properties: Option<bool>,
    geometry: Rc<Cell<PaneGeometry>>,
    prefetched: bool,
    requested: Option<PreviewKind>,
    retry_video: bool,
}

impl Default for ImportLoupe {
    fn default() -> Self {
        Self {
            zoom: None,
            pan: [0.5; 2],
            properties: None,
            geometry: Rc::default(),
            prefetched: false,
            requested: None,
            retry_video: false,
        }
    }
}

impl ImportLoupe {
    fn show_properties(&self, width: f32) -> bool {
        self.properties
            .unwrap_or(width >= ui::CENTER_MIN_WIDTH + ui::scaled(ui::INFO_MIN_WIDTH))
    }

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
    pub(in crate::desktop) fn previewing_source(&self) -> bool {
        self.open && self.loupe.is_some() && !self.show_history && !self.deep.viewing
    }

    /// Only immediate neighbours in the active filter can be prefetched.
    /// Camera movie thumbnails and clips retain their explicit play path.
    fn still_neighbours(&self, position: usize) -> [Option<usize>; 2] {
        [-1, 1].map(|offset| {
            let neighbour = position.checked_add_signed(offset)?;
            let &index = self.visible.get(neighbour)?;
            (self.cells[index].source == IngestPreview::Photo).then_some(index)
        })
    }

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
        self.grid_fit = None;
        self.loupe = Some(ImportLoupe::default());
    }

    pub(super) fn preview_navigate(&mut self, key: &str) {
        let before = self.focused;
        let Some(view) = &self.loupe else { return };
        let properties = view.properties;
        if self.navigate(key, 1, false).is_some() && self.focused != before {
            self.loupe = Some(ImportLoupe {
                properties,
                ..Default::default()
            });
        }
    }
}

impl Workspace {
    /// Reuse the Import poll. No timer task, no work for an untouched grid,
    /// and at most one background Fit for a stable focus on a local JPEG.
    pub(super) fn prepare_focused_import_fit(&mut self) -> bool {
        let Some(GridFit::Waiting(start)) = self.import_ui.grid_fit else {
            return false;
        };
        if start.elapsed() < Duration::from_millis(200) {
            return false;
        }
        self.import_ui.grid_fit = None;
        let page = &self.import_ui;
        if self.quit != QuitState::Open
            || !self.window_active
            || self.top_overlay().is_some()
            || !self.ingest_grid_active()
            || page.active_field.is_some()
            || page.active()
            || page.deep.running()
            || page.scanning()
            || page.scan.as_ref().is_none_or(|scan| scan.card)
            || !self.texture_inflight.is_empty()
        {
            return false;
        }
        let Some(position) = page.focused_position() else {
            return false;
        };
        let index = page.visible[position];
        let photo = &page.previews[index];
        if page.cells[index].source != IngestPreview::Photo
            || !grid_fit_source(photo, &self.drives)
            || !self.has_texture(photo, PreviewKind::Thumbnail)
            || self.has_texture(photo, PreviewKind::Fit)
            || !grid_fit_budget(
                &self.media.stats(),
                self.texture_bytes,
                self.texture_pressure,
            )
        {
            return false;
        }
        if self.media.request_navigation(
            std::iter::empty(),
            std::iter::once((photo, PreviewKind::Fit)),
            false,
            true,
        ) {
            self.import_ui.grid_fit = Some(GridFit::Requested);
            return true;
        }
        false
    }

    pub(super) fn focused_import_texture(
        &mut self,
        previews: &[Photo],
        cx: &mut gpui::Context<Self>,
    ) -> Option<AnyElement> {
        if !matches!(self.import_ui.grid_fit, Some(GridFit::Requested)) {
            return None;
        }
        let index = self.import_ui.visible[self.import_ui.focused_position()?];
        let photo = &previews[index];
        let image = self.ingest_fit_textures(std::iter::once(photo), cx);
        if image.is_some() || self.media.photo_error(photo, PreviewKind::Fit).is_some() {
            self.import_ui.grid_fit = None;
        }
        image
    }

    /// Admit a still on the input event itself. A busy lock or a pending
    /// Catalog handoff leaves the normal render-time request responsible.
    fn preload_ingest_loupe(&mut self) {
        let page = &self.import_ui;
        if !page.open
            || page.show_history
            || page.deep.viewing
            || self.preview_foreground.get().is_some()
        {
            return;
        }
        let Some(view) = &page.loupe else { return };
        // Zoom is the user's explicit request for detail. The same admission
        // path handles returning to Fit, without speculative Full decodes.
        let kind = view.kind();
        if view.requested == Some(kind) {
            return;
        }
        let Some(position) = page.focused_position() else {
            return;
        };
        let index = page.visible[position];
        if page.cells[index].source != IngestPreview::Photo {
            return;
        }
        let photo = &page.previews[index];
        let current = (!self.has_texture(photo, kind)).then_some((photo, kind));
        if self
            .media
            .request_navigation(current.into_iter(), std::iter::empty(), true, false)
        {
            self.import_ui.loupe.as_mut().unwrap().requested = Some(kind);
        }
    }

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
            self.preload_ingest_loupe();
            return;
        }
        let page = &mut self.import_ui;
        let Some(&index) = page.focused.and_then(|id| page.lookup.get(&id)) else {
            return;
        };
        let Some(view) = &mut page.loupe else { return };
        match action {
            "close" => self.close_ingest_loupe(),
            "properties" => view.properties = Some(!view.show_properties(self.center_size.0)),
            "show-properties" => view.properties = Some(true),
            "left" | "right" | "up" | "down" | "home" | "end" => {
                page.preview_navigate(action);
                self.preload_ingest_loupe();
            }
            "check" => {
                page.toggle_focused();
            }
            "retry" if page.cells[index].source == IngestPreview::Video => {
                // Keep the request across a busy media lock, but never
                // across a navigation to another source.
                view.retry_video = true;
            }
            "retry" => self.media.retry_photo(&page.previews[index], view.kind()),
            "zoom" | "in" | "out" if page.cells[index].source == IngestPreview::Photo => {
                let step = match action {
                    "in" => 1,
                    "out" => -1,
                    _ => 0,
                };
                view.zoom_at(step, None);
                self.preload_ingest_loupe();
            }
            _ => {}
        }
    }

    pub(super) fn ingest_loupe_key(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        let m = event.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return false;
        }
        let action = match event.keystroke.key.as_str() {
            "tab" | "j" => return false,
            "enter" if !event.is_held => "close",
            "space" if !event.is_held => "check",
            "i" if !m.shift && !event.is_held => "properties",
            "p" if !m.shift && !event.is_held => {
                self.open_video_player(None, cx);
                return true;
            }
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
        let error = self.media.photo_error(photo, view.kind());
        let source = page.cells[i].source;
        let video = source != IngestPreview::Photo;
        let ready = self.has_texture(photo, view.kind());
        Some(json!({
            "position": position, "filename":photo.filename,
            "properties": view.show_properties(self.center_size.0),
            "available": !video || error.is_none() || ready || self.has_texture(photo, PreviewKind::Thumbnail),
            "video":video, "player":video && !photo.is_remote(),
            "source":match source {
                IngestPreview::Photo => "photo",
                IngestPreview::Thm => "thm",
                IngestPreview::Video => "video",
            },
            "zoom":view.zoom, "pan":view.pan, "ready":ready,
            "error":error.map(|e| e.message),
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
        // Lend the array out, as in ingest_grid. No cloning source paths.
        let mut previews = std::mem::take(&mut self.import_ui.previews);
        let original = self.import_ui.cells[index].source;
        self.use_video_if_thm_failed(index, &mut previews[index], PreviewKind::Fit);
        let photo = &previews[index];
        let id = self.import_ui.cells[index].id;
        let cell_source = self.import_ui.cells[index].source;
        let cell = self.import_ui.tile_labels(index);
        let video = cell_source != IngestPreview::Photo;
        // A display texture can outlive its CPU buffer. Returning to that
        // item should cancel stale grid work without another decode.
        let kind = self.import_ui.loupe.as_ref().unwrap().kind();
        let resident = self.has_texture(photo, kind);
        let decode_movie = cell_source == IngestPreview::Video && !resident;
        let view = self.import_ui.loupe.as_mut().unwrap();
        let zoom = view.zoom;
        let foreground = view.requested != Some(kind) || original != cell_source;
        if foreground || decode_movie || view.retry_video {
            let admitted = if view.retry_video {
                self.media.retry_import_video(photo)
            } else if decode_movie {
                self.media.request_import_video(photo, foreground)
            } else {
                self.media.request_navigation(
                    (!resident).then_some((photo, kind)).into_iter(),
                    std::iter::empty(),
                    true,
                    false,
                )
            };
            if admitted {
                view.requested = Some(kind);
                view.retry_video = false;
            } else {
                view.requested = None;
                self.texture_retry = true;
            }
        } else if !resident {
            self.request_preview(photo, kind);
        }
        let texture = self.texture_photo(photo, kind, cx);
        let actual = texture.as_ref().map(|(.., k, _)| *k);
        let neighbours = if !video && zoom.is_none() && actual == Some(PreviewKind::Fit) {
            let neighbours = self.import_ui.still_neighbours(position);
            self.ingest_fit_textures(neighbours.into_iter().flatten().map(|i| &previews[i]), cx)
        } else {
            None
        };
        self.import_ui.previews = previews;
        let loading = actual.is_none_or(|k| {
            k == PreviewKind::Thumbnail || (zoom.is_some() && k != PreviewKind::Full)
        });
        let error = if loading {
            self.media
                .photo_error(&self.import_ui.previews[index], kind)
        } else {
            None
        };
        // Nonblocking media lookups can miss the last completion on a busy
        // queue. Keep polling until we can display the result or an error.
        if loading && error.is_none() && self.texture_inflight.is_empty() {
            let stats = self.media.stats();
            if stats.active + stats.queued == 0 {
                self.texture_retry = true;
            }
        }
        if (!loading || error.is_some()) && !self.import_ui.loupe.as_ref().unwrap().prefetched {
            // After the foreground pixels arrive, warm just the two adjacent
            // filtered items. Never decode neighbouring full-size images.
            self.import_ui.loupe.as_mut().unwrap().prefetched = true;
            for i in self
                .import_ui
                .still_neighbours(position)
                .into_iter()
                .flatten()
            {
                self.request_preview(&self.import_ui.previews[i], PreviewKind::Fit);
            }
        }
        let page = &self.import_ui;
        let checked = page.selected.contains(&id);
        let narrow = self.center_size.0 < ui::scaled(610.);
        let show_properties = page
            .loupe
            .as_ref()
            .unwrap()
            .show_properties(self.center_size.0);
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
            .when(video, |s| s.child(self.player_button(id, cx)))
            .when(!video && (texture.is_some() || zoom.is_some()), |s| {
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
            })
            .child(
                self.toggle_button(
                    "ingest-properties-toggle",
                    if narrow { "" } else { "Properties" },
                    "panel-right",
                    Cmd::Inspector,
                    show_properties,
                    cx,
                )
                .tooltip(self.tip("Show or hide source properties", "I")),
            );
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
        let mut detail = if let Some(error) = &error {
            let reason = if video {
                "Video frame unavailable"
            } else if texture.is_some() && zoom.is_some() {
                "Full size unavailable"
            } else {
                "Preview unavailable"
            };
            format!("{reason} · {}", error.message)
        } else if loading {
            if video {
                "Loading video still…"
            } else if zoom.is_some() {
                "Loading full size…"
            } else {
                "Loading preview…"
            }
            .to_owned()
        } else {
            zoom.map_or_else(|| "Fit".to_owned(), |z| format!("{:.0}%", z * 100.))
        };
        let properties =
            show_properties.then(|| self.ingest_properties(index, texture.as_ref().map(|t| &t.3)));
        if let Some((image, w, h, source, _, _)) = texture {
            if !loading {
                let origin = if cell_source == IngestPreview::Thm {
                    " · camera thumbnail"
                } else if video {
                    " · video frame"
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
            pane = self.ingest_image(pane, image, (w, h), source, video, cx);
        } else {
            pane = pane
                .when(video, |s| {
                    s.gap(px(space::SM)).child(self.video_placeholder())
                })
                .child(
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
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .child(pane)
                    .children(properties),
            )
            .child(footer)
            .children(neighbours)
            .into_any_element()
    }

    /// Read the scanned group, never the catalog selection or a movie's THM.
    /// A decoded still can supply dimensions when the EXIF header did not.
    fn ingest_properties(&self, index: usize, source: Option<&TextureSource>) -> AnyElement {
        let group = &self.import_ui.items[index];
        let photo = &group.photo;
        // Opening the panel explicitly in a narrow window should still leave
        // room to see the photo, even with the largest text setting.
        let width = (self.center_size.0 - ui::CENTER_MIN_WIDTH)
            .clamp(ui::scaled(ui::INFO_MIN_WIDTH), ui::scaled(ui::INFO_WIDTH))
            .min((self.center_size.0 * 0.6).max(0.));
        let mut body = div()
            .id("ingest-properties")
            .w(px(width))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .bg(self.panel())
            .border_l_1()
            .border_color(self.border())
            .p(px(ui::PANEL_INSET))
            .child(
                div()
                    .id("ingest-properties-name")
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(ui::font(ui::text::TITLE))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .tooltip(self.tip(&photo.filename, ""))
                    .child(photo.filename.clone()),
            );
        let exposure = exposure_line(photo);
        if !exposure.is_empty() {
            body = body.child(div().pt(px(space::XS)).child(exposure.join("  ")));
        }
        body = body
            .child(self.inspector_section("File"))
            .child(self.metadata_row("Type", file_type(photo)))
            .child(self.metadata_row("Size", copy::fmt_bytes(group.primary.size)));
        if photo.width > 0 && photo.height > 0 {
            body = body.child(
                self.metadata_row("Dimensions", format!("{} × {}", photo.width, photo.height)),
            );
        } else if group.kind != "video"
            && let Some(source) =
                source.filter(|s| !s.camera_thumbnail && s.width > 0 && s.height > 0)
        {
            let label = if source.embedded_raw || group.companion.is_some() {
                "Preview pixels"
            } else {
                "Dimensions"
            };
            body = body
                .child(self.metadata_row(label, format!("{} × {}", source.width, source.height)));
        }
        // Keep the card's last directory visible even on long mount paths.
        let folder = photo_folder(photo);
        let row_chars = ((width - 2. * ui::PANEL_INSET - space::MD) / ui::scaled(7.4)) as usize;
        let short = copy::middle_path(&folder, row_chars.saturating_sub("Folder".len()));
        body = body.child(self.metadata_row_with_tip("Folder", &short, &folder));
        if let Some(pair) = &group.companion {
            let name = pair.path.file_name().unwrap_or_default().to_string_lossy();
            body = body.child(self.metadata_row("Paired with", name.into_owned()));
        }
        if !group.sidecars.is_empty() {
            body = body.child(self.metadata_row("Sidecars", copy::count(group.sidecars.len())));
        }
        if group.companion.is_some() || !group.sidecars.is_empty() {
            body = body.child(self.metadata_row("Total size", copy::fmt_bytes(group.bytes())));
        }
        if let Some(time) = photo.capture_short() {
            body = body
                .child(self.inspector_section("Capture"))
                .child(self.metadata_row("Captured", time));
            if let Some(offset) = &photo.captured_offset {
                body = body.child(self.metadata_row("UTC offset", offset.clone()));
            }
        } else {
            let time = self.import_ui.cells[index]
                .wall_time
                .format("%Y-%m-%d %H:%M:%S");
            body = body.child(self.metadata_row("Modified", time.to_string()));
        }
        if !photo.camera.is_empty() || !photo.lens.is_empty() || !group.make.is_empty() {
            body = body.child(self.inspector_section("Equipment"));
            for (name, value) in [
                ("Make", &group.make),
                ("Camera", &photo.camera),
                ("Lens", &photo.lens),
            ] {
                if !value.trim().is_empty() {
                    body = body.child(self.metadata_row(name, value.clone()));
                }
            }
        }
        body.into_any_element()
    }

    /// As in Review, prepare a decoded Fit's display copy and atlas upload
    /// before the next key. Never request another decode here. Leave the
    /// foreground and existing cache alone under pressure or during zoom.
    fn ingest_fit_textures<'a>(
        &mut self,
        photos: impl Iterator<Item = &'a Photo>,
        cx: &mut gpui::Context<Self>,
    ) -> Option<AnyElement> {
        let mut spare = neighbour_budget(
            &self.media.stats(),
            self.texture_bytes,
            self.texture_pressure,
        )?;
        let mut images = Vec::new();
        for photo in photos {
            // A full-resolution CPU buffer may survive a recent zoom.
            // Do not turn it into a speculative full-size GPU allocation.
            if self.has_texture(photo, PreviewKind::Full) {
                continue;
            }
            if !self.has_texture(photo, PreviewKind::Fit) {
                let Some(fit) = self
                    .media
                    .inspect_photo(photo)
                    .and_then(|entry| entry.preview)
                    .filter(|p| p.kind == PreviewKind::Fit)
                else {
                    continue;
                };
                let Some(remaining) = spare.checked_sub(fit.rgba.len()) else {
                    continue;
                };
                spare = remaining;
            }
            if let Some((image, ..)) = self
                .texture_photo(photo, PreviewKind::Fit, cx)
                .filter(|texture| texture.4 == PreviewKind::Fit)
            {
                images.push(img(image).size_full());
            }
        }
        (!images.is_empty()).then(|| {
            div()
                .absolute()
                .size(px(1.))
                .opacity(0.)
                .children(images)
                .into_any_element()
        })
    }

    fn ingest_image(
        &self,
        pane: Stateful<Div>,
        image: Arc<RenderImage>,
        (w, h): (u32, u32),
        source: TextureSource,
        video: bool,
        cx: &gpui::Context<Self>,
    ) -> Stateful<Div> {
        let view = self.import_ui.loupe.as_ref().unwrap();
        let geometry = view.geometry.clone();
        let pan = view.pan;
        let zoom = view.zoom;
        let source_scale =
            (source.width.max(w) as f32 / w as f32).max(source.height.max(h) as f32 / h as f32);
        let pane = pane.child(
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
        );
        // A still is not a full-resolution photograph. Don't expose RAW
        // detail controls or schedule a Full decode for clips.
        if video {
            return pane;
        }
        pane.cursor(if zoom.is_none() {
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
                    this.preload_ingest_loupe();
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
                    this.preload_ingest_loupe();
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
    fn grid_preview_only_waits_for_explicit_visible_single_focus() {
        use super::{super::responsive_tests::import_fixture, GridFit, GridPick};
        let mut page = import_fixture();
        page.thumbnail_columns = 3;
        page.range = Some((0, 2));
        assert!(page.grid_fit.is_none());
        page.select_position(0, GridPick::Focus);
        assert!(matches!(page.grid_fit, Some(GridFit::Waiting(_))));
        page.select_position(1, GridPick::Range);
        assert!(page.grid_fit.is_none());
        page.select_position(3, GridPick::Focus);
        page.toggle_focused();
        assert!(page.grid_fit.is_none());
        page.select_position(6, GridPick::Focus);
        assert!(page.grid_fit.is_none());
        page.select_position(2, GridPick::Focus);
        page.preview_focused(0);
        assert!(page.grid_fit.is_none());
        page.preview_navigate("right");
        assert!(page.grid_fit.is_none());
    }

    #[test]
    fn grid_preview_skips_removable_giant_and_raw_sources_but_allows_jpeg_pairs() {
        use super::{Drive, Photo, grid_fit_source};
        let mut photo = Photo {
            path: "/photos/image.ORF".into(),
            size_bytes: 1024,
            ..Photo::default()
        };
        assert!(!grid_fit_source(&photo, &[]));
        photo.companion_path = Some("/photos/image.JpG".into());
        photo.companion_size_bytes = 4 * 1024 * 1024;
        assert!(grid_fit_source(&photo, &[]));
        photo.companion_size_bytes = 64 * 1024 * 1024;
        assert!(!grid_fit_source(&photo, &[]));
        let card = Drive {
            path: "/media/card".into(),
            removable: true,
            name: "Card".into(),
            photo_folders: vec![],
            volume: String::new(),
        };
        photo.companion_path = None;
        photo.path = "/media/card/DCIM/IMG_001.jpeg".into();
        assert!(!grid_fit_source(&photo, &[card]));
    }

    #[test]
    fn grid_preview_yields_to_other_work_and_memory_pressure() {
        use super::{MediaStats, grid_fit_budget};
        let mb = 1024 * 1024;
        let mut stats = MediaStats {
            memory_budget_bytes: 512 * mb,
            memory_bytes: 30 * mb,
            ..Default::default()
        };
        assert!(grid_fit_budget(&stats, 10 * mb, 0));
        assert!(!grid_fit_budget(&stats, 160 * mb, 0));
        assert!(!grid_fit_budget(&stats, 0, 1));
        stats.active = 1;
        assert!(!grid_fit_budget(&stats, 0, 0));
        stats.active = 0;
        stats.inflight_bytes = 420 * mb;
        assert!(!grid_fit_budget(&stats, 0, 0));
    }

    #[test]
    fn import_loupe_only_warms_filtered_still_neighbours() {
        use super::super::{IngestPreview, responsive_tests::import_fixture};
        let mut page = import_fixture();
        page.visible = vec![1, 3, 5, 7, 9];
        assert_eq!(page.still_neighbours(0), [None, Some(3)]);
        assert_eq!(page.still_neighbours(2), [Some(3), Some(7)]);
        assert_eq!(page.still_neighbours(4), [Some(7), None]);
        page.cells[3].source = IngestPreview::Video;
        page.cells[7].source = IngestPreview::Thm;
        assert_eq!(page.still_neighbours(2), [None, None]);
        assert_eq!(page.still_neighbours(1), [Some(1), Some(5)]);
    }

    #[test]
    fn import_loupe_respects_foreground_work_and_both_memory_limits() {
        use super::{MediaStats, neighbour_budget};
        let mut stats = MediaStats {
            memory_budget_bytes: 900,
            memory_bytes: 500,
            inflight_bytes: 200,
            ..Default::default()
        };
        assert_eq!(neighbour_budget(&stats, 0, 0), Some(200));
        assert_eq!(neighbour_budget(&stats, 250, 0), Some(50));
        assert_eq!(neighbour_budget(&stats, 310, 0), Some(0));
        assert_eq!(neighbour_budget(&stats, 0, 1), None);
        stats.active = 1;
        assert_eq!(neighbour_budget(&stats, 0, 0), None);
        stats.active = 0;
        stats.queued = 1;
        assert_eq!(neighbour_budget(&stats, 0, 0), None);
        assert_eq!(neighbour_budget(&MediaStats::default(), 0, 0), None);
    }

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
