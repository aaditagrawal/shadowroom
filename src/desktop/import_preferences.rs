//! Reusable import choices live in the Preferences draft. The sidebar keeps
//! per-shoot choices, including the job code and temporary destinations.
use super::*;
use shadowroom::ingest::{IngestGroup, IngestOptions, SequenceState, SourceFile, naming};
use std::path::Path;

pub(super) fn uses_daily_number(folder: &str, file: &str) -> bool {
    [folder, file]
        .into_iter()
        .any(|template| template.contains("{seq_day}") || template.contains("{seq_day:"))
}

fn daily_number_help(restart: bool) -> &'static str {
    if restart {
        "Each new import starts at 1 for each capture day. Photos and videos share a counter."
    } else {
        "Photos and videos share a counter across imports. Earlier imports still count after you delete the files."
    }
}

#[derive(Clone, Copy)]
pub(super) enum Destination {
    Library,
    Backup,
    Videos,
    ExportVideos,
}

impl Destination {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Library => "Choose photo library",
            Self::Backup => "Add verified backup folder",
            Self::Videos => "Choose folder for imported videos",
            Self::ExportVideos => "Choose folder for exported videos",
        }
    }

    fn initial(self, settings: &Settings) -> PathBuf {
        let base = &settings.ingest_library_root;
        let (folder, base) = match self {
            Self::Library => return base.clone(),
            Self::Backup => return settings.ingest_backup_roots.last().unwrap_or(base).clone(),
            Self::Videos => (&settings.ingest_video_folder, base.clone()),
            Self::ExportVideos => (
                &settings.export_video_folder,
                directories::UserDirs::new()
                    .and_then(|dirs| dirs.video_dir().map(Path::to_owned))
                    .unwrap_or_default(),
            ),
        };
        shadowroom::videos::resolve(folder, &base, shadowroom::videos::home().as_deref())
            .map_or_else(|_| base.clone(), |route| route.root(&base))
    }
}

#[derive(Clone)]
pub(super) enum Action {
    Choose(Destination),
    RemoveBackup(usize),
    RouteVideos(bool),
    ExportVideos(bool),
    IncludeVideos(bool),
    GroupByShootDay(bool),
    RestartDaySequence(bool),
    SkipExisting(bool),
    Preset(String, String),
    TogglePreset,
    SavePreset,
    Tokens,
    Insert(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Folder,
    File,
    Video,
    Preset,
}

impl Field {
    fn key(self) -> &'static str {
        match self {
            Self::Folder => "import-folder-0",
            Self::File => "import-file-0",
            Self::Video => "import-video-0",
            Self::Preset => "import-preset-0",
        }
    }
    fn value(self, draft: &preferences::Draft) -> &str {
        match self {
            Self::Folder => &draft.settings.ingest_folder_template,
            Self::File => &draft.settings.ingest_file_template,
            Self::Video => &draft.settings.ingest_video_folder,
            Self::Preset => &draft.import.preset_name,
        }
    }
}

/// Each field uses the same editor as Import. Keep its selection independent
/// of the job code, the folder chooser and the command palette.
pub(super) struct Editor {
    edit: text_input::Edit,
    active: Option<Field>,
    target: Field,
    tokens: bool,
    naming: bool,
    preset_name: String,
    separate: bool,
    previous_video: String,
}

impl Editor {
    pub(super) fn new(settings: &Settings) -> Self {
        Self {
            edit: Default::default(),
            active: None,
            target: Field::File,
            tokens: false,
            naming: false,
            preset_name: String::new(),
            separate: !settings.ingest_video_folder.trim().is_empty(),
            previous_video: "Videos/".into(),
        }
    }
    pub(super) fn focused_edit(&mut self) -> Option<&mut text_input::Edit> {
        self.active.map(|_| &mut self.edit)
    }
}

impl preferences::Draft {
    fn focus_import(&mut self, field: Field) {
        if matches!(field, Field::Folder | Field::File) {
            self.import.target = field;
        }
        if self.import.active != Some(field) {
            self.import.active = Some(field);
            let (edit, text) = self.edit_field(field);
            edit.focus(text);
        }
    }

