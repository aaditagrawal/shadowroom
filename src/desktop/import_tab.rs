//! The Import tab: a view of its own in the title bar, beside Catalog,
//! Review, Compare and Survey, rather than a panel laid over Catalog.
//!
//! `ImportUi::open` means "Import is the current tab". Switching to another
//! tab only hides it: the scan, the checked photos, the session list and the
//! Destination and Naming fields stay as they were, so the user can look at
//! Catalog mid-selection and come back. A card inserted meanwhile scans in the
//! background and badges the tab with its new photos instead of taking the
//! user away from what they are culling.
use super::*;

/// The tab shortcut, in line with G / L / C / S (I is the Inspector).
pub(super) const IMPORT_TAB_KEY: &str = "M";

impl Workspace {
    /// One title-bar view tab. Import and the photo views share this look:
    /// an underline and full ink when current, an optional count badge.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn view_tab(
        &self,
        label: &'static str,
        glyph: &'static str,
        key: &'static str,
        active: bool,
        badge: Option<usize>,
        iconic: bool,
        cmd: Cmd,
        cx: &gpui::Context<Self>,
    ) -> Stateful<Div> {
        let hover = self.hover_bg();
        let tip = match badge {
            Some(count) => format!(
                "{label} view · {} new on {}",
                copy::count(count),
                self.import_ui.source.file_name().map_or_else(
                    || self.import_ui.source.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                )
            ),
            None if matches!(cmd, Cmd::View(ViewMode::Compare)) => {
                if self.multi.len() == 2 {
                    "Compare the two selected photos".into()
                } else if self.reference.is_some() {
                    "Compare with the pinned photo".into()
                } else {
                    "Keep this photo on the left and choose another on the right".into()
                }
            }
            None => format!("{label} view"),
        };
        div()
            .id(SharedString::from(format!(
                "header-{}",
                label.to_lowercase()
            )))
            .relative()
            .h_full()
            .px(px(if iconic { space::SM } else { space::MD }))
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(space::SM))
            .border_b_2()
            .border_color(if active {
                self.accent()
            } else {
                transparent_black()
            })
            .text_color(if active { self.text() } else { self.muted() })
            .when(active, |s| s.font_weight(FontWeight::MEDIUM))
            .cursor_pointer()
            .occlude()
            .when(!active, |s| s.hover(move |s| s.bg(hover)))
            .child(icon(
                glyph,
                if active {
                    self.c("icon", "#b8b8b8")
                } else {
                    self.icon_muted()
                },
            ))
            .when(!iconic, |s| s.child(label))
            .when_some(badge, |s, count| {
                if iconic {
                    // No room for a number: a dot, placed so the tab never shifts.
                    s.child(
                        div()
                            .absolute()
                            .top(px(space::SM))
                            .right(px(space::XS))
                            .size(px(6.))
                            .rounded_full()
                            .bg(self.accent()),
                    )
                } else {
                    s.child(
                        div()
                            .id(SharedString::from(format!(
                                "header-{}-badge",
                                label.to_lowercase()
                            )))
                            .text_size(ui::font(ui::text::LABEL))
                            .text_color(self.accent())
                            .font_weight(FontWeight::MEDIUM)
                            .child(copy::count(count)),
                    )
                }
            })
            .tooltip(self.tip(&tip, key))
            .on_click(cx.listener(move |this, _, window, cx| this.execute(cmd.clone(), window, cx)))
    }

    /// New photos waiting on an inserted card while another tab is shown.
    /// It clears once Import is shown, the card leaves, or its photos are
    /// imported (committed photos stop counting as new).
    pub(super) fn import_badge(&self) -> Option<usize> {
        let ui = &self.import_ui;
        let on_card = self
            .drives
            .iter()
            .any(|drive| drive.removable && drive.path == ui.source);
        (!ui.open
            && on_card
            && ui.scan.as_ref().is_some_and(|scan| scan.card)
            && !ui.scanning()
            && !ui.job_here()
            && ui.new_count > 0)
            .then_some(ui.new_count)
    }

    /// Switches from Import to another tab, keeping everything Import shows
    /// for coming back; only a field caret, an open dropdown and a resize in
    /// progress end.
    pub(super) fn leave_import(&mut self) {
        if !self.import_ui.open {
            return;
        }
        self.cancel_ingest_resize();
        self.import_ui.open = false;
        self.import_ui.menu = None;
        self.import_ui.active_field = None;
    }

    /// The Import tab on `path` (a drive row, a source in the picker): the
    /// source already scanned there is shown as left, checked photos and
    /// all; any other is scanned.
    pub(super) fn show_import_source(&mut self, path: PathBuf, cx: &mut gpui::Context<Self>) {
        if self.import_ui.source == path
            && (self.import_ui.scan.as_ref().is_some_and(|scan| scan.card)
                || self.import_ui.scanning())
        {
            self.ingest_action("show", cx);
        } else {
            self.scan_for_import(path, ImportSource::Card);
        }
    }

    /// A card was inserted ("When a card is inserted: Ask"). It is scanned
    /// read-only straight away, but the current tab stays: the Import tab
    /// badges the new photos and a notice offers to show them. Auto import
    /// still opens Import on the job it starts.
    pub(super) fn card_inserted(&mut self, path: PathBuf, volume: String) {
        let auto = self.settings.ingest_on_insert == "auto";
        let showing = self.import_ui.open;
        if !self.import_ui.card_detected(path.clone(), volume, auto) {
            return;
        }
        self.scan_for_import(path.clone(), ImportSource::Card);
        if showing || auto {
            return;
        }
        self.leave_import();
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        self.announce_action(
            format!("{name} inserted · checking for new photos"),
            Tone::Info,
            "Show Import",
            Cmd::Ingest("show".into()),
            IMPORT_TAB_KEY,
        );
    }

    /// Keys the Import tab hands to the tab bar: the view keys (G, L or E,
    /// C, S, as bound) switch tabs from the Import grid as they do anywhere
    /// else. A text field or an open dropdown keeps its letters.
    pub(super) fn import_tab_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        if !self.import_ui.open
            || self.import_ui.active_field.is_some()
            || self.import_ui.menu.is_some()
        {
            return false;
        }
        use shadowroom::controls::Command as C;
        let keystroke = &event.keystroke;
        let plain = !keystroke.modifiers.modified();
        let cmd = match shadowroom::controls::command_for_keystroke(&keystroke.unparse()) {
            Some(C::Grid) => Cmd::View(ViewMode::Grid),
            Some(C::Loupe) => Cmd::ReviewSelection,
            Some(C::Compare) => Cmd::View(ViewMode::Compare),
            _ if plain && keystroke.key == "s" => Cmd::View(ViewMode::Survey),
            _ => return false,
        };
        self.execute(cmd, window, cx);
        true
    }

    /// What the Import tab shows before any source is chosen: the inserted
    /// cards and other drives, then a folder on disk.
    pub(super) fn import_sources(&self, cx: &gpui::Context<Self>) -> AnyElement {
        let hover = self.hover_bg();
        let mut drives: Vec<_> = self.drives.iter().enumerate().collect();
        // Cards first: they are what Import is usually for.
        drives.sort_by_key(|(_, drive)| !drive.removable);
        let mut list = div()
            .w(px(420.))
            .max_w_full()
            .flex()
            .flex_col()
            .border_1()
            .border_color(self.border());
        for (n, drive) in &drives {
            let path = drive.path.clone();
            let detail = self.import_ui.drive_state(&drive.path).unwrap_or_else(|| {
                if drive.removable {
                    "Card".into()
                } else {
                    "Drive".into()
                }
            });
            list = list.child(
                div()
                    .id(("import-source", *n))
                    .h(px(ui::CONTROL_ROW_HEIGHT))
                    .px(px(space::MD))
                    .flex()
                    .items_center()
                    .gap(px(space::SM))
                    .border_b_1()
                    .border_color(self.border())
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(icon("drive", self.icon_muted()))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(drive.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(ui::font(ui::text::LABEL))
                            .text_color(self.muted())
                            .child(detail),
                    )
                    .tooltip(self.tip(
                        &format!("Scan {} for photos to import", drive.path.display()),
                        "",
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_import_source(path.clone(), cx);
                        cx.notify();
                    })),
            );
        }
        list = list.child(
            div()
                .id("import-source-folder")
                .h(px(ui::CONTROL_ROW_HEIGHT))
                .px(px(space::MD))
                .flex()
                .items_center()
                .gap(px(space::SM))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(icon("folder", self.icon_muted()))
                .child(copy::IMPORT_FROM_FOLDER)
                .tooltip(self.tip("Copy and verify photos from a folder on disk", "⌘I"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.execute(Cmd::ImportFolder, window, cx);
                })),
        );
        div()
            .id("import-sources")
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(space::MD))
            .p(px(ui::PANEL_INSET))
            .text_center()
            .child(
                div()
                    .text_size(ui::font(ui::text::DISPLAY))
                    .font_weight(FontWeight::MEDIUM)
                    .child("Import"),
            )
            .child(div().text_color(self.muted()).child(if drives.is_empty() {
                "Insert a card, or choose a folder to copy and verify into your library."
            } else {
                "Choose a card, drive or folder to copy and verify into your library."
            }))
            .when_some(self.import_ui.error.clone(), |s, error| {
                s.child(div().text_color(self.c("error", "#d46a6a")).child(error))
            })
            .child(list)
            .into_any_element()
    }
}
