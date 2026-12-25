//! Metadata-first theme hot reload. Unchanged polls neither enumerate directories
//! nor read JSON. Changed files are parsed independently and results replace a
//! single pending update; the GPUI thread never walks the filesystem.
use crate::theme::{Theme, normalize_jsonc, read_theme_file, theme_search_paths};
use anyhow::{Context, Result, bail};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZedSelection {
    pub mode: String,
    pub light: Option<String>,
    pub dark: Option<String>,
    pub name: Option<String>,
}
impl ZedSelection {
    pub fn selected_name(&self, system_dark: bool) -> Option<&str> {
        if let Some(name) = &self.name {
            return Some(name);
        }
        match self.mode.as_str() {
            "light" => self.light.as_deref(),
            "dark" => self.dark.as_deref(),
            _ => {
                if system_dark {
                    self.dark.as_deref()
                } else {
                    self.light.as_deref()
                }
            }
        }
    }
}
#[derive(Clone, Debug, Default)]
pub struct ZedSettings {
    pub selection: Option<ZedSelection>,
    pub overrides: Map<String, Value>,
}
pub fn parse_zed_settings(json: &str) -> Result<ZedSettings> {
    let value: Value =
        serde_json::from_str(&normalize_jsonc(json)?).context("Parse Zed settings JSONC")?;
    if !value.is_object() {
        bail!("Zed settings must be an object");
    }
    let selection = match value.get("theme") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => Some(ZedSelection {
            mode: "static".into(),
            name: Some(name.clone()),
            light: None,
            dark: None,
        }),
        Some(Value::Object(theme)) => {
            let mode = match theme.get("mode") {
                None | Some(Value::Null) => "system",
                Some(Value::String(mode)) => mode.as_str(),
                _ => bail!("Zed theme.mode must be a string"),
            };
            if !["system", "light", "dark"].contains(&mode) {
                bail!("Unsupported Zed theme mode {mode:?}");
            }
            let string = |key: &str| -> Result<Option<String>> {
                match theme.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::String(name)) => Ok(Some(name.clone())),
                    _ => bail!("Zed theme.{key} must be a string"),
                }
            };
            Some(ZedSelection {
                mode: mode.into(),
                name: None,
                light: string("light")?,
                dark: string("dark")?,
            })
        }
        _ => bail!("Zed theme must be a string or mode/light/dark object"),
    };
    let overrides = match value.get("theme_overrides") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(overrides)) => overrides.clone(),
        _ => bail!("Zed theme_overrides must be an object"),
    };
    Ok(ZedSettings {
        selection,
        overrides,
    })
}