    fn edit_field(&mut self, field: Field) -> (&mut text_input::Edit, &mut String) {
        let text = match field {
            Field::Folder => &mut self.settings.ingest_folder_template,
            Field::File => &mut self.settings.ingest_file_template,
            Field::Video => &mut self.settings.ingest_video_folder,
            Field::Preset => &mut self.import.preset_name,
        };
        (&mut self.import.edit, text)
    }

    pub(super) fn set_import_destination(&mut self, target: Destination, path: &Path) {
        let s = &mut self.settings;
        match target {
            Destination::Library => s.ingest_library_root = path.to_owned(),
            Destination::Backup => {
                if !s.ingest_backup_roots.iter().any(|p| p == path) {
                    s.ingest_backup_roots.push(path.to_owned());
                }
            }
            Destination::Videos => {
                self.import.separate = true;
                s.ingest_video_folder = path.to_string_lossy().into_owned();
                self.import.edit.focus(&s.ingest_video_folder);
            }
            Destination::ExportVideos => {
                s.export_video_folder = path.to_string_lossy().into_owned()
            }
        }
    }

    fn route_videos(&mut self, separate: bool) {
        self.import.separate = separate;
        let folder = &mut self.settings.ingest_video_folder;
        if separate && folder.trim().is_empty() {
            folder.clone_from(&self.import.previous_video);
        } else if !separate && !folder.trim().is_empty() {
            self.import.previous_video = std::mem::take(folder);
        }
    }

    /// A bad old value must not prevent applying an unrelated preference.
    pub(super) fn validate_import_changes(&self, before: &Settings) -> Result<(), String> {
        let s = &self.settings;
        if s.ingest_folder_template != before.ingest_folder_template
            || s.ingest_file_template != before.ingest_file_template
        {
            example(s).map_err(|e| format!("Import naming — {e}"))?;
        }
        if s.ingest_video_folder != before.ingest_video_folder
            || s.ingest_library_root != before.ingest_library_root
            || self.import.separate != !before.ingest_video_folder.trim().is_empty()
        {
            if self.import.separate && s.ingest_video_folder.trim().is_empty() {
                return Err("Choose a video folder or select Same as photos.".into());
            }
            IngestOptions::from_settings(s)
                .video_route()
                .map_err(|e| e.to_string())?;
        }
        if s.ingest_backup_roots != before.ingest_backup_roots && s.ingest_backup_roots.len() > 16 {
            return Err("Choose at most 16 backup folders.".into());
        }
        Ok(())
    }
}

// Use real token expansion, including traversal checks and automatic extension.
// A representative camera file works even before the first scan and avoids
// rejecting a valid token because today's selection lacks (say) a lens tag.
fn example(settings: &Settings) -> anyhow::Result<String> {
    let path = PathBuf::from("IMG_0123.CR3");
    let group = IngestGroup {
        id: 0,
        primary: SourceFile {
            path: path.clone(),
            size: 0,
            mtime_ns: 0,
        },
        companion: None,
        sidecars: vec![],
        kind: "photo".into(),
        capture_ms: 1_780_806_645_000,
        capture_kind: "example".into(),
        photo: Photo {
            camera: "EOS R5".into(),
            lens: "50mm".into(),
            iso: Some(200),
            ..Default::default()
        },
        make: "Canon".into(),
        serial: "0123".into(),
        volume: String::new(),
        relative_path: path,
        content_hash: None,
        seen: None,
        selected: true,
        warning: None,
    };
    let mut options = IngestOptions::from_settings(settings);
    options.job_code = "Trip".into();
    let context = naming::Context {
        group: &group,
        options: &options,
        sequences: &SequenceState::default(),
        session: 0,
        letter: 0,
    };
    let folder = context.expand(&options.folder_template, true)?;
    let file = context.expand(&options.file_template, false)?;
    Ok(format!("{}.CR3", folder.join(file).display()))
}

impl Workspace {
    fn import_focus(&self, window: &Window) -> Option<Field> {
        if self.preferences_section != PreferencesSection::Import {
            return None;
        }
        let (key, _) = self.dialog_focus.borrow().focused(window)?;
        [Field::Folder, Field::File, Field::Video, Field::Preset]
            .into_iter()
            .find(|field| key.as_ref() == field.key())
    }

