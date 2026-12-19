//! Folder actions from the Folders sidebar and the breadcrumb's folder chip:
//! inline rename (double-click, F2 or the context menu), Show in Files, import and
//! Move Photos to Trash. A rename moves the folder on disk through the IO
//! actor (`shadowroom::folders`); photo IDs never change, so ratings, labels,
//! selection and decision undo carry over. The rename itself joins Undo/Redo.
//!
//! Folders also move outside Shadowroom. Whenever a catalog snapshot moves
//! every photo of a folder somewhere else, the open folder, expanded rows and
//! persisted previews follow it ([`Workspace::follow_moved_folders`]).
use super::*;
use shadowroom::folders::{rebase_str, validate_folder_name};

const MENU_WIDTH: f32 = 248.;
const MENU_ROW: f32 = 28.;
const MENU_HEADER: f32 = 30.;
const MENU_PADDING: f32 = 5.;
const MENU_SEPARATOR: f32 = 2. * space::XS + 1.;
/// The rename field never gets narrower than this, even on a short chip.
const FIELD_MIN_WIDTH: f32 = 220.;

/// Where a rename was started, which is where its field is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Origin {
    Sidebar,
    Breadcrumb,
}

pub(super) struct RenameEdit {
    pub folder: PathBuf,
    pub origin: Origin,
    pub text: String,
    pub edit: text_input::Edit,
    pub error: Option<String>,
    /// Sent to the IO actor; the field waits for its answer.
    pub submitted: bool,
}

pub(super) struct FolderMenu {
    folder: PathBuf,
    origin: Origin,
    position: Point<Pixels>,
    selected: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Rename,
    Reveal,
    Import,
    ScanDuplicates,
    Trash,
}

impl MenuAction {
    const ALL: [Self; 5] = [
        Self::Rename,
        Self::Reveal,
        Self::Import,
        Self::ScanDuplicates,
        Self::Trash,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::Rename => "Rename…",
            Self::Reveal => reveal_label(),
            Self::Import => "Import from This Folder…",
            Self::ScanDuplicates => copy::SCAN_DUPLICATES,
            Self::Trash => "Move Photos to Trash…",
        }
    }
    fn icon(self) -> &'static str {
        match self {
            Self::Rename => "files",
            Self::Reveal => "folder-opened",
            Self::Import => "import",
            Self::ScanDuplicates => "duplicates",
            Self::Trash => "trash",
        }
    }
    fn keys(self) -> &'static str {
        match self {
            Self::Rename => "F2",
            _ => "",
        }
    }
}

/// One completed rename, as Undo/Redo replays it. `depth` is the decision
/// history's undo length when it happened, which orders it among decisions.
#[derive(Clone, Debug)]
struct Step {
    before: PathBuf,
    after: PathBuf,
    depth: usize,
}

enum Pending {
    Rename,
    Undo(Step),
    Redo(Step),
}

/// Painted bounds by where they were drawn and the folder they show.
type Anchors = Rc<RefCell<HashMap<(Origin, PathBuf), Bounds<Pixels>>>>;

#[derive(Default)]
pub(super) struct FolderActions {
    pub rename: Option<RenameEdit>,
    pub menu: Option<FolderMenu>,
    /// Painted bounds of folder rows and the breadcrumb chip, for placing
    /// the rename field and keyboard-opened menus over them.
    anchors: Anchors,
    next_request: u64,
    pending: HashMap<u64, Pending>,
    undo: Vec<Step>,
    redo: Vec<Step>,
}

impl FolderActions {
    pub(super) fn rename_pending(&self) -> bool {
        !self.pending.is_empty()
    }
}

/// The local folder a library scope names, if it is one.
pub(super) fn local_folder(scope: &str) -> Option<PathBuf> {
    let path = scope.strip_prefix(FOLDER_TREE_SCOPE).unwrap_or(scope);
    (!path.starts_with("remote-root:") && Path::new(path).is_absolute()).then(|| path.into())
}