#[derive(Clone, Debug)]
pub struct ThemeUpdate {
    pub themes: Vec<Theme>,
    pub diagnostics: Vec<String>,
    pub zed_theme: Option<ZedSelection>,
}
#[derive(Clone, Debug)]
pub struct ThemeWatchPaths {
    pub theme_roots: Vec<PathBuf>,
    pub zed_settings: Vec<PathBuf>,
}
impl Default for ThemeWatchPaths {
    fn default() -> Self {
        let mut settings = Vec::new();
        if let Some(base) = directories::BaseDirs::new() {
            settings.push(base.config_dir().join("zed/settings.json"));
            settings.push(base.home_dir().join(".config/zed/settings.json"));
            settings.push(base.config_dir().join("Zed/settings.json"));
        }
        let mut seen = HashSet::new();
        settings.retain(|p| seen.insert(p.clone()));
        Self {
            theme_roots: theme_search_paths(),
            zed_settings: settings,
        }
    }
}
pub struct ThemeWatcher {
    stop: Sender<()>,
}
impl ThemeWatcher {
    /// The file system reports changes. `interval` is how often to look where it
    /// cannot: two seconds by default; fixtures may request a shorter one.
    pub fn start_with_paths(
        paths: ThemeWatchPaths,
        interval: Duration,
    ) -> (Self, Receiver<ThemeUpdate>) {
        let interval = interval.clamp(Duration::from_millis(20), UNREPORTED);
        let (stop, stopped) = bounded(1);
        let (send, updates) = bounded(1);
        let obsolete = updates.clone();
        thread::Builder::new()
            .name("shadowroom-themes".into())
            .spawn(move || {
                let mut engine = ThemeEngine::new(paths);
                let (changed, changes) = bounded(1);
                // This sender outlives a failed watcher, whose own is dropped.
                let mut folders = FolderWatch::new(changed.clone());
                loop {
                    let began = Instant::now();
                    if let Some(update) = engine.poll() {
                        match send.try_send(update) {
                            Ok(()) => {}
                            Err(TrySendError::Full(update)) => {
                                let _ = obsolete.try_recv();
                                let _ = send.try_send(update);
                            }
                            Err(TrySendError::Disconnected(_)) => break,
                        }
                    }
                    let wait = match folders.follow(&engine) {
                        // Look again: a change may have come before the watch.
                        Watched::More => Duration::ZERO,
                        Watched::Same => UNREPORTED,
                        Watched::Unavailable => interval
                            .saturating_sub(began.elapsed())
                            .max(Duration::from_millis(20)),
                    };
                    crossbeam_channel::select! {
                        recv(stopped) -> _ => break,
                        recv(changes) -> _ => {
                            // Read a burst of changes once.
                            let settle = interval.min(Duration::from_millis(100));
                            if stopped.recv_timeout(settle)
                                != Err(crossbeam_channel::RecvTimeoutError::Timeout)
                            {
                                break;
                            }
                            let _ = changes.try_recv();
                        }
                        default(wait) => {}
                    }
                }
                drop(changed);
            })
            .expect("Start theme watcher");
        (Self { stop }, updates)
    }
    pub fn stop(&self) {
        let _ = self.stop.try_send(());
    }
}
impl Drop for ThemeWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}
pub fn start_theme_watch() -> (ThemeWatcher, Receiver<ThemeUpdate>) {
    ThemeWatcher::start_with_paths(ThemeWatchPaths::default(), Duration::from_secs(2))
}

/// How often to look for what a watch does not report: a link that points
/// elsewhere, an edit on a network drive, on macOS a first Zed installation.
const UNREPORTED: Duration = Duration::from_secs(60);

