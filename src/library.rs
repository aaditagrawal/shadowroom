//! The library is what is on disk. The folders Shadowroom shows are the
//! library folder (Preferences → Import → library) and folders opened in place;
//! each is rescanned on launch, when the window regains focus and when the
//! watcher reports a change, so folders created, renamed or deleted outside
//! the app appear or disappear without a manual refresh. See docs/LIBRARY.md.
use crate::catalog::Catalog;
use anyhow::Result;
use crossbeam_channel::{Receiver, Sender};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Whether a library folder can be scanned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// Exists and lists entries: scan it (records of vanished files go).
    Present,
    /// Verifiably deleted: its parent is a readable ordinary folder.
    Gone,
    /// Cannot be checked now (an unplugged drive, an unmounted or empty mount
    /// point, a permission error): hide its photos but keep their records.
    Unavailable,
}

/// Folders that only hold mount points; a missing child of one is an
/// unplugged drive, not a deleted folder.
fn mount_container(path: &Path) -> bool {
    let text = path.to_string_lossy();
    path.parent().is_none()
        || matches!(
            text.as_ref(),
            "/media" | "/mnt" | "/Volumes" | "/run" | "/run/media"
        )
        || path.parent().is_some_and(|parent| {
            matches!(parent.to_string_lossy().as_ref(), "/media" | "/run/media")
        })
}

pub fn presence(path: &Path) -> Presence {
    match fs::read_dir(path) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                Presence::Present
            } else {
                // An empty folder that once held photos is most likely an
                // unmounted mount point; its photos are hidden, not forgotten.
                Presence::Unavailable
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let gone = path
                .ancestors()
                .skip(1)
                .find(|ancestor| fs::symlink_metadata(ancestor).is_ok())
                .is_some_and(|ancestor| ancestor.is_dir() && !mount_container(ancestor));
            if gone {
                Presence::Gone
            } else {
                Presence::Unavailable
            }
        }
        Err(_) => Presence::Unavailable,
    }
}

/// Whether an imported file's recorded location is verifiably gone (deleted,
/// moved or renamed), rather than on a drive that is not connected now.
pub fn verifiably_missing(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => path
            .ancestors()
            .skip(1)
            .find(|ancestor| fs::symlink_metadata(ancestor).is_ok())
            .is_some_and(|ancestor| ancestor.is_dir() && !mount_container(ancestor)),
        _ => false,
    }
}

/// The top-level folders to reconcile: the library folder and every folder
/// indexed in place, without folders nested inside another one.
pub fn roots(catalog: &Catalog, library: &Path) -> Result<Vec<PathBuf>> {
    let mut roots = catalog.sources()?;
    if library.is_absolute() {
        roots.push(
            library
                .canonicalize()
                .unwrap_or_else(|_| library.to_path_buf()),
        );
    }
    Ok(collapse(roots))
}

fn collapse(mut roots: Vec<PathBuf>) -> Vec<PathBuf> {
    roots.sort();
    let mut result: Vec<PathBuf> = Vec::new();
    for root in roots {
        // Path ordering compares components. A parent and its descendants
        // are contiguous, so only the last retained root can cover this one.
        if result.last().is_none_or(|outer| !root.starts_with(outer)) {
            result.push(root);
        }
    }
    result
}

/// Watches library folders recursively. Changes to photos and folders mark
/// their root dirty; XMP sidecars and hidden files (including Shadowroom's own
/// temporary files) are ignored so writing a sidecar does not trigger a rescan.
pub struct Watcher {
    watcher: Option<notify::RecommendedWatcher>,
    watched: HashSet<PathBuf>,
    dirty: Arc<Mutex<Dirty>>,
    changes: Receiver<()>,
    // Keeps `changes` connected when no watcher could be created.
    _notify: Sender<()>,
}

#[derive(Default)]
struct Dirty {
    /// Every root being watched, or about to be.
    watched: Vec<PathBuf>,
    roots: HashSet<PathBuf>,
    since: Option<Instant>,
}

/// Waits for a burst of changes (a copy, a folder delete) to settle.
const SETTLE: Duration = Duration::from_millis(800);