    pub(super) fn sync_import_focus(&mut self, window: &Window) {
        let field = self.import_focus(window);
        if let Some(draft) = &mut self.preferences_draft {
            if let Some(field) = field {
                draft.focus_import(field);
            } else {
                draft.import.active = None;
            }
        }
    }

    pub(super) fn import_preference_key(
        &mut self,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(field) = self.import_focus(window) else {
            return false;
        };
        let Some(draft) = self
            .preferences_draft
            .as_mut()
            .filter(|d| !d.applying && !d.discard_prompt)
        else {
            return false;
        };
        draft.focus_import(field);
        let (edit, text) = draft.edit_field(field);
        edit.key(text, event, cx);
        cx.notify();
        true
    }

    pub(super) fn edit_import_preference(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self
            .preferences_draft
            .as_mut()
            .filter(|d| !d.applying && !d.discard_prompt)
        else {
            return;
        };
        let s = &mut draft.settings;
        match action {
            Action::Choose(target) => {
                let initial = target.initial(s);
                let purpose = folder_picker::Purpose::ImportSetting(draft.id, target);
                self.show_path_picker(purpose, initial, cx);
            }
            Action::RemoveBackup(index) => {
                if index < s.ingest_backup_roots.len() {
                    s.ingest_backup_roots.remove(index);
                }
            }
            Action::RouteVideos(separate) => draft.route_videos(separate),
            Action::ExportVideos(subfolder) => {
                s.export_video_folder = if subfolder { "Videos/" } else { "" }.into()
            }
            Action::IncludeVideos(include) => s.ingest_include_videos = include,
            Action::GroupByShootDay(enabled) => s.ingest_group_by_shoot_day = enabled,
            Action::RestartDaySequence(restart) => s.ingest_restart_day_sequence = restart,
            Action::SkipExisting(skip) => {
                s.ingest_collision = if skip { "skip" } else { "suffix" }.into()
            }
            Action::Preset(folder, file) => {
                s.ingest_folder_template = folder;
                s.ingest_file_template = file;
                draft.import.active = None;
            }
            Action::TogglePreset => draft.import.naming = !draft.import.naming,
            Action::SavePreset => {
                if let Err(error) = example(s) {
                    self.error = Some(format!("Import naming — {error}").into());
                    return;
                }
                let name = draft.import.preset_name.trim();
                if name.is_empty() {
                    self.error = Some("Enter a name for this preset.".into());
                    return;
                }
                s.ingest_presets.insert(
                    name.to_owned(),
                    (
                        s.ingest_folder_template.clone(),
                        s.ingest_file_template.clone(),
                    ),
                );
                draft.import.preset_name.clear();
                draft.import.naming = false;
                draft.import.active = None;
            }
            Action::Tokens => draft.import.tokens = !draft.import.tokens,
            Action::Insert(token) => {
                let field = draft.import.target;
                draft.focus_import(field);
                let (edit, text) = draft.edit_field(field);
                edit.insert(text, token);
                window.focus(&self.dialog_handle(field.key(), 2, cx));
            }
        }
        cx.notify();
    }

