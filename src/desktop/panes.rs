//! F6 / Shift+F6 move keyboard focus between the workspace panes (library,
//! photo area, inspector), as GTK, GNOME and macOS apps do. The focused pane
//! carries the focus ring while the keyboard leads; the pointer hands focus
//! back to the photo area.
//!
//! In the library, Up/Down/Home/End move a cursor over the collections, smart
//! filters, labels and folders, and Return or Space opens the row. In the
//! inspector, Left/Right switch between Culling and Info. Escape returns to the
//! photo area. Decision keys keep working from any pane. `Workspace::key`
//! routes here only after the quit chord, so Ctrl+Q still quits first.
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Pane {
    #[default]
    Canvas,
    Library,
    Inspector,
}
impl Pane {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Canvas => "canvas",
            Self::Library => "library",
            Self::Inspector => "inspector",
        }
    }
}

/// What Return does on a library row.
#[derive(Clone)]
pub(super) enum LibraryTarget {
    Command(Cmd),
    Source {
        action: SourceAction,
        disclosure: Option<(String, bool)>,
    },
}

#[derive(Clone)]
pub(super) enum SourceAction {
    Browse(String),
    Host(String),
}

impl Workspace {
    /// The pane that holds keyboard focus; a hidden dock gives it back.
    pub(super) fn focused_pane(&self) -> Pane {
        match self.pane {
            Pane::Library if self.docks.library <= 0. => Pane::Canvas,
            Pane::Inspector if self.docks.inspector <= 0. => Pane::Canvas,
            pane => pane,
        }
    }

    /// F6 (forward) / Shift+F6 (back) over the visible panes, in screen order.
    pub(super) fn cycle_pane(&mut self, back: bool, cx: &mut Context<Self>) {
        let mut order = Vec::with_capacity(3);
        if self.docks.library > 0. {
            order.push(Pane::Library);
        }
        order.push(Pane::Canvas);
        if self.docks.inspector > 0. {
            order.push(Pane::Inspector);
        }
        let current = order
            .iter()
            .position(|&pane| pane == self.focused_pane())
            .unwrap_or(0);
        // The first F6 shows the ring where focus already is: the photo area.
        let next = if !self.pane_ring {
            current
        } else if back {
            (current + order.len() - 1) % order.len()
        } else {
            (current + 1) % order.len()
        };
        self.pane = order[next];
        self.pane_ring = true;
        self.focus_visible = true;
        if self.pane == Pane::Library {
            let rows = self.source_projection();
            let source = self.scope.as_ref().and_then(|_| {
                rows.active_target(&self.folder_tree, &self.remote_hosts, |scope| {
                    self.folder_is_active(scope)
                })
            });
            self.library_cursor = source
                .or_else(|| {
                    self.collection_targets()
                        .iter()
                        .position(|(_, _, active)| *active)
                        .map(|index| rows.target_count() + index)
                })
                .unwrap_or(0);
            self.reveal_source_cursor();
        }
        self.announce(
            match self.pane {
                Pane::Library => "Library focused · ↑↓ move, ←→ collapse or expand, Return opens",
                Pane::Canvas => "Photos focused",
                Pane::Inspector => "Inspector focused · ←→ switch Culling / Info, Esc to return",
            },
            Tone::Info,
        );
        cx.notify();
    }

    /// The pointer took over: the photo area owns keys again, ring hidden.
    pub(super) fn release_pane_focus(&mut self) -> bool {
        let changed = self.pane != Pane::Canvas || self.pane_ring;
        self.pane = Pane::Canvas;
        self.pane_ring = false;
        changed
    }