impl Watcher {
    pub fn new() -> Self {
        let dirty = Arc::new(Mutex::new(Dirty::default()));
        let sink = dirty.clone();
        let (notify, changes) = crossbeam_channel::bounded(1);
        let changed = notify.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else {
                return;
            };
            if matches!(event.kind, notify::EventKind::Access(_)) {
                return;
            }
            let relevant: Vec<_> = event.paths.iter().filter(|path| !ignored(path)).collect();
            if relevant.is_empty() {
                return;
            }
            if let Ok(mut dirty) = sink.lock() {
                let dirty = &mut *dirty;
                for path in relevant {
                    // A copy of thousands of files changes one root.
                    if dirty.roots.iter().any(|root| path.starts_with(root)) {
                        continue;
                    }
                    dirty.roots.extend(
                        dirty
                            .watched
                            .iter()
                            .find(|root| path.starts_with(root))
                            .cloned(),
                    );
                }
                if dirty.since.replace(Instant::now()).is_none() {
                    let _ = changed.try_send(());
                }
            }
        })
        .ok();
        Self {
            watcher,
            watched: HashSet::new(),
            dirty,
            changes,
            _notify: notify,
        }
    }

    /// Receives a message when a first change arrives; the changes that follow
    /// it are silent until [`Self::take_settled`] returns them.
    pub fn changes(&self) -> &Receiver<()> {
        &self.changes
    }

    pub fn available(&self) -> bool {
        self.watcher.is_some()
    }

    /// Watch exactly these roots (recursively); stops watching the others.
    pub fn watch(&mut self, roots: &[PathBuf]) {
        use notify::Watcher as _;
        let Some(watcher) = &mut self.watcher else {
            return;
        };
        let wanted: HashSet<_> = roots.iter().cloned().collect();
        if let Ok(mut dirty) = self.dirty.lock() {
            dirty.watched = roots.to_vec();
        }
        for old in self
            .watched
            .difference(&wanted)
            .cloned()
            .collect::<Vec<_>>()
        {
            let _ = watcher.unwatch(&old);
            self.watched.remove(&old);
        }
        for root in roots {
            // Too many folders for the system's watch limit leaves this root
            // to the launch/focus reconciliation.
            if !self.watched.contains(root)
                && watcher
                    .watch(root, notify::RecursiveMode::Recursive)
                    .is_ok()
            {
                self.watched.insert(root.clone());
            }
        }
    }

    /// The watched roots with changes that have settled, if any.
    pub fn take_settled(&self, roots: &[PathBuf]) -> Vec<PathBuf> {
        let Ok(mut dirty) = self.dirty.lock() else {
            return Vec::new();
        };
        if dirty.since.is_none_or(|since| since.elapsed() < SETTLE) {
            return Vec::new();
        }
        let changed = std::mem::take(&mut dirty.roots);
        dirty.since = None;
        roots
            .iter()
            .filter(|root| changed.iter().any(|path| path.starts_with(root)))
            .cloned()
            .collect()
    }

    pub fn pending(&self) -> bool {
        self.dirty.lock().is_ok_and(|dirty| dirty.since.is_some())
    }
}

impl Default for Watcher {
    fn default() -> Self {
        Self::new()
    }
}