    fn import_input(&self, field: Field, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let draft = self.preferences_draft.as_ref().expect("open preferences");
        let id = field.key();
        let handle = self.dialog_handle(id, 2, cx);
        let active = handle.is_focused(window);
        let text = field.value(draft);
        let (placeholder, hint) = match field {
            Field::Folder => ("No subfolder", "Leave blank to use the library root"),
            Field::File => ("{original}", "Use {original} to keep the original filename"),
            Field::Video => ("Videos/", "Use a subfolder such as Videos/ or a full path"),
            Field::Preset => ("Preset name", "Name this pair of templates"),
        };
        let input = div()
            .id(id)
            .flex_1()
            // Let a narrow row wrap before the label squeezes the input away.
            .flex_basis(px(ui::scaled(164.)))
            .min_w(px(0.))
            .h(px(ui::scaled(ui::FIELD_HEIGHT)))
            .p(px(ui::FIELD_INSET))
            .border_1()
            .border_color(if active {
                self.accent()
            } else {
                self.control_border()
            })
            .bg(self.bg())
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .child(self.input_field(
                &draft.import.edit,
                text,
                placeholder,
                active,
                active && self.top_overlay() == Some(Overlay::Preferences),
            ))
            .tooltip(self.tip(if text.is_empty() { hint } else { text }, ""))
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&handle);
                if let Some(draft) = &mut this.preferences_draft {
                    draft.focus_import(field);
                }
                cx.notify();
            }));
        self.focusable(
            input,
            id,
            2,
            true,
            FocusTarget {
                cmd: None,
                group: None,
                button: false,
                reveal: None,
            },
            window,
            cx,
        )
    }

    fn import_defaults_view_inner(
        &self,
        draft: &preferences::Draft,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let s = &draft.settings;
        let button = |id: &str, label: &str, action: Action, active: bool| {
            let cmd = Cmd::ImportPreference(action);
            let control = self
                .button(
                    SharedString::from(id.to_owned()),
                    label,
                    "",
                    cmd.clone(),
                    active,
                    cx,
                )
                .border_color(self.border());
            self.pref_button(control, id, 2, cmd, window, cx)
        };
        let row = || {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(space::SM))
                .flex_shrink_0()
        };
        let mut presets = row();
        for (index, (name, folder, file)) in naming::PRESETS
            .iter()
            .copied()
            .chain(
                s.ingest_presets
                    .iter()
                    .map(|(name, (folder, file))| (name.as_str(), folder.as_str(), file.as_str())),
            )
            .enumerate()
        {
            let preview = Path::new(folder).join(file);
            let name = match (index < naming::PRESETS.len(), name) {
                (true, "Date_time_sequence") => "Date, time & sequence",
                (true, "Date+job") => "Date & job",
                _ => name,
            };
            presets = presets.child(
                button(
                    &format!("pref-name-{index}"),
                    name,
                    Action::Preset(folder.to_owned(), file.to_owned()),
                    folder == s.ingest_folder_template && file == s.ingest_file_template,
                )
                .max_w(px(250.))
                .truncate()
                .tooltip(self.tip(&preview.to_string_lossy(), "")),
            );
        }
        let option =
            |label: &str, action, active| (label.to_owned(), Cmd::ImportPreference(action), active);
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(space::SM))
            .pt(px(space::MD))
            .flex_shrink_0()
            .child(self.section_header("Import naming".to_owned()))
            .child(presets)
            .child(
                row()
                    .child(div().w(px(164.)).child("Subfolder template"))
                    .child(self.import_input(Field::Folder, window, cx)),
            )
            .child(
                row()
                    .child(div().w(px(164.)).child("Filename template"))
                    .child(self.import_input(Field::File, window, cx)),
            );
        let daily = uses_daily_number(&s.ingest_folder_template, &s.ingest_file_template);
        let (color, preview) = match example(s) {
            Ok(path) if daily && !s.ingest_restart_day_sequence => (
                self.muted(),
                format!("Example for a new capture day with job code Trip · {path}"),
            ),
            Ok(path) => (self.muted(), format!("Example with job code Trip · {path}")),
            Err(error) => (self.c("error", "#d46a6a"), error.to_string()),
        };
        body = body.child(
            div()
                .text_size(ui::font(ui::text::LABEL))
                .text_color(color)
                .whitespace_normal()
                .child(preview),
        );
        if daily {
            let restart = s.ingest_restart_day_sequence;
            let controls = self.pref_choices(
                "pref-day-sequence",
                [
                    option("Continue", Action::RestartDaySequence(false), !restart),
                    option("Start at 1", Action::RestartDaySequence(true), restart),
                ],
                false,
                window,
                cx,
            );
            body = body.child(self.highlight_preference(
                "ingest_restart_day_sequence",
                self.preference_row("Daily numbering", daily_number_help(restart), controls),
            ));
        }
        body = body.child(
            row()
                .child(button(
                    "pref-name-tokens",
                    if draft.import.tokens {
                        "Hide tokens"
                    } else {
                        "Insert token…"
                    },
                    Action::Tokens,
                    draft.import.tokens,
                ))
                .child(button(
                    "pref-name-preset",
                    "Name this preset…",
                    Action::TogglePreset,
                    draft.import.naming,
                )),
        );
        if draft.import.tokens {
            body = body.child(self.import_tokens(draft.import.target, window, cx));
        }
        if draft.import.naming {
            let exists = s
                .ingest_presets
                .contains_key(draft.import.preset_name.trim());
            body = body.child(
                row()
                    .child(self.import_input(Field::Preset, window, cx))
                    .child(button(
                        "pref-name-add",
                        if exists {
                            "Replace preset"
                        } else {
                            "Add preset"
                        },
                        Action::SavePreset,
                        false,
                    )),
            );
        }
        let library = copy::middle_path(&s.ingest_library_root.to_string_lossy(), 52);
        body = body
            .child(self.section_header("Default destinations".to_owned()))
            .child(
                self.preference_row(
                    "Library folder",
                    &library,
                    button(
                        "pref-library",
                        "Choose…",
                        Action::Choose(Destination::Library),
                        false,
                    )
                    .into_any_element(),
                ),
            );
        for (index, path) in s.ingest_backup_roots.iter().enumerate() {
            body = body.child(
                self.preference_row(
                    "Backup folder",
                    &copy::middle_path(&path.to_string_lossy(), 52),
                    button(
                        &format!("pref-backup-{index}"),
                        "Remove",
                        Action::RemoveBackup(index),
                        false,
                    )
                    .into_any_element(),
                ),
            );
        }
        body = body.child(
            self.preference_row(
                "Verified backups",
                "Each copy is read back and checked.",
                button(
                    "pref-backup-add",
                    "Add folder…",
                    Action::Choose(Destination::Backup),
                    false,
                )
                .into_any_element(),
            ),
        );
        let separate = draft.import.separate;
        body = body.child(self.preference_row(
            "Videos go to",
            "The same naming templates apply to imported videos.",
            self.pref_choices(
                "pref-import-videos",
                [
                    option("Same as photos", Action::RouteVideos(false), !separate),
                    option("Separate folder", Action::RouteVideos(true), separate),
                ],
                false,
                window,
                cx,
            ),
        ));
        if separate {
            body = body
                .child(
                    row()
                        .child(self.import_input(Field::Video, window, cx))
                        .child(button(
                            "pref-videos-choose",
                            "Choose…",
                            Action::Choose(Destination::Videos),
                            false,
                        )),
                )
                .child(
                    div()
                        .text_color(self.muted())
                        .text_size(ui::font(ui::text::LABEL))
                        .whitespace_normal()
                        .child("Use a library subfolder such as Videos/ or a full path. Backups follow the same layout."),
                );
        }
        body.child(self.preference_row(
            "Videos",
            "You can change this for the current shoot in Import.",
            self.pref_choices(
                "pref-include-videos",
                [
                    option(
                        "Include",
                        Action::IncludeVideos(true),
                        s.ingest_include_videos,
                    ),
                    option(
                        "Skip",
                        Action::IncludeVideos(false),
                        !s.ingest_include_videos,
                    ),
                ],
                false,
                window,
                cx,
            ),
        ))
        .child(self.preference_row(
            "Name already taken",
            "Existing files are never overwritten.",
            self.pref_choices(
                "pref-import-collision",
                [
                    option(
                        "Add suffix",
                        Action::SkipExisting(false),
                        s.ingest_collision == "suffix",
                    ),
                    option(
                        "Skip",
                        Action::SkipExisting(true),
                        s.ingest_collision == "skip",
                    ),
                ],
                false,
                window,
                cx,
            ),
        ))
    }

    pub(super) fn import_defaults_view(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let Some(draft) = &self.preferences_draft else {
            return div().into_any_element();
        };
        self.import_defaults_view_inner(draft, window, cx)
            .into_any_element()
    }

    fn import_tokens(&self, target: Field, window: &Window, cx: &Context<Self>) -> Div {
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .flex_shrink_0()
            .child(
                div()
                    .text_size(ui::font(ui::text::LABEL))
                    .text_color(self.muted())
                    .child(if target == Field::Folder {
                        "Insert into subfolder"
                    } else {
                        "Insert into filename"
                    }),
            );
        let mut prior = "";
        let mut row = div();
        for (index, &(group, token, meaning)) in naming::TOKENS.iter().enumerate() {
            if prior != group {
                if !prior.is_empty() {
                    body = body.child(row);
                }
                row = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(space::XS))
                    .child(
                        div()
                            .w(px(56.))
                            .text_size(ui::font(ui::text::LABEL))
                            .text_color(self.muted())
                            .child(group),
                    );
                prior = group;
            }
            let id = format!("pref-import-token-{index}");
            let cmd = Cmd::ImportPreference(Action::Insert(token));
            let chip = self
                .button(
                    SharedString::from(id.clone()),
                    token,
                    "",
                    cmd.clone(),
                    false,
                    cx,
                )
                .h(px(ui::COMPACT_CONTROL_HEIGHT))
                .px(px(space::XS))
                .text_size(ui::font(ui::text::LABEL))
                .border_color(self.border())
                .tooltip(self.tip(meaning, ""));
            row = row.child(self.pref_button(chip, &id, 2, cmd, window, cx));
        }
        body.child(row)
    }
}