    /// Keys owned by the focused library or inspector pane. Returns false for
    /// keys the views beneath should still handle (decisions, chords).
    pub(super) fn pane_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = event.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return false;
        }
        let key = event.keystroke.key.as_str();
        match self.focused_pane() {
            Pane::Canvas => false,
            Pane::Library => {
                match key {
                    "up" => self.library_cursor = self.library_cursor.saturating_sub(1),
                    "home" | "pageup" => self.library_cursor = 0,
                    "down" | "end" | "pagedown" => {
                        let next = if key == "down" {
                            self.library_cursor.saturating_add(1)
                        } else {
                            usize::MAX
                        };
                        let sources = self.source_projection().target_count();
                        self.library_cursor = if next < sources {
                            next
                        } else {
                            next.min((sources + self.collection_targets().len()).saturating_sub(1))
                        };
                    }
                    "left" | "right" => {
                        if let Some((
                            _,
                            LibraryTarget::Source {
                                disclosure: Some((scope, open)),
                                ..
                            },
                            _,
                        )) = self.library_target(self.library_cursor)
                            && (open != (key == "right"))
                        {
                            self.toggle_folder(&scope);
                        }
                    }
                    "enter" | "space" => {
                        if let Some((_, target, _)) = self.library_target(self.library_cursor) {
                            match target {
                                LibraryTarget::Command(cmd) => self.execute(cmd, window, cx),
                                LibraryTarget::Source { action, .. } => match action {
                                    SourceAction::Browse(scope) => {
                                        self.open_catalog_folder(scope, cx)
                                    }
                                    SourceAction::Host(host) => {
                                        self.open_network_host(&host, window, cx)
                                    }
                                },
                            }
                        }
                    }
                    "escape" => {
                        self.pane = Pane::Canvas;
                    }
                    _ => return false,
                }
                if matches!(key, "up" | "down" | "home" | "end" | "pageup" | "pagedown") {
                    self.reveal_source_cursor();
                }
                self.pane_ring = true;
                cx.notify();
                true
            }
            Pane::Inspector => {
                match key {
                    "left" => self.execute(Cmd::InspectorTab(false), window, cx),
                    "right" => self.execute(Cmd::InspectorTab(true), window, cx),
                    "escape" => self.pane = Pane::Canvas,
                    _ => return false,
                }
                self.pane_ring = true;
                cx.notify();
                true
            }
        }
    }

    /// Resolve just the cursor's row from the same projection that draws the
    /// sidebar. Collection rows follow all the visible source targets.
    pub(super) fn library_target(&self, cursor: usize) -> Option<(ElementId, LibraryTarget, bool)> {
        let rows = self.source_projection();
        if let Some(row) = rows.target_row(cursor) {
            let source = rows
                .range(&self.folder_tree, &self.remote_hosts, row..row + 1)
                .next()?;
            self.folder_target(&source)
        } else {
            self.collection_targets()
                .into_iter()
                .nth(cursor - rows.target_count())
        }
    }

    fn collection_targets(&self) -> Vec<(ElementId, LibraryTarget, bool)> {
        let counts = self.scope_counts.as_ref().unwrap_or(&self.counts);
        let mut targets = Vec::new();
        for (n, filter) in [
            Filter::All,
            Filter::Picks,
            Filter::Unrated,
            Filter::Rejects,
            Filter::Trash,
        ]
        .into_iter()
        .enumerate()
        {
            let cmd = if filter == Filter::All {
                Cmd::AllPhotos
            } else {
                Cmd::Filter(filter)
            };
            let active = !self.duplicates_only && self.filter == filter;
            targets.push((
                ElementId::from(("collection", n)),
                LibraryTarget::Command(cmd),
                active,
            ));
        }
        targets.push((
            "collection-duplicates".into(),
            LibraryTarget::Command(Cmd::ShowDuplicates),
            self.duplicates_only,
        ));
        targets.push((
            "smart-rated".into(),
            LibraryTarget::Command(Cmd::RatedAtLeast(3)),
            false,
        ));
        if !self.groups.is_empty() {
            targets.push((
                "smart-bursts".into(),
                LibraryTarget::Command(Cmd::BurstsOnly),
                self.bursts_only,
            ));
        }
        if !self.photos.is_empty() {
            targets.push((
                "smart-cameras".into(),
                LibraryTarget::Command(Cmd::ToggleCameras),
                false,
            ));
            if let Some(rows) = &self.camera_rows {
                for (index, (model, _)) in rows.iter().enumerate() {
                    targets.push((
                        ("smart-camera", index).into(),
                        LibraryTarget::Command(self.camera_choice(model)),
                        self.camera_filter.as_ref() == Some(model),
                    ));
                }
            }
        }
        for (n, label) in [
            ColorLabel::Red,
            ColorLabel::Yellow,
            ColorLabel::Green,
            ColorLabel::Blue,
            ColorLabel::Purple,
        ]
        .into_iter()
        .enumerate()
        {
            if counts.labels[label_index(label)] == 0 && self.label_filter != Some(label) {
                continue;
            }
            targets.push((
                ElementId::from(("smart-label", n)),
                LibraryTarget::Command(Cmd::LabelFilter(label)),
                false,
            ));
        }
        targets
    }

    fn folder_target(
        &self,
        row: &folder_tree::SourceRow<'_>,
    ) -> Option<(ElementId, LibraryTarget, bool)> {
        use folder_tree::SourceRow;
        let (key, action, disclosure, active) = match row {
            SourceRow::Network | SourceRow::Folders => return None,
            SourceRow::OpenFolder => {
                return Some((
                    "sidebar-open-empty".into(),
                    LibraryTarget::Command(Cmd::OpenFolder),
                    false,
                ));
            }
            SourceRow::Host {
                id,
                host,
                key,
                open,
            } => (
                key.as_str(),
                SourceAction::Host(id.to_string()),
                (!host.roots.is_empty()).then(|| (key.clone(), *open)),
                false,
            ),
            SourceRow::Drive {
                scope, node, open, ..
            } => (
                scope.as_str(),
                SourceAction::Browse(scope.clone()),
                node.is_some_and(folder_tree::FolderNode::has_children)
                    .then(|| (scope.clone(), *open)),
                self.folder_is_active(scope),
            ),
            SourceRow::Folder(node, _) => (
                node.scope.as_str(),
                SourceAction::Browse(node.browse_scope()),
                node.has_children().then(|| {
                    (
                        node.scope.clone(),
                        self.folder_toggles.contains(&node.scope),
                    )
                }),
                self.folder_is_active(&node.scope),
            ),
        };
        Some((
            folder_row_id(key),
            LibraryTarget::Source { action, disclosure },
            active,
        ))
    }

    fn reveal_source_cursor(&self) {
        let rows = self.source_projection();
        if let Some(row) = rows.target_row(self.library_cursor) {
            self.source_scroll.scroll_to_item(row, ScrollStrategy::Top);
        } else {
            self.reveal_collection_row(self.library_cursor - rows.target_count());
        }
    }

    pub(super) fn reveal_collection_row(&self, index: usize) {
        // Include the Library and Smart filters headings and any source
        // buttons above the six collection rows.
        let buttons = if self.import_ui.open {
            1 + usize::from(!self.drives.is_empty())
        } else {
            0
        };
        self.library_scroll
            .scroll_to_item(buttons + 1 + index + usize::from(index >= 6));
    }

    /// The library row under the keyboard cursor, while the library has focus
    /// and the keyboard leads.
    pub(super) fn library_cursor_id(&self) -> Option<ElementId> {
        if !self.pane_ring || self.focused_pane() != Pane::Library {
            return None;
        }
        self.library_target(self.library_cursor).map(|(id, ..)| id)
    }

    /// A 2 px ring inside a library row under the keyboard cursor.
    pub(super) fn library_cursor_ring(&self) -> Div {
        div()
            .absolute()
            .inset_0()
            .border_2()
            .border_color(self.focus_ring())
    }

    /// The focused pane's ring, drawn over the workspace body (it takes no
    /// pointer input). Only while the keyboard leads.
    pub(super) fn pane_ring_view(&self) -> Option<AnyElement> {
        if !self.pane_ring || !self.focus_visible || self.top_overlay().is_some() {
            return None;
        }
        let ring = div()
            .absolute()
            .top_0()
            .bottom_0()
            .border_2()
            .border_color(self.focus_ring());
        Some(
            match self.focused_pane() {
                Pane::Library => ring.left_0().w(px(self.docks.library)),
                Pane::Inspector => ring.right_0().w(px(self.docks.inspector)),
                Pane::Canvas => ring
                    .left(px(self.docks.library))
                    .right(px(self.docks.inspector)),
            }
            .into_any_element(),
        )
    }
}