fn ignored(path: &Path) -> bool {
    crate::sidecar::is_sidecar_name(path)
        || path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        indexer::{IndexOptions, Indexer},
        model::{ColorLabel, Flag, Photo, PhotoDecision},
        sidecar,
    };
    use std::collections::BTreeMap;

    struct Library {
        _dir: tempfile::TempDir,
        root: PathBuf,
        data: PathBuf,
        catalog: Catalog,
    }
    impl Library {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap().join("Shadowroom");
            fs::create_dir(&root).unwrap();
            let data = dir.path().join("data");
            let catalog = Catalog::open(&data.join("catalog.sqlite3")).unwrap();
            Self {
                _dir: dir,
                root,
                data,
                catalog,
            }
        }
        /// A distinct size per name, so renames can be told apart.
        fn photo(&self, relative: &str) -> PathBuf {
            let path = self.root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, format!("synthetic {relative}")).unwrap();
            path
        }
        fn reconcile(&self) -> crate::indexer::IndexProgress {
            let job = Indexer::start(
                self.catalog.clone(),
                self.root.clone(),
                IndexOptions {
                    read_exif: false,
                    ..Default::default()
                },
            );
            let mut last = None;
            while let Ok(event) = job.events.recv() {
                match event {
                    crate::indexer::IndexEvent::Finished(progress) => last = Some(progress),
                    crate::indexer::IndexEvent::Failed { message, .. } => panic!("{message}"),
                    _ => {}
                }
            }
            job.join().unwrap();
            last.expect("scan finished")
        }
        /// Folder (relative to the root) → photo count, as the sidebar shows it.
        fn folders(&self) -> BTreeMap<String, usize> {
            let mut folders = BTreeMap::new();
            for photo in self.catalog.photos().unwrap() {
                let folder = Path::new(&photo.folder)
                    .strip_prefix(&self.root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                *folders.entry(folder).or_default() += 1;
            }
            folders
        }
        fn photo_at(&self, path: &Path) -> Photo {
            self.catalog
                .photos()
                .unwrap()
                .into_iter()
                .find(|photo| photo.path == path)
                .unwrap_or_else(|| panic!("no photo at {}", path.display()))
        }
        fn decide(&self, path: &Path, rating: u8, flag: Flag) {
            let id = self.photo_at(path).id;
            self.catalog
                .set_decisions(&[PhotoDecision {
                    id,
                    rating,
                    flag,
                    label: ColorLabel::Green,
                    trashed: false,
                }])
                .unwrap();
        }
    }
    fn counts(entries: &[(&str, usize)]) -> BTreeMap<String, usize> {
        entries.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn folders_created_deleted_and_renamed_on_disk_reconcile() {
        let library = Library::new();
        let pick = library.photo("2026-10-18_HKN/DSC0001.ARW");
        library.photo("2026-10-18_HKN/DSC0002.ARW");
        library.photo("2026/2026-10-25/DSC6528.ARW");
        library.photo("2026/2026-10-25/DSC6529.ARW");
        library.photo("2026-11-27/IMG_1.JPG");
        library.reconcile();
        assert_eq!(
            library.folders(),
            counts(&[
                ("2026-10-18_HKN", 2),
                ("2026/2026-10-25", 2),
                ("2026-11-27", 1)
            ])
        );
        library.decide(&pick, 4, Flag::Pick);
        let sidecar_file = library.root.join("2026-10-18_HKN/DSC0001.xmp");
        assert!(sidecar::read(&sidecar_file).unwrap().owned);

        // Deleted in a file manager: gone from the folders and counts.
        fs::remove_dir_all(library.root.join("2026")).unwrap();
        fs::remove_dir_all(library.root.join("2026-11-27")).unwrap();
        let progress = library.reconcile();
        assert_eq!(progress.removed, 3);
        assert_eq!(library.folders(), counts(&[("2026-10-18_HKN", 2)]));

        // Created outside the app, at any depth.
        library.photo("Trips/Lisbon/a.jpg");
        library.reconcile();
        assert_eq!(
            library.folders(),
            counts(&[("2026-10-18_HKN", 2), ("Trips/Lisbon", 1)])
        );

        // Renamed: the photos follow with their decisions.
        fs::rename(
            library.root.join("2026-10-18_HKN"),
            library.root.join("2026-10-18_HKN-Alpha-Beta-Social"),
        )
        .unwrap();
        library.reconcile();
        assert_eq!(
            library.folders(),
            counts(&[("2026-10-18_HKN-Alpha-Beta-Social", 2), ("Trips/Lisbon", 1)])
        );
        let moved = library.photo_at(
            &library
                .root
                .join("2026-10-18_HKN-Alpha-Beta-Social/DSC0001.ARW"),
        );
        assert_eq!((moved.rating, moved.flag), (4, Flag::Pick));

        // A single file renamed: its decisions move with it.
        let lisbon = library.root.join("Trips/Lisbon/a.jpg");
        library.decide(&lisbon, 2, Flag::Reject);
        fs::rename(&lisbon, library.root.join("Trips/Lisbon/renamed.jpg")).unwrap();
        let progress = library.reconcile();
        assert_eq!(progress.removed, 1);
        let renamed = library.photo_at(&library.root.join("Trips/Lisbon/renamed.jpg"));
        assert_eq!((renamed.rating, renamed.flag), (2, Flag::Reject));
        assert!(
            sidecar::read(&library.root.join("Trips/Lisbon/renamed.xmp"))
                .unwrap()
                .owned,
            "the decision is written next to the renamed file"
        );
        // The old sidecar is the user's file now; it is never deleted.
        assert!(library.root.join("Trips/Lisbon/a.xmp").exists());
    }

    #[test]
    fn unreadable_and_unavailable_folders_keep_their_records() {
        let library = Library::new();
        let photo = library.photo("Card/DCIM/a.jpg");
        library.reconcile();
        library.decide(&photo, 5, Flag::Pick);
        // A drive that is away: hidden, not forgotten.
        assert_eq!(library.catalog.set_offline(&library.root, true).unwrap(), 1);
        assert!(library.catalog.photos().unwrap().is_empty());
        let progress = library.reconcile();
        assert_eq!((progress.removed, progress.synced), (0, 1));
        assert_eq!(library.photo_at(&photo).rating, 5);

        // An emptied mount point is not a deletion.
        fs::remove_dir_all(library.root.join("Card")).unwrap();
        assert_eq!(presence(&library.root), Presence::Unavailable);
        assert_eq!(library.reconcile().removed, 0);

        // A hidden folder the scanner skips is not "gone" either.
        let hidden = library.photo(".cache/b.jpg");
        let catalog_rows = library.catalog.photos().unwrap().len();
        library
            .catalog
            .upsert_photos(&[Photo {
                path: hidden.clone(),
                folder: hidden.parent().unwrap().to_string_lossy().into(),
                ..Default::default()
            }])
            .unwrap();
        fs::remove_file(&hidden).unwrap();
        library.photo("other.jpg");
        library.reconcile();
        let paths: Vec<_> = library
            .catalog
            .photos()
            .unwrap()
            .into_iter()
            .map(|photo| photo.path)
            .collect();
        assert!(paths.contains(&hidden), "{paths:?}");
        assert!(!paths.contains(&photo), "a.jpg is gone: {paths:?}");
        assert_eq!(paths.len(), catalog_rows + 1);
    }

    #[test]
    fn decisions_live_in_sidecars_and_survive_a_deleted_catalog() {
        let library = Library::new();
        let a = library.photo("Shoot/a.ARW");
        let b = library.photo("Shoot/b.ARW");
        let c = library.photo("Shoot/c.ARW");
        // Another application's sidecar: read, never rewritten.
        let foreign = library.root.join("Shoot/c.xmp");
        let lightroom = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF><rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:CreatorTool="Lightroom" xmp:Rating="3"/></rdf:RDF></x:xmpmeta>"#;
        fs::write(&foreign, lightroom).unwrap();
        library.reconcile();
        assert_eq!(library.photo_at(&c).rating, 3);
        library.decide(&a, 4, Flag::Pick);
        library.decide(&c, 5, Flag::None);
        assert_eq!(fs::read_to_string(&foreign).unwrap(), lightroom);
        assert!(
            !library.root.join("Shoot/b.xmp").exists(),
            "undecided photos get no sidecar"
        );

        // Edited in another application: the sidecar wins on the next scan.
        let b_sidecar = library.root.join("Shoot/b.xmp");
        sidecar::write(
            &b_sidecar,
            &PhotoDecision {
                id: 0,
                rating: 1,
                flag: Flag::Reject,
                label: ColorLabel::Red,
                trashed: false,
            },
        )
        .unwrap();
        assert_eq!(library.reconcile().synced, 1);
        let edited = library.photo_at(&b);
        assert_eq!(
            (edited.rating, edited.flag, edited.label),
            (1, Flag::Reject, ColorLabel::Red)
        );

        // The catalog is only a cache: delete it and rebuild from disk.
        drop(library.catalog);
        fs::remove_dir_all(&library.data).unwrap();
        let rebuilt = Library {
            catalog: Catalog::open(&library.data.join("catalog.sqlite3")).unwrap(),
            ..library
        };
        rebuilt.reconcile();
        let a = rebuilt.photo_at(&a);
        assert_eq!(
            (a.rating, a.flag, a.label),
            (4, Flag::Pick, ColorLabel::Green)
        );
        assert_eq!(rebuilt.photo_at(&b).flag, Flag::Reject);
        // Only the foreign sidecar's own rating survives for c.
        assert_eq!(rebuilt.photo_at(&c).rating, 3);
    }

    #[test]
    fn existing_catalog_decisions_migrate_to_sidecars() {
        let library = Library::new();
        let a = library.photo("Old/a.jpg");
        let b = library.photo("Old/b.jpg");
        library.reconcile();
        // Decisions recorded by a release without sidecars.
        {
            let connection = library.catalog.connection.lock().unwrap();
            connection
                .execute(
                    "UPDATE photos SET rating=3,flag='pick' WHERE path=?1",
                    [a.to_string_lossy()],
                )
                .unwrap();
            connection.execute("DELETE FROM xmp_state", []).unwrap();
        }
        library.reconcile();
        let written = sidecar::read(&library.root.join("Old/a.xmp")).unwrap();
        assert!(written.owned);
        assert_eq!(written.decision.rating, Some(3));
        assert_eq!(written.decision.flag, Some(Flag::Pick));
        assert!(!library.root.join("Old/b.xmp").exists());
        let _ = b;
        // A second pass writes nothing more.
        let before = sidecar::current_stamp(&library.root.join("Old/a.xmp"));
        library.reconcile();
        assert_eq!(
            sidecar::current_stamp(&library.root.join("Old/a.xmp")),
            before
        );
    }

    #[test]
    fn nested_roots_collapse_into_their_parent() {
        let roots = collapse(vec![
            "/home/u/Pictures/Shadowroom/2026/2026-10-25".into(),
            "/home/u/Pictures/Shadowroom".into(),
            "/home/u/Pictures/Shadowroom-old".into(),
            "/run/media/u/CARD".into(),
            "/home/u/Pictures/Shadowroom".into(),
        ]);
        assert_eq!(
            roots,
            [
                PathBuf::from("/home/u/Pictures/Shadowroom"),
                "/home/u/Pictures/Shadowroom-old".into(),
                "/run/media/u/CARD".into(),
            ]
        );
    }

    #[test]
    fn collapsed_roots_keep_siblings_with_similar_prefixes_and_component_order() {
        let mut roots: Vec<PathBuf> = (0..150)
            .rev()
            .flat_map(|i| {
                let root = PathBuf::from(format!("/library/roll{i}"));
                [
                    root.join("session/shots"),
                    root.join("session"),
                    root.clone(),
                    root,
                ]
            })
            .collect();
        roots.extend([
            "/library/roll10-other".into(),
            "/library/roll10.other/raw".into(),
        ]);
        let mut expected = roots.clone();
        expected.sort();
        expected.dedup();
        expected.retain(|r| !roots.iter().any(|other| other != r && r.starts_with(other)));
        assert_eq!(collapse(roots), expected);
    }
    #[test]
    fn deleted_folders_differ_from_unplugged_drives() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("Shadowroom");
        fs::create_dir_all(library.join("2026-10-25")).unwrap();
        fs::write(library.join("2026-10-25/a.jpg"), b"x").unwrap();
        assert_eq!(presence(&library), Presence::Present);
        assert_eq!(presence(&library.join("2026-10-25")), Presence::Present);
        fs::create_dir(library.join("empty")).unwrap();
        assert_eq!(presence(&library.join("empty")), Presence::Unavailable);
        assert_eq!(presence(&library.join("deleted")), Presence::Gone);
        assert_eq!(presence(&library.join("deleted/deeper")), Presence::Gone);
        assert!(verifiably_missing(&library.join("2026-10-25/b.jpg")));
        assert!(!verifiably_missing(&library.join("2026-10-25/a.jpg")));
        assert_eq!(
            presence(Path::new("/run/media/nobody-shadowroom-test/CARD")),
            Presence::Unavailable
        );
        assert!(!verifiably_missing(Path::new(
            "/media/nobody-shadowroom-test/DCIM/a.jpg"
        )));
    }

    #[test]
    fn a_burst_of_changes_signals_once_and_names_its_root() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let roots = [base.join("one"), base.join("two")];
        for root in &roots {
            fs::create_dir(root).unwrap();
        }
        let mut watcher = Watcher::new();
        watcher.watch(&roots);
        if cfg!(target_os = "macos") {
            // It also reports folders created just before the watch.
            std::thread::sleep(SETTLE + Duration::from_secs(2));
            watcher.take_settled(&roots);
            while watcher.changes().try_recv().is_ok() {}
        }
        assert!(watcher.changes().is_empty() && !watcher.pending());
        fs::write(roots[1].join(".hidden"), "x").unwrap();
        fs::write(roots[1].join("a.xmp"), "x").unwrap();
        fs::create_dir(roots[1].join("day")).unwrap();
        watcher
            .changes()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        for i in 0..50 {
            fs::write(roots[1].join(format!("{i}.jpg")), "x").unwrap();
        }
        assert!(watcher.pending());
        assert!(watcher.take_settled(&roots).is_empty());
        std::thread::sleep(SETTLE + Duration::from_millis(200));
        assert!(watcher.changes().is_empty());
        assert_eq!(watcher.take_settled(&roots), [roots[1].clone()]);
        assert!(!watcher.pending());
        fs::write(roots[0].join("b.jpg"), "x").unwrap();
        watcher
            .changes()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
    }
}