#[cfg(test)]
mod tests {
    use super::{Destination, Field, Settings, example, preferences::Draft, uses_daily_number};
    use std::path::Path;

    #[test]
    fn daily_numbering_is_available_for_folder_and_filename_tokens() {
        assert!(uses_daily_number("{date}/{seq_day}", "{original}"));
        assert!(uses_daily_number("", "{date}_{time}_{seq_day:4}"));
        assert!(!uses_daily_number("{seq_session:3}", "{seq_stored:5}"));
        assert!(!uses_daily_number("seq_day", "{original}"));
        let base = Settings::default();
        let mut draft = Draft::new(&base, &[]);
        draft.settings.ingest_restart_day_sequence = true;
        assert_eq!(draft.changed_count(), 1);
        assert_eq!(draft.patch()["ingest_restart_day_sequence"], true);
        assert_eq!(
            super::preferences::choice_group("ingest_restart_day_sequence"),
            Some("pref-day-sequence")
        );
        drop(draft);
        assert!(!base.ingest_restart_day_sequence);
    }

    #[test]
    fn import_destinations_templates_and_presets_stay_in_the_draft() {
        let base = Settings::default();
        let mut draft = Draft::new(&base, &[]);
        draft.set_import_destination(Destination::Library, Path::new("/library"));
        draft.set_import_destination(Destination::Backup, Path::new("/backup"));
        draft.set_import_destination(Destination::Backup, Path::new("/backup"));
        draft.set_import_destination(Destination::ExportVideos, Path::new("/exports"));
        draft.set_import_destination(Destination::Videos, Path::new("/clips"));
        draft.route_videos(false);
        assert!(draft.settings.ingest_video_folder.is_empty());
        draft.route_videos(true);
        assert_eq!(draft.settings.ingest_video_folder, "/clips");
        draft.focus_import(Field::File);
        let (edit, text) = draft.edit_field(Field::File);
        edit.select_all(text);
        edit.insert(text, "{job}-{original}");
        assert_eq!(draft.import.target.key(), Field::File.key());
        assert!(
            example(&draft.settings)
                .unwrap()
                .ends_with("Trip-IMG_0123.CR3")
        );
        draft.validate_import_changes(&base).unwrap();
        assert_eq!(draft.settings.ingest_backup_roots.len(), 1);
        assert_eq!(draft.changed_count(), 5);
        assert!(
            draft.changed_keys().iter().all(
                |key| super::preferences::section_for(key) == super::PreferencesSection::Import
            )
        );
        assert_eq!(draft.patch()["export_video_folder"], "/exports");
        drop(draft);
        assert_eq!(base, Settings::default());
    }

    #[test]
    fn invalid_templates_and_video_traversal_cannot_replace_working_defaults() {
        let base = Settings::default();
        let mut draft = Draft::new(&base, &[]);
        for template in ["", "{unknown}", "{original", "../{job}", "x/y"] {
            draft.settings.ingest_file_template = template.into();
            assert!(draft.validate_import_changes(&base).is_err(), "{template}");
        }
        draft.settings.ingest_file_template = "{seq_day:3}_{job}_{original}".into();
        draft.settings.ingest_folder_template = "../outside".into();
        assert!(draft.validate_import_changes(&base).is_err());
        draft.settings.ingest_folder_template = "{YYYY}/{date}".into();
        draft.route_videos(true);
        draft.settings.ingest_video_folder = "../outside".into();
        assert!(draft.validate_import_changes(&base).is_err());
        draft.settings.ingest_video_folder.clear();
        assert!(draft.validate_import_changes(&base).is_err());
        draft.settings.ingest_video_folder = "Clips/".into();
        draft.validate_import_changes(&base).unwrap();
    }
}