enum Watched {
    Same,
    More,
    Unavailable,
}
/// Reports changes in the folders that hold themes and Zed settings, or would
/// hold them. Where such a folder is missing, Linux watches the nearest one
/// above it. macOS reports whole trees, and those are too busy.
struct FolderWatch {
    watcher: Option<notify::RecommendedWatcher>,
    folders: HashMap<PathBuf, (u64, u64)>,
    relevant: Arc<Mutex<Relevant>>,
}
#[derive(Default)]
struct Relevant {
    /// Every entry of these folders matters.
    themes: HashSet<PathBuf>,
    names: HashSet<OsString>,
    /// The watched folders, and those deleted or moved since the last look.
    /// The system drops their watches, even if they return unchanged.
    folders: HashSet<PathBuf>,
    gone: HashSet<PathBuf>,
}
impl FolderWatch {
    fn new(changed: Sender<()>) -> Self {
        let relevant = Arc::new(Mutex::new(Relevant::default()));
        let filter = relevant.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let matters = event.map_or(true, |event| {
                if matches!(event.kind, notify::EventKind::Access(_)) {
                    return false;
                }
                let mut filter = filter.lock().unwrap_or_else(|e| e.into_inner());
                let mut gone = false;
                if matches!(
                    event.kind,
                    notify::EventKind::Remove(_)
                        | notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
                ) {
                    for path in &event.paths {
                        if filter.folders.contains(path) {
                            filter.gone.insert(path.clone());
                            gone = true;
                        }
                    }
                }
                gone || event.need_rescan()
                    || event.paths.iter().any(|path| {
                        filter.themes.contains(path)
                            || path.parent().is_some_and(|p| filter.themes.contains(p))
                            || path.file_name().is_some_and(|n| filter.names.contains(n))
                    })
            });
            if matters {
                let _ = changed.try_send(());
            }
        })
        .ok();
        Self {
            watcher,
            folders: HashMap::new(),
            relevant,
        }
    }
    /// Watches what the last poll of `engine` looked at.
    fn follow(&mut self, engine: &ThemeEngine) -> Watched {
        use notify::Watcher as _;
        let Some(watcher) = &mut self.watcher else {
            return Watched::Unavailable;
        };
        let paths = &engine.paths;
        let themes: HashSet<_> = engine
            .directories
            .directories
            .iter()
            .filter(|(_, folder)| folder.stamp.is_directory())
            .map(|(path, _)| path.clone())
            .collect();
        // An edit through a link happens in the folder of its target.
        let targets = paths
            .zed_settings
            .iter()
            .filter_map(|path| fs::canonicalize(path).ok())
            .chain(engine.themes.values().map(|theme| theme.canonical.clone()));
        let mut files: Vec<_> = paths
            .theme_roots
            .iter()
            .chain(&paths.zed_settings)
            .cloned()
            .chain(targets)
            .collect();
        if cfg!(target_os = "linux") {
            // Wait for the first missing folder instead of what it will hold.
            for path in &mut files {
                while let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                    && !parent.exists()
                {
                    *path = parent.to_path_buf();
                }
            }
        }
        let mut folders: Vec<_> = themes
            .iter()
            .map(PathBuf::as_path)
            .chain(files.iter().filter_map(|path| path.parent()))
            .collect();
        folders.sort_unstable_by_key(|path| (!themes.contains(*path), *path));
        folders.dedup();
        let gone = {
            let mut relevant = self.relevant.lock().unwrap_or_else(|e| e.into_inner());
            relevant.themes.clone_from(&themes);
            relevant.names = files
                .iter()
                .filter_map(|path| path.file_name())
                .map(OsStr::to_os_string)
                .collect();
            std::mem::take(&mut relevant.gone)
        };
        // The system watches a folder once, however many paths lead there.
        let mut ids = HashSet::new();
        let wanted: HashMap<_, _> = folders
            .into_iter()
            .filter_map(|path| Some((path.to_path_buf(), folder_id(path)?)))
            .filter(|(_, id)| ids.insert(*id))
            .collect();
        self.relevant
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .folders = wanted.keys().cloned().collect();
        // Either way macOS restarts its one stream for all folders, and what
        // happens meanwhile is not reported.
        let mut restarted = false;
        self.folders.retain(|path, id| {
            let keep = wanted.get(path) == Some(id) && !gone.contains(path);
            if !keep {
                let _ = watcher.unwatch(path);
                restarted = true;
            }
            keep
        });
        for (path, id) in wanted {
            if self.folders.contains_key(&path) {
                continue;
            }
            if watcher
                .watch(&path, notify::RecursiveMode::NonRecursive)
                .is_err()
            {
                return Watched::Unavailable;
            }
            self.folders.insert(path, id);
            restarted = true;
        }
        if restarted {
            Watched::More
        } else {
            Watched::Same
        }
    }
}
fn folder_id(path: &Path) -> Option<(u64, u64)> {
    let metadata = fs::metadata(path).ok().filter(|m| m.is_dir())?;
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stamp {
    Missing,
    Error(std::io::ErrorKind),
    Present {
        length: u64,
        modified: Option<SystemTime>,
        directory: bool,
        #[cfg(unix)]
        identity: (u64, u64, i64, i64),
    },
}
impl Stamp {
    fn is_directory(&self) -> bool {
        matches!(
            self,
            Self::Present {
                directory: true,
                ..
            }
        )
    }
}
fn stamp(path: &Path) -> Stamp {
    match fs::metadata(path) {
        Ok(metadata) => Stamp::Present {
            length: metadata.len(),
            modified: metadata.modified().ok(),
            directory: metadata.is_dir(),
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (
                    metadata.dev(),
                    metadata.ino(),
                    metadata.ctime(),
                    metadata.ctime_nsec(),
                )
            },
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Stamp::Missing,
        Err(error) => Stamp::Error(error.kind()),
    }
}
#[derive(Default)]
struct DirectoryIndex {
    directories: HashMap<PathBuf, Directory>,
    #[cfg(test)]
    listings: usize,
}
struct Directory {
    stamp: Stamp,
    children: Vec<PathBuf>,
    files: Vec<PathBuf>,
    error: Option<String>,
}
impl DirectoryIndex {
    fn files(&mut self, roots: &[PathBuf]) -> (Vec<PathBuf>, Vec<String>) {
        let mut visited = HashSet::new();
        let mut files = Vec::new();
        let mut diagnostics = Vec::new();
        for root in roots {
            let mut local_files = Vec::new();
            self.visit(
                root,
                root,
                0,
                &mut visited,
                &mut local_files,
                &mut diagnostics,
            );
            local_files.sort();
            files.extend(local_files);
        }
        self.directories.retain(|path, _| visited.contains(path));
        (files, diagnostics)
    }
    fn visit(
        &mut self,
        root: &Path,
        path: &Path,
        depth: usize,
        visited: &mut HashSet<PathBuf>,
        files: &mut Vec<PathBuf>,
        diagnostics: &mut Vec<String>,
    ) {
        if depth >= 8 || !visited.insert(path.into()) {
            return;
        }
        let current = stamp(path);
        if self
            .directories
            .get(path)
            .is_none_or(|cached| cached.stamp != current)
        {
            #[cfg(test)]
            if matches!(
                &current,
                Stamp::Present {
                    directory: true,
                    ..
                }
            ) {
                self.listings += 1;
            }
            let mut record = Directory {
                stamp: current.clone(),
                children: Vec::new(),
                files: Vec::new(),
                error: None,
            };
            match current {
                Stamp::Missing => {}
                Stamp::Present {
                    directory: true, ..
                } => match fs::read_dir(path) {
                    Ok(entries) => {
                        for entry in entries {
                            match entry.and_then(|entry| {
                                entry.file_type().map(|kind| (entry.path(), kind))
                            }) {
                                Ok((path, kind)) if kind.is_dir() => {
                                    let extension_root =
                                        root.ends_with("installed") || root.ends_with("work");
                                    let already_in_themes =
                                        path.strip_prefix(root).is_ok_and(|relative| {
                                            relative
                                                .ancestors()
                                                .any(|parent| parent.ends_with("themes"))
                                        });
                                    if !extension_root || depth < 2 || already_in_themes {
                                        record.children.push(path);
                                    }
                                }
                                Ok((path, kind)) if kind.is_file() => {
                                    let json = path
                                        .extension()
                                        .and_then(|e| e.to_str())
                                        .is_some_and(|e| {
                                            e.eq_ignore_ascii_case("json")
                                                || e.eq_ignore_ascii_case("jsonc")
                                        });
                                    let theme = root.ends_with("themes")
                                        || path.strip_prefix(root).is_ok_and(|relative| {
                                            relative
                                                .ancestors()
                                                .skip(1)
                                                .any(|parent| parent.ends_with("themes"))
                                        });
                                    if json && theme {
                                        record.files.push(path);
                                    }
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    record.error = Some(format!("{}: {error}", path.display()))
                                }
                            }
                        }
                    }
                    Err(error) => record.error = Some(format!("{}: {error}", path.display())),
                },
                _ => {
                    record.error =
                        Some(format!("Cannot inspect theme directory {}", path.display()))
                }
            }
            record.children.sort();
            record.files.sort();
            self.directories.insert(path.into(), record);
        }
        let record = &self.directories[path];
        if let Some(error) = &record.error {
            diagnostics.push(error.clone());
        }
        files.extend(record.files.iter().cloned());
        let children = record.children.clone();
        for child in children {
            self.visit(root, &child, depth + 1, visited, files, diagnostics);
        }
    }
}
struct CachedTheme {
    stamp: Stamp,
    themes: Vec<Theme>,
    canonical: PathBuf,
    error: Option<String>,
}
struct CachedSettings {
    stamp: Stamp,
    settings: Option<ZedSettings>,
    error: Option<String>,
}
struct ThemeEngine {
    paths: ThemeWatchPaths,
    directories: DirectoryIndex,
    themes: HashMap<PathBuf, CachedTheme>,
    settings: HashMap<PathBuf, CachedSettings>,
    last_files: Vec<PathBuf>,
    last_errors: Vec<String>,
    initial: bool,
    #[cfg(test)]
    parses: usize,
}
impl ThemeEngine {
    fn new(paths: ThemeWatchPaths) -> Self {
        Self {
            paths,
            directories: DirectoryIndex::default(),
            themes: HashMap::new(),
            settings: HashMap::new(),
            last_files: Vec::new(),
            last_errors: Vec::new(),
            initial: true,
            #[cfg(test)]
            parses: 0,
        }
    }
    fn poll(&mut self) -> Option<ThemeUpdate> {
        let (files, mut diagnostics) = self.directories.files(&self.paths.theme_roots);
        let mut changed =
            self.initial || files != self.last_files || diagnostics != self.last_errors;
        self.initial = false;
        if files != self.last_files {
            // Membership only changes with the directory inventory. Unchanged
            // polls need neither cloned paths nor a temporary membership table.
            let present: HashSet<_> = files.iter().collect();
            self.themes.retain(|path, _| present.contains(path));
            self.last_files.clone_from(&files);
        }
        if diagnostics != self.last_errors {
            self.last_errors.clone_from(&diagnostics);
        }
        for path in &files {
            let current = stamp(path);
            if self
                .themes
                .get(path)
                .is_none_or(|cached| cached.stamp != current)
            {
                changed = true;
                #[cfg(test)]
                {
                    self.parses += 1;
                }
                let previous = self.themes.remove(path);
                let (themes, error) = match read_theme_file(path) {
                    Ok(mut themes) => {
                        for theme in &mut themes {
                            theme.source = Some(path.clone());
                        }
                        (themes, None)
                    }
                    Err(error) => (
                        previous.map_or_else(Vec::new, |previous| previous.themes),
                        Some(format!(
                            "{}: {error:#}; retaining last valid theme if available",
                            path.display()
                        )),
                    ),
                };
                self.themes.insert(
                    path.clone(),
                    CachedTheme {
                        stamp: current,
                        themes,
                        canonical: fs::canonicalize(path).unwrap_or_else(|_| path.clone()),
                        error,
                    },
                );
            }
        }
        for path in &self.paths.zed_settings {
            let current = stamp(path);
            if self
                .settings
                .get(path)
                .is_none_or(|cached| cached.stamp != current)
            {
                changed = true;
                let previous = self.settings.remove(path);
                let (settings, error) = if current == Stamp::Missing {
                    (None, None)
                } else {
                    #[cfg(test)]
                    {
                        self.parses += 1;
                    }
                    match fs::metadata(path)
                        .and_then(|metadata| {
                            if metadata.len() <= 16 * 1024 * 1024 {
                                fs::read_to_string(path)
                            } else {
                                Err(std::io::Error::other("Zed settings exceeds 16 MiB"))
                            }
                        })
                        .map_err(anyhow::Error::from)
                        .and_then(|json| parse_zed_settings(&json))
                    {
                        Ok(settings) => (Some(settings), None),
                        Err(error) => (
                            previous.and_then(|previous| previous.settings),
                            Some(format!(
                                "{}: {error:#}; retaining last valid Zed settings if available",
                                path.display()
                            )),
                        ),
                    }
                };
                self.settings.insert(
                    path.clone(),
                    CachedSettings {
                        stamp: current,
                        settings,
                        error,
                    },
                );
            }
        }
        if !changed {
            return None;
        }
        let mut themes = Theme::builtins();
        let mut canonical = HashSet::new();
        for path in files {
            let cached = &self.themes[&path];
            if let Some(error) = &cached.error {
                diagnostics.push(error.clone());
            }
            if !canonical.insert(cached.canonical.clone()) {
                continue;
            }
            for theme in &cached.themes {
                if let Some(position) = themes
                    .iter()
                    .position(|existing| existing.name == theme.name)
                {
                    themes[position] = theme.clone();
                } else {
                    themes.push(theme.clone());
                }
            }
        }
        let mut zed = None;
        for path in &self.paths.zed_settings {
            let cached = &self.settings[path];
            if let Some(error) = &cached.error {
                diagnostics.push(error.clone());
            }
            if zed.is_none() {
                zed = cached.settings.as_ref();
            }
        }
        if let Some(zed) = zed {
            for theme in &mut themes {
                if let Some(overrides) = zed.overrides.get(&theme.name) {
                    match overrides.as_object() {
                        Some(overrides) => theme.apply_style_overrides(overrides),
                        None => diagnostics.push(format!(
                            "Zed overrides for {} must be an object",
                            theme.name
                        )),
                    }
                }
            }
            if let Some(selection) = &zed.selection {
                let mut missing = HashSet::new();
                for name in [
                    selection.name.as_ref(),
                    selection.light.as_ref(),
                    selection.dark.as_ref(),
                ]
                .into_iter()
                .flatten()
                {
                    if missing.insert(name) && !themes.iter().any(|theme| &theme.name == name) {
                        diagnostics.push(format!("Zed selected theme {name:?} is unavailable locally; import/install its JSON family (embedded Zed defaults are not local files)"));
                    }
                }
            }
        }
        for theme in &themes {
            diagnostics.extend(theme.accessibility_diagnostics());
        }
        Some(ThemeUpdate {
            themes,
            diagnostics,
            zed_theme: zed.and_then(|zed| zed.selection.clone()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn paths(root: &Path) -> ThemeWatchPaths {
        ThemeWatchPaths {
            theme_roots: vec![root.join("themes")],
            zed_settings: vec![root.join("settings.json")],
        }
    }
    #[test]
    fn zed_selection_and_nested_overrides_preserve_all_styles() {
        let settings=parse_zed_settings(r##"{"theme":{"mode":"system","dark":"Example","light":"Light"},"theme_overrides":{"Example":{"text":"#ffffff80","syntax":{"comment":{"font_style":"italic"}},"future":[1,null]}}}"##).unwrap();
        assert_eq!(
            settings.selection.as_ref().unwrap().selected_name(true),
            Some("Example")
        );
        assert_eq!(
            settings.selection.unwrap().selected_name(false),
            Some("Light")
        );
        let mut theme=Theme::from_zed_json(r##"{"name":"Example","style":{"text":"#ddd","syntax":{"comment":{"color":"#123456","font_weight":500}}}}"##).unwrap().remove(0);
        theme.apply_style_overrides(settings.overrides["Example"].as_object().unwrap());
        assert_eq!(theme.colors["text"], "#ffffff80");
        assert_eq!(theme.style["syntax"]["comment"]["color"], "#123456");
        assert_eq!(theme.style["syntax"]["comment"]["font_style"], "italic");
        assert!(theme.style["future"][1].is_null());
        assert_eq!(
            parse_zed_settings(r#"{"theme":"Fixed"}"#)
                .unwrap()
                .selection
                .unwrap()
                .selected_name(false),
            Some("Fixed")
        );
    }
    #[test]
    fn unchanged_metadata_does_not_rescan_or_parse_and_bad_edits_keep_last_good() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("themes")).unwrap();
        let file = root.path().join("themes/example.json");
        fs::write(
            &file,
            r##"{"name":"Example","style":{"text":"#fff","background":"#000"}}"##,
        )
        .unwrap();
        let mut engine = ThemeEngine::new(paths(root.path()));
        assert!(engine.poll().is_some());
        let parses = engine.parses;
        let listings = engine.directories.listings;
        for _ in 0..100 {
            assert!(engine.poll().is_none());
        }
        assert_eq!(engine.parses, parses);
        assert_eq!(engine.directories.listings, listings);
        fs::write(&file, "{bad edit").unwrap();
        let update = engine.poll().unwrap();
        assert!(update.themes.iter().any(|t| t.name == "Example"));
        assert!(
            update
                .diagnostics
                .iter()
                .any(|d| d.contains("retaining last valid"))
        );
        fs::remove_file(&file).unwrap();
        assert!(
            !engine
                .poll()
                .unwrap()
                .themes
                .iter()
                .any(|t| t.name == "Example")
        );
    }
    #[test]
    fn watcher_reloads_file_and_zed_settings_and_drop_stops_worker() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("themes")).unwrap();
        let file = root.path().join("themes/example.json");
        fs::write(
            &file,
            r##"{"name":"Example","style":{"text":"#fff","background":"#000"}}"##,
        )
        .unwrap();
        let (watcher, updates) =
            ThemeWatcher::start_with_paths(paths(root.path()), Duration::from_millis(20));
        assert_eq!(updates.capacity(), Some(1));
        // Writing a file empties it first, and the watcher may report that too.
        let next = |matches: &dyn Fn(&ThemeUpdate) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !matches(&updates.recv_deadline(deadline).expect("no update in time")) {}
        };
        let color = |update: &ThemeUpdate, key: &str| {
            let theme = update.themes.iter().find(|t| t.name == "Example");
            theme.map(|theme| theme.colors[key].clone())
        };
        next(&|update| color(update, "text").is_some());
        fs::write(
            root.path().join("settings.json"),
            r##"{"theme":"Example","theme_overrides":{"Example":{"text":"#aabbcc80"}}}"##,
        )
        .unwrap();
        next(&|update| {
            let selected = update.zed_theme.as_ref().and_then(|z| z.name.as_deref());
            selected == Some("Example") && color(update, "text").as_deref() == Some("#aabbcc80")
        });
        fs::write(
            &file,
            r##"{"name":"Example","style":{"text":"#fff","background":"#112233"}}"##,
        )
        .unwrap();
        next(&|update| color(update, "background").as_deref() == Some("#112233"));
        drop(watcher);
        // An update that was already waiting may come first.
        let deadline = Instant::now() + Duration::from_secs(20);
        let end = loop {
            if let Err(error) = updates.recv_deadline(deadline) {
                break error;
            }
        };
        assert_eq!(end, crossbeam_channel::RecvTimeoutError::Disconnected);
    }
    /// Good test: caught theme changes missed on macOS after a watched folder was dropped.
    #[test]
    fn changes_are_reported_without_waiting_for_the_next_look() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (real, zed) = (root.join("dotfiles"), root.join("zed"));
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(&zed).unwrap();
        fs::write(real.join("zed.json"), r#"{"theme":"A"}"#).unwrap();
        std::os::unix::fs::symlink(real.join("zed.json"), zed.join("settings.json")).unwrap();
        let paths = ThemeWatchPaths {
            theme_roots: vec![zed.join("themes")],
            zed_settings: vec![zed.join("settings.json")],
        };
        let (_watcher, updates) = ThemeWatcher::start_with_paths(paths, UNREPORTED);
        let next = |matches: &dyn Fn(&ThemeUpdate) -> bool| {
            // Well under one interval, so polling cannot be what found it. A busy
            // Mac can take seconds to report a change.
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let update = updates.recv_deadline(deadline).expect("no update in time");
                if matches(&update) {
                    break;
                }
            }
        };
        let selected = |name: &'static str| {
            move |update: &ThemeUpdate| {
                update.zed_theme.as_ref().and_then(|z| z.name.as_deref()) == Some(name)
            }
        };
        let theme = |name: &'static str| {
            move |update: &ThemeUpdate| update.themes.iter().any(|t| t.name == name)
        };
        next(&selected("A"));
        thread::sleep(Duration::from_millis(100));
        // Through the link, in place and by replacing the file.
        fs::write(real.join("zed.json"), r#"{"theme":"B"}"#).unwrap();
        next(&selected("B"));
        fs::write(real.join("new"), r#"{"theme":"C"}"#).unwrap();
        fs::rename(real.join("new"), real.join("zed.json")).unwrap();
        next(&selected("C"));
        // A theme folder that did not exist, then one inside it, twice.
        for name in ["One", "Two"] {
            fs::create_dir_all(zed.join("themes/more")).unwrap();
            thread::sleep(Duration::from_millis(300));
            let json = format!(r##"{{"name":"{name}","style":{{"text":"#fff"}}}}"##);
            fs::write(zed.join("themes/more/x.json"), json).unwrap();
            next(&theme(name));
            fs::remove_dir_all(zed.join("themes")).unwrap();
            next(&|update| !theme(name)(update));
        }
        // A folder that leaves and comes back as it was.
        let write = |name: &str| {
            let json = format!(r##"{{"name":"{name}","style":{{"text":"#fff"}}}}"##);
            fs::write(zed.join("themes/x.json"), json).unwrap();
        };
        fs::create_dir_all(zed.join("themes")).unwrap();
        write("Three");
        next(&theme("Three"));
        for name in ["Four", "Five"] {
            fs::rename(zed.join("themes"), root.join("away")).unwrap();
            fs::rename(root.join("away"), zed.join("themes")).unwrap();
            thread::sleep(Duration::from_millis(500));
            write(name);
            next(&theme(name));
        }
        fs::rename(&zed, root.join("away")).unwrap();
        fs::rename(root.join("away"), &zed).unwrap();
        thread::sleep(Duration::from_millis(500));
        fs::create_dir(zed.join("other")).unwrap();
        fs::rename(zed.join("themes"), zed.join("other/themes")).unwrap();
        next(&|update| !theme("Five")(update));
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn a_first_installation_is_reported_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let installed = root.join("share/zed/extensions/installed");
        let paths = ThemeWatchPaths {
            theme_roots: vec![installed.clone()],
            zed_settings: vec![root.join("config/zed/settings.json")],
        };
        let (_watcher, updates) = ThemeWatcher::start_with_paths(paths, UNREPORTED);
        updates.recv_timeout(Duration::from_secs(20)).unwrap();
        thread::sleep(Duration::from_millis(100));
        let next = |matches: &dyn Fn(&ThemeUpdate) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !matches(&updates.recv_deadline(deadline).expect("no update in time")) {}
        };
        fs::create_dir_all(installed.join("x/themes")).unwrap();
        fs::write(
            installed.join("x/themes/x.json"),
            r##"{"name":"First","style":{"text":"#fff"}}"##,
        )
        .unwrap();
        next(&|update| update.themes.iter().any(|t| t.name == "First"));
        fs::create_dir_all(root.join("config")).unwrap();
        thread::sleep(Duration::from_millis(300));
        fs::create_dir_all(root.join("config/zed")).unwrap();
        fs::write(
            root.join("config/zed/settings.json"),
            r#"{"theme":"First"}"#,
        )
        .unwrap();
        next(&|update| update.zed_theme.is_some());
    }
}