fn folder_name(folder: &Path) -> String {
    folder.file_name().map_or_else(
        || folder.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The folder each side of a move renamed: `old` and `new` with their shared
/// trailing components removed (`/p/a/x` → `/p/b/x` gives `/p/a` → `/p/b`).
fn moved_prefix(old: &Path, new: &Path) -> Option<(PathBuf, PathBuf)> {
    let old_parts: Vec<_> = old.components().collect();
    let new_parts: Vec<_> = new.components().collect();
    let shared = old_parts
        .iter()
        .rev()
        .zip(new_parts.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old: PathBuf = old_parts[..old_parts.len() - shared].iter().collect();
    let new: PathBuf = new_parts[..new_parts.len() - shared].iter().collect();
    (old != new && old.parent().is_some() && new.parent().is_some()).then_some((old, new))
}

/// `scope` with its local folder moved from `old` to `new`, keeping its kind.
fn rebase_scope(scope: &str, old: &Path, new: &Path) -> Option<String> {
    let (prefix, path) = match scope.strip_prefix(FOLDER_TREE_SCOPE) {
        Some(path) => (FOLDER_TREE_SCOPE, path),
        None => ("", scope),
    };
    local_folder(path)?;
    rebase_str(path, old, new).map(|moved| format!("{prefix}{moved}"))
}

impl Workspace {
    fn folder_photo_count(&self, folder: &Path) -> usize {
        self.photos
            .iter()
            .filter(|p| !p.is_remote() && !p.trashed && Path::new(&p.folder).starts_with(folder))
            .count()
    }

    /// Records a folder row's or the breadcrumb chip's painted bounds.
    pub(super) fn folder_anchor<E: ParentElement + Styled>(
        &self,
        element: E,
        origin: Origin,
        folder: &Path,
    ) -> E {
        let anchors = self.folder_actions.anchors.clone();
        let key = (origin, folder.to_path_buf());
        let editing = self
            .folder_actions
            .rename
            .as_ref()
            .is_some_and(|edit| edit.origin == origin && edit.folder == folder);
        element.relative().child(
            canvas(
                move |bounds, window, _| {
                    let old = anchors.borrow_mut().insert(key, bounds);
                    // The field is laid out from the previous frame's bounds.
                    if editing && old != Some(bounds) {
                        window.refresh();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
    }

    /// A local folder row's pointer actions: right-click opens the folder
    /// menu, double-click renames.
    pub(super) fn folder_row_actions(
        &self,
        row: Stateful<Div>,
        folder: &str,
        cx: &gpui::Context<Self>,
    ) -> Stateful<Div> {
        let Some(path) = local_folder(folder) else {
            return row;
        };
        let menu_path = path.clone();
        let row = self.folder_anchor(row, Origin::Sidebar, &path);
        row.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.open_folder_menu(menu_path.clone(), Origin::Sidebar, event.position, cx);
            }),
        )
    }

    /// The breadcrumb's folder chip: the same menu and double-click rename,
    /// and the folder's full name and location on hover.
    pub(super) fn scope_chip_actions(
        &self,
        chip: Stateful<Div>,
        cx: &gpui::Context<Self>,
    ) -> Stateful<Div> {
        let Some(path) = self.scope.as_deref().and_then(local_folder) else {
            return chip;
        };
        let tip = format!(
            "{}\n{} · double-click or F2 to rename",
            folder_name(&path),
            path.display()
        );
        let (menu_path, rename_path) = (path.clone(), path.clone());
        self.folder_anchor(chip, Origin::Breadcrumb, &path)
            .tooltip(self.tip(&tip, ""))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_folder_menu(
                        menu_path.clone(),
                        Origin::Breadcrumb,
                        event.position,
                        cx,
                    );
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    this.begin_folder_rename(rename_path.clone(), Origin::Breadcrumb, cx);
                }
            }))
    }

    /// The second click of a folder row's double-click.
    pub(super) fn folder_row_double_click(&mut self, scope: &str, cx: &mut gpui::Context<Self>) {
        if let Some(folder) = local_folder(scope) {
            self.begin_folder_rename(folder, Origin::Sidebar, cx);
        }
    }

    pub(super) fn begin_folder_rename(
        &mut self,
        folder: PathBuf,
        origin: Origin,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.other_overlay_open() || self.quit.closing() || self.recovery_pending {
            return;
        }
        self.folder_actions.menu = None;
        self.image_context = None;
        if origin == Origin::Sidebar {
            // Bring the row into view so the field has somewhere to sit.
            let scope = folder.to_string_lossy().into_owned();
            self.reveal_folder_ancestors(&scope);
            if let Some(row) = self.source_rows().iter().position(
                |row| matches!(row, folder_tree::SourceRow::Folder(node, _) if node.scope == scope),
            ) {
                self.source_scroll
                    .scroll_to_item(row, ScrollStrategy::Center);
            }
        }
        let text = folder_name(&folder);
        let mut edit = text_input::Edit::default();
        edit.select_all(&text);
        self.folder_actions.rename = Some(RenameEdit {
            folder,
            origin,
            text,
            edit,
            error: None,
            submitted: false,
        });
        cx.notify();
    }

    fn open_folder_menu(
        &mut self,
        folder: PathBuf,
        origin: Origin,
        position: Point<Pixels>,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.other_overlay_open() || self.quit.closing() || self.recovery_pending {
            return;
        }
        self.image_context = None;
        self.rating_filter_open = false;
        self.folder_actions.rename = None;
        self.folder_actions.menu = Some(FolderMenu {
            folder,
            origin,
            position,
            selected: 0,
        });
        cx.notify();
    }

    /// The local folder the keyboard is on: the library cursor's folder row
    /// while the library has focus, else the folder the view is scoped to.
    fn keyboard_folder(&self) -> Option<(PathBuf, Origin)> {
        if self.focused_pane() == panes::Pane::Library {
            return match self.library_target(self.library_cursor) {
                Some((
                    _,
                    panes::LibraryTarget::Source {
                        action: panes::SourceAction::Browse(scope),
                        ..
                    },
                    _,
                )) => local_folder(&scope).map(|folder| (folder, Origin::Sidebar)),
                _ => None,
            };
        }
        self.scope
            .as_deref()
            .and_then(local_folder)
            .map(|folder| (folder, Origin::Breadcrumb))
    }

    /// Keys for the rename field and the folder menu, which own the keyboard
    /// while open, and F2 / Shift+F10 on a folder. Routed after the quit chord.
    pub(super) fn folder_action_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let m = keystroke.modifiers;
        if let Some(rename) = &mut self.folder_actions.rename {
            match key {
                "escape" => self.folder_actions.rename = None,
                "enter" => self.submit_folder_rename(),
                "tab" | "up" | "down" => {}
                _ if !rename.submitted && rename.edit.key(&mut rename.text, event, cx) => {
                    rename.error = validate_folder_name(&rename.text).err();
                }
                _ => {}
            }
            cx.notify();
            return true;
        }
        if let Some(menu) = &mut self.folder_actions.menu {
            let last = MenuAction::ALL.len() - 1;
            match key {
                "escape" | "menu" => self.folder_actions.menu = None,
                "f10" if m.shift => self.folder_actions.menu = None,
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
                    let action = MenuAction::ALL[menu.selected.min(last)];
                    self.run_folder_action(action, window, cx);
                }
                "f2" => self.run_folder_action(MenuAction::Rename, window, cx),
                _ => {}
            }
            cx.notify();
            return true;
        }
        let plain = !m.control && !m.platform && !m.alt;
        if self.other_overlay_open() || !plain {
            return false;
        }
        let menu_key = (key == "f10" && m.shift) || key == "menu";
        if key == "f2" && !m.shift {
            match self.keyboard_folder() {
                Some((folder, origin)) => self.begin_folder_rename(folder, origin, cx),
                None => self.announce("Open a folder on this computer to rename it", Tone::Info),
            }
            cx.notify();
            return true;
        }
        if menu_key
            && self.focused_pane() == panes::Pane::Library
            && let Some((folder, origin)) = self.keyboard_folder()
        {
            let at = self
                .folder_actions
                .anchors
                .borrow()
                .get(&(origin, folder.clone()))
                .map_or(
                    point(px(self.docks.library / 2.), px(ui::TITLE_HEIGHT)),
                    |b| point(b.left() + px(space::XL), b.bottom()),
                );
            self.open_folder_menu(folder, origin, at, cx);
            return true;
        }
        false
    }

    fn run_folder_action(
        &mut self,
        action: MenuAction,
        _window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(menu) = self.folder_actions.menu.take() else {
            return;
        };
        match action {
            MenuAction::Rename => self.begin_folder_rename(menu.folder, menu.origin, cx),
            MenuAction::Reveal => cx.reveal_path(&menu.folder),
            MenuAction::Import => self.scan_for_import(menu.folder, ImportSource::Folder),
            MenuAction::ScanDuplicates => {
                let scope = format!("{FOLDER_TREE_SCOPE}{}", menu.folder.to_string_lossy());
                self.scan_duplicates_in_view(Some(scope), cx);
            }
            MenuAction::Trash => self.trash_folder_photos(&menu.folder, cx),
        }
        cx.notify();
    }

    /// Opens the folder and asks to move all of its photos (and their
    /// sidecars) to the Trash, through the usual confirmation. Directories
    /// themselves are never removed.
    fn trash_folder_photos(&mut self, folder: &Path, cx: &mut gpui::Context<Self>) {
        let scope = format!("{FOLDER_TREE_SCOPE}{}", folder.to_string_lossy());
        self.open_catalog_folder(scope, cx);
        self.multi = self
            .photos
            .iter()
            .filter(|p| !p.is_remote() && !p.trashed && Path::new(&p.folder).starts_with(folder))
            .map(|p| p.id)
            .collect();
        if self.multi.is_empty() {
            self.announce(
                format!("“{}” has no photos to move", folder_name(folder)),
                Tone::Info,
            );
            return;
        }
        self.request_deletion(false, cx);
    }

    fn submit_folder_rename(&mut self) {
        let Some(rename) = &mut self.folder_actions.rename else {
            return;
        };
        if rename.submitted {
            return;
        }
        let name = match validate_folder_name(&rename.text) {
            Ok(name) => name,
            Err(error) => {
                rename.error = Some(error);
                return;
            }
        };
        if name == folder_name(&rename.folder) {
            self.folder_actions.rename = None;
            return;
        }
        // Fast feedback for the common collision; the actor checks again
        // atomically when it renames.
        if let Some(parent) = rename.folder.parent() {
            let target = parent.join(&name);
            let same = name.to_lowercase() == folder_name(&rename.folder).to_lowercase();
            if !same && std::fs::symlink_metadata(&target).is_ok() {
                rename.error = Some(format!("“{name}” already exists in this folder"));
                return;
            }
        }
        let from = rename.folder.clone();
        rename.submitted = true;
        rename.error = None;
        if !self.send_folder_rename(from, name, Pending::Rename) {
            self.folder_actions.rename = None;
        }
    }

    fn send_folder_rename(&mut self, from: PathBuf, name: String, pending: Pending) -> bool {
        self.folder_actions.next_request += 1;
        let request = self.folder_actions.next_request;
        if self.enqueue(IoCommand::RenameFolder {
            request,
            from,
            name,
        }) {
            self.folder_actions.pending.insert(request, pending);
            true
        } else {
            false
        }
    }

    /// Ctrl/Cmd+Z undoes the latest folder rename when no decision was made
    /// after it.
    pub(super) fn folder_undo_ready(&self) -> bool {
        self.folder_actions
            .undo
            .last()
            .is_some_and(|step| step.depth >= self.history.undo_len())
    }

    pub(super) fn folder_redo_ready(&self) -> bool {
        self.history.redo_len() == 0
            && self
                .folder_actions
                .redo
                .last()
                .is_some_and(|step| step.depth == self.history.undo_len())
    }

    pub(super) fn undo_folder_rename(&mut self) {
        let Some(step) = self.folder_actions.undo.pop() else {
            return;
        };
        let name = folder_name(&step.before);
        if !self.send_folder_rename(step.after.clone(), name, Pending::Undo(step.clone())) {
            self.folder_actions.undo.push(step);
        }
    }

    pub(super) fn redo_folder_rename(&mut self) {
        let Some(step) = self.folder_actions.redo.pop() else {
            return;
        };
        let name = folder_name(&step.after);
        if !self.send_folder_rename(step.before.clone(), name, Pending::Redo(step.clone())) {
            self.folder_actions.redo.push(step);
        }
    }

    /// The IO actor's answer to a rename, undo or redo.
    pub(super) fn folder_renamed(
        &mut self,
        request: u64,
        result: std::result::Result<shadowroom::folders::FolderRename, String>,
    ) {
        let pending = self.folder_actions.pending.remove(&request);
        let field = self
            .folder_actions
            .rename
            .as_ref()
            .is_some_and(|edit| edit.submitted)
            && matches!(pending, Some(Pending::Rename));
        let renamed = match result {
            Ok(renamed) => renamed,
            Err(error) => {
                match pending {
                    Some(Pending::Undo(step)) => self.folder_actions.undo.push(step),
                    Some(Pending::Redo(step)) => self.folder_actions.redo.push(step),
                    _ => {}
                }
                if field && let Some(edit) = &mut self.folder_actions.rename {
                    // Keep the typed name so it can be corrected.
                    edit.submitted = false;
                    edit.error = Some(error);
                } else {
                    self.error = Some(format!("Couldn’t rename the folder: {error}").into());
                }
                return;
            }
        };
        if field {
            self.folder_actions.rename = None;
        }
        if renamed.from == renamed.to {
            return;
        }
        if pending.is_some() && renamed.photos > 0 {
            self.update_import_paths(|paths| {
                if paths
                    .values()
                    .any(|source| source.primary.0.starts_with(&renamed.from))
                {
                    for source in Arc::make_mut(paths).values_mut() {
                        for (path, _, _) in
                            std::iter::once(&mut source.primary).chain(&mut source.companion)
                        {
                            if let Some(moved) =
                                shadowroom::folders::rebase(path, &renamed.from, &renamed.to)
                            {
                                *path = moved;
                            }
                        }
                    }
                }
            });
        }
        // Import destinations inside the folder follow it.
        let mut settings_moved = false;
        for root in std::iter::once(&mut self.settings.ingest_library_root)
            .chain(self.settings.ingest_backup_roots.iter_mut())
        {
            if let Some(moved) = shadowroom::folders::rebase(root, &renamed.from, &renamed.to) {
                *root = moved;
                settings_moved = true;
            }
        }
        if settings_moved {
            self.save_settings();
        }
        let (old, new) = (folder_name(&renamed.from), folder_name(&renamed.to));
        let depth = self.history.undo_len();
        let step = Step {
            before: renamed.from.clone(),
            after: renamed.to.clone(),
            depth,
        };
        match pending {
            Some(Pending::Undo(step)) => {
                self.folder_actions.redo.push(Step { depth, ..step });
                self.announce_action(
                    format!("Undone · folder name back to “{new}”"),
                    Tone::Info,
                    "Redo",
                    Cmd::Redo,
                    "⌘⇧Z",
                );
            }
            Some(Pending::Redo(step)) => {
                self.folder_actions.undo.push(Step { depth, ..step });
                self.announce_action(
                    format!("Redone · renamed “{old}” to “{new}”"),
                    Tone::Info,
                    "Undo",
                    Cmd::Undo,
                    "⌘Z",
                );
            }
            _ => {
                // A new action, like a decision, ends what Redo could replay.
                self.history.clear_redo();
                self.folder_actions.redo.clear();
                self.folder_actions.undo.push(step);
                self.announce_action(
                    format!(
                        "Renamed “{old}” to “{new}” · {}",
                        plural(renamed.photos, "photo", "photos")
                    ),
                    Tone::Success,
                    "Undo",
                    Cmd::Undo,
                    "⌘Z",
                );
            }
        }
    }

    /// Local photos whose path a snapshot changes, before and after.
    pub(super) fn moved_photos(
        &self,
        delta: &shadowroom::snapshot::PhotoDelta,
    ) -> Vec<(Photo, Photo)> {
        delta
            .upserts
            .iter()
            .filter_map(|after| {
                let before = &self.photos[*self.photo_index.get(&after.id)?];
                (!before.is_remote() && !after.is_remote() && before.path != after.path)
                    .then(|| (before.clone(), after.clone()))
            })
            .collect()
    }

    /// After a snapshot moved photos (a rename here or in a file manager):
    /// when a folder lost all of its photos to one new place, the open view,
    /// expanded rows, the rename field and persisted previews follow it.
    /// Runs on the applied photos, before the view rebuilds.
    pub(super) fn follow_moved_folders(&mut self, moves: Vec<(Photo, Photo)>) {
        if moves.is_empty() {
            return;
        }
        let mut renamed: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (before, after) in &moves {
            if let Some(pair) = moved_prefix(Path::new(&before.folder), Path::new(&after.folder))
                && !renamed.contains(&pair)
            {
                renamed.push(pair);
            }
        }
        self.media.relocate_disk_cache(moves);
        for (old, new) in renamed {
            // Part of a folder moved: it still exists, so nothing follows.
            if self.folder_photo_count(&old) > 0 {
                continue;
            }
            for scope in [&mut self.scope, &mut self.review_folder] {
                if let Some(moved) = scope.as_deref().and_then(|s| rebase_scope(s, &old, &new)) {
                    *scope = Some(moved);
                }
            }
            self.folder_toggles = std::mem::take(&mut self.folder_toggles)
                .into_iter()
                .map(|toggle| rebase_scope(&toggle, &old, &new).unwrap_or(toggle))
                .collect();
            if let Some(edit) = &mut self.folder_actions.rename
                && let Some(moved) = shadowroom::folders::rebase(&edit.folder, &old, &new)
            {
                edit.folder = moved;
            }
            if let Some(menu) = &mut self.folder_actions.menu
                && let Some(moved) = shadowroom::folders::rebase(&menu.folder, &old, &new)
            {
                menu.folder = moved;
            }
        }
    }

    fn folder_menu_bounds(&self) -> (f32, f32, f32, f32) {
        let rows = MenuAction::ALL.len() as f32 * MENU_ROW + MENU_SEPARATOR;
        let height = MENU_HEADER + MENU_PADDING * 2. + rows;
        let width = (MENU_WIDTH * ui::text_scale()).round();
        let position = self.folder_actions.menu.as_ref().map(|menu| menu.position);
        let x = position.map_or(0., |p| f32::from(p.x));
        let y = position.map_or(0., |p| f32::from(p.y));
        (
            x.clamp(0., (self.workspace_size.0 - width - 2.).max(0.)),
            y.clamp(0., (self.workspace_size.1 - height - 2.).max(0.)),
            width,
            height,
        )
    }

    /// Automation state: the open folder menu and rename field.
    pub(super) fn folder_actions_state(&self) -> Value {
        json!({
            "menu": self.folder_actions.menu.as_ref().map(|menu| json!({
                "folder": menu.folder,
                "selected": menu.selected,
                "actions": MenuAction::ALL.iter().map(|a| a.label()).collect::<Vec<_>>(),
            })),
            "rename": self.folder_actions.rename.as_ref().map(|edit| json!({
                "folder": edit.folder,
                "text": edit.text,
                "error": edit.error,
                "submitted": edit.submitted,
            })),
        })
    }

    /// The folder menu or the rename field, above everything but dialogs.
    /// A click outside closes the menu, or commits the rename.
    pub(super) fn folder_actions_layer(&self, cx: &mut gpui::Context<Self>) -> Option<AnyElement> {
        let content = if self.folder_actions.menu.is_some() {
            self.folder_menu_view(cx)
        } else {
            self.folder_rename_view()?
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.dismiss_folder_actions();
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.dismiss_folder_actions();
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(content)
                .into_any_element(),
        )
    }

    fn dismiss_folder_actions(&mut self) {
        if self.folder_actions.menu.take().is_some() {
            return;
        }
        if let Some(edit) = &self.folder_actions.rename
            && !edit.submitted
        {
            if validate_folder_name(&edit.text).is_ok() {
                self.submit_folder_rename();
            } else {
                self.folder_actions.rename = None;
            }
        }
    }

    fn folder_rename_view(&self) -> Option<AnyElement> {
        let edit = self.folder_actions.rename.as_ref()?;
        let bounds = *self
            .folder_actions
            .anchors
            .borrow()
            .get(&(edit.origin, edit.folder.clone()))?;
        let error_color = self.c("error", "#d46a6a");
        let width = f32::from(bounds.size.width).max(ui::scaled(FIELD_MIN_WIDTH));
        let left = f32::from(bounds.left()).min((self.workspace_size.0 - width - 2.).max(0.));
        let height = f32::from(bounds.size.height).max(ui::scaled(ui::FIELD_HEIGHT));
        let top = f32::from(bounds.top()) - (height - f32::from(bounds.size.height)) / 2.;
        let message = if edit.submitted {
            Some(("Renaming…".to_string(), self.muted()))
        } else if let Some(error) = &edit.error {
            Some((error.clone(), error_color))
        } else {
            let bytes = edit.text.trim().len();
            Some((
                if bytes > 200 {
                    format!(
                        "{bytes} of {} bytes · Enter renames · Esc cancels",
                        shadowroom::folders::MAX_NAME_BYTES
                    )
                } else {
                    "Enter renames the folder on disk · Esc cancels".into()
                },
                self.muted(),
            ))
        };
        let field = div()
            .id("folder-rename-field")
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(width))
            .h(px(height))
            .px(px(ui::FIELD_INSET))
            .flex()
            .items_center()
            .border_1()
            .border_color(if edit.error.is_some() {
                error_color
            } else {
                self.accent()
            })
            .bg(self.bg())
            .overflow_hidden()
            // Clicks in the field keep it open.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.input_field(&edit.edit, &edit.text, "Folder name", true, !edit.submitted));
        let note = message.map(|(text, color)| {
            self.menu_surface()
                .absolute()
                .left(px(left))
                .top(px(top + height + 2.))
                .max_w(px(width.max(ui::scaled(300.))))
                .px(px(space::SM))
                .py(px(space::XS))
                .text_size(ui::font(ui::text::LABEL))
                .text_color(color)
                .child(text)
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .child(field)
                .children(note)
                .into_any_element(),
        )
    }

    fn folder_menu_view(&self, cx: &mut gpui::Context<Self>) -> AnyElement {
        let menu = self.folder_actions.menu.as_ref().expect("open folder menu");
        let (x, y, width, _) = self.folder_menu_bounds();
        let count = self.folder_photo_count(&menu.folder);
        let mut contents = self
            .menu_surface()
            .id("folder-context-menu")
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
                    .gap(px(space::SM))
                    .text_color(self.muted())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(folder_name(&menu.folder)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(ui::font(ui::text::LABEL))
                            .child(copy::count(count)),
                    ),
            );
        for (index, action) in MenuAction::ALL.into_iter().enumerate() {
            if action == MenuAction::Trash {
                contents = contents.child(
                    div()
                        .flex_shrink_0()
                        .my(px(space::XS))
                        .h(px(ui::HAIRLINE))
                        .bg(self.c("border.variant", "#333333")),
                );
            }
            let selected = menu.selected == index;
            contents = contents.child(
                div()
                    .id(("folder-action", index))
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
                        if *hovered && let Some(menu) = this.folder_actions.menu.as_mut() {
                            menu.selected = index;
                            cx.notify();
                        }
                    }))
                    .child(icon(action.icon(), self.icon_muted()).size(px(14.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(action.label()),
                    )
                    .child(self.keycaps(action.keys()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_folder_action(action, window, cx);
                    })),
            );
        }
        contents.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{local_folder, moved_prefix, rebase_scope};
    use std::path::{Path, PathBuf};

    #[test]
    fn moves_name_the_renamed_folder_and_scopes_follow_it() {
        let pair = |a: &str, b: &str| moved_prefix(Path::new(a), Path::new(b));
        assert_eq!(
            pair("/p/2026-11-27/raw", "/p/2026-11-27_Thanksgiving/raw"),
            Some(("/p/2026-11-27".into(), "/p/2026-11-27_Thanksgiving".into()))
        );
        assert_eq!(
            pair("/p/a/a", "/p/a/b"),
            Some(("/p/a/a".into(), "/p/a/b".into()))
        );
        assert_eq!(pair("/p/a", "/p/a"), None);
        let (old, new) = (Path::new("/p/2026"), Path::new("/p/2026 trip"));
        assert_eq!(
            rebase_scope("folder-tree:/p/2026/raw", old, new).as_deref(),
            Some("folder-tree:/p/2026 trip/raw")
        );
        assert_eq!(
            rebase_scope("/p/2026", old, new).as_deref(),
            Some("/p/2026 trip")
        );
        assert_eq!(rebase_scope("folder-tree:/p/20261", old, new), None);
        assert_eq!(rebase_scope("remote-root:abc/p/2026", old, new), None);
        assert_eq!(
            local_folder("folder-tree:/home/me/x"),
            Some(PathBuf::from("/home/me/x"))
        );
        assert_eq!(local_folder("folder-tree:remote-root:abc/x"), None);
    }
}
