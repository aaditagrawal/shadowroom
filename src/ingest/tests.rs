//! Self-contained regressions: all media bytes, catalogs and destinations are test-owned.
use super::*;
use std::{
    fs::File,
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

struct Fixture {
    temp: tempfile::TempDir,
    source: PathBuf,
    catalog: Catalog,
}
impl Fixture {
    fn new() -> Self {
        // Ingest stores resolved paths; keep expected paths identical on
        // systems whose temporary directory includes a symlink (macOS /var).
        let temp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let source = temp.path().join("card");
        fs::create_dir(&source).unwrap();
        let catalog = Catalog::open(&temp.path().join("catalog.sqlite3")).unwrap();
        Self {
            temp,
            source,
            catalog,
        }
    }
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.source.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
    fn scan(&self) -> Scan {
        scan(&self.source, &self.catalog, |_| {}, &Control::default()).unwrap()
    }
    fn plan(&self) -> IngestPlan {
        let scan = self.scan();
        plan(
            &scan,
            IngestOptions {
                library_root: self.temp.path().join("library"),
                folder_template: String::new(),
                file_template: "{original}".into(),
                include_videos: true,
                // Explicit selection also exercises retry after durable history is present.
                selected_ids: Some(scan.groups.iter().map(|g| g.id).collect()),
                ..Default::default()
            },
            self.catalog.ingest_sequences().unwrap(),
        )
        .unwrap()
    }
    fn run(&self, plan: &IngestPlan, hooks: &dyn CopyHooks) -> Report {
        execute_with(
            plan,
            &self.catalog,
            &Control::default(),
            &Capacity,
            hooks,
            |_| {},
        )
        .unwrap()
    }
    fn run_indexed(&self, plan: IngestPlan, hooks: impl CopyHooks + 'static) -> Progress {
        let (events, rx) = crossbeam_channel::unbounded();
        let (changed, _) = crossbeam_channel::bounded(1);
        let job = worker::start_job_with_hooks(
            plan,
            self.catalog.clone(),
            Control::default(),
            events,
            changed,
            Arc::new(hooks),
        );
        let progress = job_progress(&rx, &self.source, |p| p.phase.is_terminal());
        job.join().unwrap();
        progress
    }
    fn assert_rolled_back(&self, report: &Report) {
        assert_eq!(
            report.progress.phase,
            Phase::Failed,
            "{:?}",
            report.progress
        );
        assert_eq!(report.progress.completed, 0);
        assert_eq!(report.progress.failed, 1);
        assert!(report.progress.imported_photos.is_empty());
        assert_eq!(self.catalog.ingest_sequences().unwrap().stored, 0);
        assert_eq!(
            self.catalog.ingest_history(10).unwrap()["total_imported_groups"],
            0
        );
        for entry in walkdir::WalkDir::new(self.temp.path().join("library"))
            .into_iter()
            .flatten()
        {
            if entry.file_type().is_file() {
                assert!(
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("shadowroom-ingest-"),
                    "uncommitted file left behind: {}",
                    entry.path().display()
                );
            }
        }
        assert_no_parts(self.temp.path());
    }
}
struct Capacity;
impl FsStats for Capacity {
    fn capacity(&self, _: &Path) -> Result<FsCapacity> {
        Ok(FsCapacity {
            filesystem: "test".into(),
            available: u64::MAX,
        })
    }
}
struct Hook<F>(F);
impl<F> CopyHooks for Hook<F>
where
    F: Fn(&Path, &mut File, &[u8]) -> Result<()> + Send + Sync,
{
    fn write_chunk(&self, path: &Path, output: &mut File, bytes: &[u8]) -> Result<()> {
        (self.0)(path, output, bytes)
    }
}
#[test]
fn catalog_delete_refreshes_the_open_import_and_reimports_only_the_missing_pair() {
    use crate::{
        deletion::{DeletionMode, DeletionPlan},
        service::{IoCommand, IoEvent, start_io},
    };
    use worker::Event;
    let f = Fixture::new();
    f.write("A.ORF", b"camera original");
    for name in ["A.JPG", "B.JPG"] {
        image::RgbImage::new(2, 2)
            .save(f.source.join(name))
            .unwrap();
    }
    let mut options = f.plan().options;
    options.selected_ids = None;
    options.folder_template = "{job}".into();
    options.job_code = "wrong".into();
    let backup = f.temp.path().join("backup");
    options.backup_roots.push(backup.clone());
    let (commands, events, _, _) = start_io(f.temp.path().into(), Settings::default(), None);
    commands
        .send(IoCommand::IngestScan(f.source.clone()))
        .unwrap();
    let Event::Scanned(scan) = next_event(&events, |e| matches!(e, Event::Scanned(_))) else {
        unreachable!()
    };
    assert_eq!(scan.groups.len(), 2);
    let pair = scan.groups.iter().find(|g| g.companion.is_some()).unwrap();
    let import = |options: &IngestOptions, count| {
        commands
            .send(IoCommand::IngestPlan(options.clone()))
            .unwrap();
        let Event::Plan(summary) = next_event(&events, |e| matches!(e, Event::Plan(_))) else {
            unreachable!()
        };
        assert_eq!(summary.plan.groups.len(), count);
        if count == 1 {
            assert_eq!(summary.plan.groups[0].group.id, pair.id);
        }
        commands.send(IoCommand::IngestStart(summary)).unwrap();
        let terminal = next_event(
            &events,
            |e| matches!(e, Event::Progress(p) if p.phase.is_terminal()),
        );
        assert!(
            matches!(terminal, Event::Progress(p) if p.phase == Phase::Completed && p.completed == count)
        );
    };
    import(&options, 2);
    let photos = f.catalog.photos().unwrap();
    let photo = photos.iter().find(|p| p.companion_path.is_some()).unwrap();
    let original = photo.path.clone();
    let companion = photo.companion_path.clone().unwrap();
    // The folder menu uses the same confirmed file operation. Keep the test
    // independent of the user's system Trash and only remove test-owned files.
    let deletion =
        DeletionPlan::prepare(std::slice::from_ref(photo), DeletionMode::Permanent).unwrap();
    commands.send(IoCommand::DeleteFiles(deletion)).unwrap();
    let mut deleted = false;
    let mut refreshed = false;
    while !deleted || !refreshed {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            IoEvent::FilesDeleted(report) => {
                assert!(report.is_success(), "{report:?}");
                deleted = true;
            }
            IoEvent::Ingest(Event::SeenChanged { source, groups }) => {
                assert_eq!(source, scan.source);
                assert_eq!(groups, [(pair.id, None)]);
                refreshed = true;
            }
            IoEvent::Ingest(Event::Scanning(_)) => panic!("must not rescan the source"),
            IoEvent::Ingest(Event::Error(e)) => panic!("{e}"),
            _ => {}
        }
    }
    assert!(!original.exists() && !companion.exists());
    assert!(
        backup
            .join("wrong")
            .join(original.file_name().unwrap())
            .is_file()
    );
    assert_eq!(
        fs::read(f.source.join("A.ORF")).unwrap(),
        b"camera original"
    );
    options.job_code = "correct".into();
    import(&options, 1);
    assert!(
        options
            .library_root
            .join("correct")
            .join(original.file_name().unwrap())
            .is_file()
    );
    assert_eq!(
        f.catalog.ingest_history(10).unwrap()["total_imported_groups"],
        3
    );
    let (ack, done) = crossbeam_channel::bounded(1);
    commands.send(IoCommand::Shutdown(ack)).unwrap();
    done.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn missing_primary_ignores_sidecars_and_backups_but_respects_other_jobs_and_marks() {
    let f = Fixture::new();
    f.write("A.ORF", b"camera original");
    f.write("A.JPG", b"jpeg companion");
    f.write("A.xmp", b"sidecar");
    let mut plan = f.plan();
    plan.options.backup_roots = vec![f.temp.path().join("backup")];
    let report = f.run(&plan, &DefaultHooks);
    let record = &report.records[0];
    assert_eq!(record.destinations.len(), 3);
    assert_eq!(record.backups.len(), 3);
    fs::remove_file(&record.destinations[0]).unwrap();
    let group = &f.scan().groups[0];
    assert!(group.seen.is_none() && group.selected);

    // A different, older job has its own live primary. A missing, newer
    // match must not mask it, even if its backup is still online.
    let live = f.temp.path().join("other.ORF");
    fs::copy(&group.primary.path, &live).unwrap();
    let mut other = record.clone();
    other.imported_at -= 1;
    other.job_id = "other".into();
    other.destinations = vec![live.clone()];
    f.catalog
        .ingest_commit_batch(&[(&other, None, None)])
        .unwrap();
    assert_eq!(
        f.catalog.ingest_seen(group).unwrap().unwrap().destination,
        Some(live.clone())
    );
    fs::remove_file(live).unwrap();
    f.catalog
        .ingest_mark_imported(std::slice::from_ref(group))
        .unwrap();
    assert_eq!(
        f.catalog.ingest_seen(group).unwrap().unwrap().destination,
        None
    );
    assert_eq!(
        f.catalog.ingest_history(10).unwrap()["total_imported_groups"],
        3
    );
}

#[test]
fn reorganization_walks_once_and_only_hashes_moved_media_once() {
    let f = Fixture::new();
    for i in 0..64 {
        f.write(&format!("frame-{i}.ORF"), format!("raw-{i}").as_bytes());
        f.write(&format!("frame-{i}.JPG"), format!("jpg-{i}").as_bytes());
    }
    let plan = f.plan();
    let report = f.run(&plan, &DefaultHooks);
    assert_eq!(report.records.len(), 64);
    let root = &plan.options.library_root;
    let other = root.join("unrelated");
    fs::create_dir_all(&other).unwrap();
    for i in 0..160 {
        fs::write(other.join(format!("other-{i}.JPG")), b"jpg-1").unwrap();
    }
    relocate::WORK.set((0, 0));
    assert!(f.scan().groups.iter().all(|g| g.seen.is_some()));
    assert_eq!(relocate::WORK.get(), (0, 0));
    for (n, record) in report.records.iter().enumerate() {
        let to = root.join(format!("job/roll-{}", n % 8));
        fs::create_dir_all(&to).unwrap();
        for old in &record.destinations {
            fs::rename(old, to.join(old.file_name().unwrap())).unwrap();
        }
    }
    let moved = f.scan();
    assert_eq!(moved.groups.len(), 64);
    assert!(moved.groups.iter().all(|g| g.seen.is_some() && !g.selected));
    assert_eq!(relocate::WORK.replace((0, 0)), (1, 128));
    let reopened = Catalog::open(f.catalog.path()).unwrap();
    let warm = scan(&f.source, &reopened, |_| {}, &Control::default()).unwrap();
    assert_eq!(warm.groups.len(), 64);
    assert!(warm.groups.iter().all(|g| g.seen.is_some() && !g.selected));
    assert_eq!(relocate::WORK.get(), (0, 0));
}

#[test]
fn reorganized_pairs_keep_the_receipt_retries_and_backups() {
    let f = Fixture::new();
    f.write("A.ORF", b"camera original");
    f.write("A.JPG", b"jpeg companion");
    f.write("A.xmp", b"sidecar");
    let mut options = f.plan().options;
    options.file_template = "Taken-{original}".into();
    options.folder_template = "2026".into();
    options.backup_roots = vec![f.temp.path().join("backup")];
    let first = plan(&f.scan(), options, SequenceState::default()).unwrap();
    let report = f.run(&first, &DefaultHooks);
    let record = &report.records[0];
    let root = &first.options.library_root;
    let to = root.join("2026/Work/June/Group · \"A\"");
    fs::create_dir_all(&to).unwrap();
    let mut paths = Vec::new();
    for old in &record.destinations {
        let new = to.join(old.file_name().unwrap());
        fs::rename(old, &new).unwrap();
        paths.push(new);
    }
    let original_history = f.catalog.ingest_history(5).unwrap();
    let scan = f.scan();
    let pair = &scan.groups[0];
    let found = pair.seen.as_ref().unwrap();
    assert_eq!(found.destination.as_ref(), Some(&paths[0]));
    assert!(!pair.selected);
    let previous = f.catalog.ingest_previous(pair).unwrap().unwrap();
    assert_eq!(previous.destinations, paths);
    assert_eq!(previous.backups, record.backups);
    assert_eq!(f.catalog.ingest_history(5).unwrap(), original_history);
    let restarted = Catalog::open(f.catalog.path()).unwrap();
    assert_eq!(restarted.ingest_seen(pair).unwrap().as_ref(), Some(found));
    let again = f.run(&first, &DefaultHooks);
    assert_eq!((again.progress.skipped, again.progress.completed), (1, 0));
    assert!(record.destinations.iter().all(|path| !path.exists()));
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 1);

    // Never infer a move from an unchanged filename, length or mtime.
    let timestamp = fs::metadata(&paths[1]).unwrap().modified().unwrap();
    let mut changed = File::create(&paths[1]).unwrap();
    changed.write_all(b"jpeg impostor!").unwrap();
    changed
        .set_times(fs::FileTimes::new().set_modified(timestamp))
        .unwrap();
    drop(changed);
    assert_eq!(fs::metadata(&paths[1]).unwrap().len(), record.files[1].size);
    assert!(f.scan().groups[0].selected);
    fs::write(&paths[1], b"jpeg companion").unwrap();
    assert!(!f.scan().groups[0].selected);
    fs::remove_file(&paths[0]).unwrap();
    assert!(f.scan().groups[0].selected);
    assert!(record.backups.iter().all(|p| p.is_file()));
}

#[test]
fn reorganization_never_uses_trash_another_library_or_a_symlink() {
    let f = Fixture::new();
    f.write("A.jpg", b"test image");
    let first = f.plan();
    let report = f.run(&first, &DefaultHooks);
    let path = &report.records[0].destinations[0];
    let root = &first.options.library_root;
    let other = f.temp.path().join("library-older");
    fs::create_dir_all(&other).unwrap();
    let name = path.file_name().unwrap();
    fs::rename(path, other.join(name)).unwrap();
    for hidden in [".Trash-1000/files", "$RECYCLE.BIN", ".Trash/files"] {
        fs::create_dir_all(root.join(hidden)).unwrap();
        fs::write(root.join(hidden).join(name), b"test image").unwrap();
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&other, root.join("linked")).unwrap();
        fs::create_dir_all(root.join("new")).unwrap();
        std::os::unix::fs::symlink(other.join(name), root.join("new").join(name)).unwrap();
    }
    assert!(f.scan().groups[0].selected);
    // A different selected source in the library is not a valid destination.
    let selected = root.join("another source");
    fs::create_dir_all(&selected).unwrap();
    fs::write(selected.join(name), b"test image").unwrap();
    let scan = scan_internal(
        [f.source.as_path(), selected.as_path()],
        &f.catalog,
        |_| {},
        &Control::default(),
        false,
        |_| {},
    )
    .unwrap();
    assert!(scan.groups.iter().all(|g| g.seen.is_none()));
}

#[test]
fn relocated_video_uses_the_routed_primary_root_and_can_be_moved_again() {
    let f = Fixture::new();
    f.write("Video.MOV", b"video stream");
    let mut options = f.plan().options;
    let videos = f.temp.path().join("videos");
    options.video_folder = videos.display().to_string();
    let plan = plan(&f.scan(), options, SequenceState::default()).unwrap();
    let record = f.run(&plan, &DefaultHooks).records.remove(0);
    let mut old = record.destinations[0].clone();
    assert!(old.starts_with(&videos));
    for dir in ["first", "second/shoot"] {
        let new = videos.join(dir).join(old.file_name().unwrap());
        fs::create_dir_all(new.parent().unwrap()).unwrap();
        fs::rename(&old, &new).unwrap();
        let scan = f.scan();
        assert_eq!(
            scan.groups[0].seen.as_ref().unwrap().destination,
            Some(new.clone())
        );
        old = new;
    }
    fs::remove_file(old).unwrap();
    assert!(f.scan().groups[0].selected);
}

#[test]
fn missing_library_mount_keeps_the_imported_status() {
    let f = Fixture::new();
    f.write("A.jpg", b"original");
    let group = &f.scan().groups[0];
    let mut record = store::ImportRecord::marked(group);
    record.marked = false;
    record.job_id = "unplugged".into();
    record
        .destinations
        .push("/run/media/absent-shadowroom-test/disk/A.jpg".into());
    f.catalog
        .ingest_commit_batch(&[(&record, None, None)])
        .unwrap();
    assert!(!f.scan().groups[0].selected);
}

#[test]
fn photos_deleted_from_the_library_are_no_longer_already_imported() {
    let f = Fixture::new();
    f.write("A.jpg", b"first photo");
    f.write("B.jpg", b"second photo");
    let plan = f.plan();
    assert_eq!(f.run(&plan, &DefaultHooks).progress.completed, 2);
    let seen = |scan: &Scan, name: &str| {
        scan.groups
            .iter()
            .find(|group| group.photo.filename == name)
            .unwrap()
            .seen
            .clone()
    };
    let scan = f.scan();
    assert!(seen(&scan, "A.jpg").is_some() && seen(&scan, "B.jpg").is_some());
    // Deleted from the library in a file manager: the card's copy is new again.
    fs::remove_file(plan.options.library_root.join("A.jpg")).unwrap();
    let scan = f.scan();
    assert!(seen(&scan, "A.jpg").is_none());
    let b = seen(&scan, "B.jpg").expect("B.jpg still exists in the library");
    assert_eq!(b.destination, Some(plan.options.library_root.join("B.jpg")));
    // Re-importing restores it without touching B.
    let replan = f.plan();
    let report = f.run(&replan, &DefaultHooks);
    assert!(report.progress.completed >= 1);
    assert_eq!(
        fs::read(plan.options.library_root.join("A.jpg")).unwrap(),
        b"first photo"
    );
    assert!(seen(&f.scan(), "A.jpg").is_some());
}

fn assert_no_parts(root: &Path) {
    for entry in walkdir::WalkDir::new(root).into_iter().flatten() {
        assert!(
            !entry
                .file_name()
                .to_string_lossy()
                .contains("shadowroom-part"),
            "staging file left behind: {}",
            entry.path().display()
        );
    }
}

#[test]
fn explicit_reimport_routes_checked_raw_pair_and_backups_to_the_new_job() {
    let f = Fixture::new();
    f.write("A.ORF", b"camera original");
    for name in ["A.JPG", "B.JPG"] {
        image::RgbImage::new(2, 2)
            .save(f.source.join(name))
            .unwrap();
    }
    let mut options = f.plan().options;
    let backup = f.temp.path().join("backup");
    options.backup_roots.push(backup.clone());
    options.folder_template = "Library/{job}".into();
    options.job_code = "wrong".into();
    let first = plan(&f.scan(), options.clone(), SequenceState::default()).unwrap();
    assert_eq!(f.run(&first, &DefaultHooks).progress.completed, 2);

    let scan = f.scan();
    assert!(scan.groups.iter().all(|g| g.seen.is_some() && !g.selected));
    let pair = scan.groups.iter().find(|g| g.companion.is_some()).unwrap();
    options.selected_ids = Some(vec![pair.id]);
    options.job_code = "correct".into();
    let second = plan(
        &scan,
        options.clone(),
        f.catalog.ingest_sequences().unwrap(),
    )
    .unwrap();
    let result = f.run(&second, &DefaultHooks).progress;
    assert_eq!((result.completed, result.skipped), (1, 0));
    for root in [&options.library_root, &backup] {
        for file in ["A.ORF", "A.JPG"] {
            let original = fs::read(f.source.join(file)).unwrap();
            for job in ["wrong", "correct"] {
                assert_eq!(
                    fs::read(root.join("Library").join(job).join(file)).unwrap(),
                    original
                );
            }
        }
        assert!(root.join("Library/wrong/B.JPG").exists());
        assert!(!root.join("Library/correct/B.JPG").exists());
    }
    assert_no_parts(f.temp.path());
}

#[test]
fn explicit_reimport_respects_collision_policy_and_retries_the_previous_sequence() {
    let f = Fixture::new();
    f.write("A.mov", b"video");
    let mut options = f.plan().options;
    options.file_template = "{seq_stored:3}{_job}".into();
    options.job_code = "old".into();
    let backup = f.temp.path().join("backup");
    options.backup_roots.push(backup.clone());
    let make = |options: &IngestOptions| {
        plan(
            &f.scan(),
            options.clone(),
            f.catalog.ingest_sequences().unwrap(),
        )
        .unwrap()
    };
    assert_eq!(f.run(&make(&options), &DefaultHooks).progress.completed, 1);
    fs::write(backup.join("002_new-job.mov"), b"other").unwrap();
    options.job_code = "new job".into();
    options.collision = "skip".into();
    assert_eq!(f.run(&make(&options), &DefaultHooks).progress.skipped, 1);
    assert!(!options.library_root.join("002_new-job.mov").exists());
    options.collision = "suffix".into();
    let rename = f.run(&make(&options), &DefaultHooks);
    assert_eq!((rename.progress.completed, rename.progress.skipped), (1, 0));
    assert_eq!(fs::read(backup.join("002_new-job.mov")).unwrap(), b"other");
    for root in [&options.library_root, &backup] {
        assert_eq!(fs::read(root.join("001_old.mov")).unwrap(), b"video");
        assert_eq!(fs::read(root.join("002_new-job-1.mov")).unwrap(), b"video");
    }
    // Both the actual name's suffix and the next sequence differ from the
    // current preview. Neither a retry nor equivalent text asks for another copy.
    for code in ["new job", "new-job"] {
        options.job_code = code.into();
        let retry = make(&options);
        let result = f.run(&retry, &DefaultHooks).progress;
        assert_eq!((result.completed, result.skipped), (0, 1));
        assert!(!retry.example.unwrap().exists());
    }
    assert_no_parts(f.temp.path());
}

#[test]
fn explicit_reimport_needs_a_real_job_route_and_known_history() {
    let f = Fixture::new();
    f.write("A.mov", b"video");
    let mut options = f.plan().options;
    options.job_code = "old".into();
    options.file_template = "{seq_stored:3}".into();
    let scan = f.scan();
    let run = |options: &IngestOptions| {
        let plan = plan(
            &scan,
            options.clone(),
            f.catalog.ingest_sequences().unwrap(),
        )
        .unwrap();
        f.run(&plan, &DefaultHooks).progress
    };
    let first = run(&options);
    assert_eq!(first.completed, 1);
    options.job_code = "new".into();
    assert_eq!(run(&options).skipped, 1); // No job token in the template.
    options.folder_template = "{job}".into();
    options.selected_ids = None;
    assert_eq!(run(&options).skipped, 1); // Stale automatic selection.
    options.selected_ids = Some(vec![scan.groups[0].id]);
    for legacy in [r#"{"job_code":"old"}"#, "{"] {
        f.catalog
            .connection
            .lock()
            .unwrap()
            .execute(
                "UPDATE ingest_jobs SET options=?1 WHERE id=?2",
                [legacy, &first.job_id],
            )
            .unwrap();
        assert_eq!(run(&options).skipped, 1);
    }
    f.catalog
        .connection
        .lock()
        .unwrap()
        .execute("DELETE FROM ingest_jobs WHERE id=?1", [&first.job_id])
        .unwrap();
    assert_eq!(run(&options).skipped, 1);
    assert_eq!(
        fs::read(options.library_root.join("001.mov")).unwrap(),
        b"video"
    );
    assert!(!options.library_root.join("new").exists());
    assert_no_parts(f.temp.path());
}

#[test]
fn restart_does_not_skip_a_different_same_fingerprint_sidecar() {
    let f = Fixture::new();
    f.write("A.mov", b"primary video");
    let old = f.write("A.log", b"old log");
    let timestamp = fs::metadata(&old).unwrap().modified().unwrap();
    assert_eq!(f.run(&f.plan(), &DefaultHooks).progress.completed, 1);
    fs::remove_file(old).unwrap();
    let new = f.write("A.wav", b"new wav");
    File::options()
        .write(true)
        .open(new)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(timestamp))
        .unwrap();
    let plan = f.plan();
    let report = f.run(&plan, &DefaultHooks);
    assert_eq!(report.progress.completed, 1);
    assert_eq!(report.progress.skipped, 0);
    assert_eq!(
        fs::read(plan.options.library_root.join("A.wav")).unwrap(),
        b"new wav"
    );
    assert_eq!(
        fs::read(plan.options.library_root.join("A.log")).unwrap(),
        b"old log"
    );
    assert_no_parts(f.temp.path());
}

#[test]
fn restart_does_not_skip_changed_source_bytes_with_preserved_size_and_mtime() {
    let f = Fixture::new();
    let source = f.write("A.mov", b"original video");
    let plan = f.plan();
    let timestamp = fs::metadata(&source).unwrap().modified().unwrap();
    assert_eq!(f.run(&plan, &DefaultHooks).progress.completed, 1);
    fs::write(&source, b"replaced video").unwrap();
    File::options()
        .write(true)
        .open(source)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(timestamp))
        .unwrap();
    let report = f.run(&plan, &DefaultHooks);
    assert_eq!(report.progress.completed, 1);
    assert_eq!(report.progress.skipped, 0);
    assert_eq!(
        fs::read(plan.options.library_root.join("A.mov")).unwrap(),
        b"original video"
    );
    assert_eq!(
        fs::read(plan.options.library_root.join("A-1.mov")).unwrap(),
        b"replaced video"
    );
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 2);
    assert_no_parts(f.temp.path());
}

#[test]
fn source_mutation_in_writer_after_reader_finishes_rolls_back() {
    let f = Fixture::new();
    let source = f.write("A.mov", b"original video");
    let plan = f.plan();
    let report = f.run(
        &plan,
        &Hook(|_: &Path, output: &mut File, bytes: &[u8]| {
            output.write_all(bytes)?;
            fs::write(&source, b"changed length during copy")?;
            Ok(())
        }),
    );
    f.assert_rolled_back(&report);
    assert!(report.progress.errors[0].contains("Source changed"));
}

#[cfg(unix)]
#[test]
fn source_inode_replacement_with_same_fingerprint_rolls_back() {
    let f = Fixture::new();
    let source = f.write("A.mov", b"original video");
    let timestamp = fs::metadata(&source).unwrap().modified().unwrap();
    let replacement = f.temp.path().join("replacement");
    fs::write(&replacement, b"replaced video").unwrap();
    File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(timestamp))
        .unwrap();
    let plan = f.plan();
    let report = f.run(
        &plan,
        &Hook(|_: &Path, output: &mut File, bytes: &[u8]| {
            output.write_all(bytes)?;
            fs::rename(&replacement, &source)?;
            Ok(())
        }),
    );
    f.assert_rolled_back(&report);
    assert_eq!(fs::read(source).unwrap(), b"replaced video");
}

#[test]
fn earlier_member_changed_while_sidecar_copies_rolls_back_whole_group() {
    let f = Fixture::new();
    let source = f.write("A.mov", b"original video");
    f.write("A.xmp", b"metadata");
    let plan = f.plan();
    let report = f.run(
        &plan,
        &Hook(|path: &Path, output: &mut File, bytes: &[u8]| {
            output.write_all(bytes)?;
            if path.to_string_lossy().contains(".xmp.") {
                fs::write(&source, b"changed primary after it was staged")?;
            }
            Ok(())
        }),
    );
    f.assert_rolled_back(&report);
    assert!(report.progress.errors[0].contains("Source changed"));
}

#[cfg(unix)]
#[test]
fn source_replaced_by_symlink_after_scan_is_rejected() {
    let f = Fixture::new();
    let source = f.write("A.mov", b"original video");
    let plan = f.plan();
    let outside = f.temp.path().join("outside");
    fs::rename(&source, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &source).unwrap();
    let report = f.run(&plan, &DefaultHooks);
    f.assert_rolled_back(&report);
    assert_eq!(fs::read(outside).unwrap(), b"original video");
}

#[cfg(unix)]
#[test]
fn source_parent_replaced_by_symlink_after_scan_is_rejected() {
    let f = Fixture::new();
    let folder = f.source.join("DCIM");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("A.mov"), b"original video").unwrap();
    let plan = f.plan();
    let outside = f.temp.path().join("outside");
    fs::rename(&folder, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &folder).unwrap();
    f.assert_rolled_back(&f.run(&plan, &DefaultHooks));
    assert_eq!(fs::read(outside.join("A.mov")).unwrap(), b"original video");
}

#[test]
fn destination_writer_failure_preserves_injected_reason_and_cleans_up() {
    let f = Fixture::new();
    f.write("A.mov", &vec![7; 12 * 1024 * 1024]);
    let report = f.run(
        &f.plan(),
        &Hook(|_: &Path, _: &mut File, _: &[u8]| anyhow::bail!("injected destination disk full")),
    );
    f.assert_rolled_back(&report);
    assert!(
        report.progress.errors[0].contains("injected destination disk full"),
        "{:?}",
        report.progress.errors
    );
}

#[test]
fn restart_verifies_and_repairs_a_corrupted_backup_without_replacing_it() {
    let f = Fixture::new();
    f.write("A.mov", b"original video");
    let mut plan = f.plan();
    let backup = f.temp.path().join("backup");
    plan.options.backup_roots.push(backup.clone());
    assert_eq!(f.run(&plan, &DefaultHooks).progress.completed, 1);
    fs::write(backup.join("A.mov"), b"corrupted").unwrap();
    let report = f.run(&plan, &DefaultHooks);
    assert_eq!(report.progress.completed, 1);
    assert_eq!(report.progress.failed, 0);
    assert_eq!(fs::read(backup.join("A.mov")).unwrap(), b"corrupted");
    for root in [&backup, &plan.options.library_root] {
        assert_eq!(fs::read(root.join("A-1.mov")).unwrap(), b"original video");
    }
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 2);
    assert_no_parts(f.temp.path());
}

#[test]
fn cancel_while_paused_rolls_back_then_same_plan_restarts() {
    let f = Fixture::new();
    f.write("A.mov", &vec![9; 8 * 1024 * 1024]);
    let plan = f.plan();
    let control = Control::default();
    let (entered, received) = crossbeam_channel::bounded(1);
    let (done, result) = crossbeam_channel::bounded(1);
    let catalog = f.catalog.clone();
    let child_control = control.clone();
    let child_plan = plan.clone();
    let job = thread::spawn(move || {
        let first = AtomicBool::new(true);
        let hooks = Hook(|_: &Path, output: &mut File, bytes: &[u8]| {
            output.write_all(bytes)?;
            if first.swap(false, Ordering::SeqCst) {
                child_control.pause();
                entered.send(()).unwrap();
            }
            Ok(())
        });
        done.send(execute_with(
            &child_plan,
            &catalog,
            &child_control,
            &Capacity,
            &hooks,
            |_| {},
        ))
        .unwrap();
    });
    let paused = received.recv_timeout(Duration::from_secs(5));
    let before_cancel = result.recv_timeout(Duration::from_millis(50));
    control.cancel();
    assert!(paused.is_ok(), "writer never reached pause");
    assert!(matches!(
        before_cancel,
        Err(crossbeam_channel::RecvTimeoutError::Timeout)
    ));
    let report = result
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    job.join().unwrap();
    assert_eq!(report.progress.phase, Phase::Cancelled);
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 0);
    assert_no_parts(f.temp.path());
    assert_eq!(f.run(&plan, &DefaultHooks).progress.completed, 1);
}

fn next_event(
    rx: &crossbeam_channel::Receiver<crate::service::IoEvent>,
    predicate: impl Fn(&worker::Event) -> bool,
) -> worker::Event {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(remaining).expect("ingest event timeout") {
            crate::service::IoEvent::Ingest(event) if predicate(&event) => return event,
            crate::service::IoEvent::Ingest(worker::Event::Error(error)) => {
                panic!("unexpected ingest error: {error}")
            }
            _ => {}
        }
    }
}

#[test]
fn terminal_photos_are_only_committed_primary_stills_including_existing_targets() {
    use worker::Event;
    let f = Fixture::new();
    f.write("A.ORF", b"camera original");
    f.write("A.xmp", b"<x/>");
    f.write("clip.mov", b"movie");
    for name in ["A.JPG", "B.JPG"] {
        image::RgbImage::new(2, 2)
            .save(f.source.join(name))
            .unwrap();
    }
    let mut options = f.plan().options;
    let library = options.library_root.clone();
    let backup = f.temp.path().join("backup");
    let videos = f.temp.path().join("clips");
    options.backup_roots = vec![backup.clone()];
    options.video_folder = videos.to_string_lossy().into_owned();
    for root in [&library, &backup, &videos] {
        fs::create_dir(root).unwrap();
    }
    let existing = library.join("B.JPG");
    fs::copy(f.source.join("B.JPG"), &existing).unwrap();
    fs::copy(&existing, backup.join("B.JPG")).unwrap();
    fs::copy(&existing, videos.join("unrelated.JPG")).unwrap();
    // The library already has one standalone still and one companion. They
    // match the card bytes, but neither the card nor the backup timestamps.
    let companion = library.join("A.JPG");
    fs::copy(f.source.join("A.JPG"), &companion).unwrap();
    for (path, seconds) in [(&existing, 1_600_000_000), (&companion, 1_650_000_000)] {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }
    let mut photo = f
        .scan()
        .groups
        .into_iter()
        .find(|g| g.photo.filename == "B.JPG")
        .unwrap()
        .photo;
    photo.path = existing.clone();
    photo.folder = library.to_string_lossy().into_owned();
    f.catalog.upsert_photos(&[photo]).unwrap();
    let existing_id = f.catalog.photos().unwrap()[0].id;
    let plan = plan(&f.scan(), options, SequenceState::default()).unwrap();
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let job = worker::start_job_with_hooks(
        plan.clone(),
        f.catalog.clone(),
        Control::default(),
        events,
        changed,
        Arc::new(DefaultHooks),
    );
    let terminal = loop {
        let Event::Progress(progress) = next_event(&rx, |e| matches!(e, Event::Progress(_))) else {
            unreachable!()
        };
        if progress.phase.is_terminal() {
            break progress;
        }
        assert!(progress.imported_photos.is_empty());
    };
    let committed = job.join().unwrap();
    assert_eq!(terminal.phase, Phase::Completed);
    assert_eq!(terminal.skipped, 1); // B already verified in both places.
    assert_eq!(committed.len(), 3);
    for ((id, seen), planned) in committed.iter().zip(&plan.groups) {
        assert_eq!(*id, planned.group.id);
        assert_eq!(
            Some(seen),
            f.catalog.ingest_seen(&planned.group).unwrap().as_ref()
        );
    }
    assert!(videos.join("clip.mov").is_file());
    assert_eq!(f.catalog.sources().unwrap(), [library.clone()]);
    assert_eq!(terminal.imported_folder.as_deref(), Some(f.temp.path()));
    let photos = f.catalog.photos().unwrap();
    assert_eq!(photos.len(), 2);
    assert_eq!(terminal.imported_photos.len(), 2);
    let jpeg = photos.iter().find(|p| p.id == existing_id).unwrap();
    assert_eq!(jpeg.path, existing);
    assert_eq!(jpeg.modified_at, 1_600_000_000_000);
    assert!(terminal.imported_photos[&existing_id].matches(jpeg));
    let raw = photos
        .iter()
        .find(|p| p.path == library.join("A.ORF"))
        .unwrap();
    assert_eq!(raw.companion_path, Some(companion));
    assert_eq!(raw.companion_modified_at, 1_650_000_000_000);
    assert!(terminal.imported_photos[&raw.id].matches(raw));
    let mut changed = raw.clone();
    changed.companion_modified_at += 1;
    assert!(!terminal.imported_photos[&raw.id].matches(&changed));
    assert!(Arc::ptr_eq(
        &terminal.imported_photos,
        &terminal.clone().imported_photos
    ));
    assert!(
        serde_json::to_value(&terminal)
            .unwrap()
            .get("imported_photos")
            .is_none()
    );
    let retry = f.run(&plan, &DefaultHooks);
    assert_eq!(retry.progress.skipped, 3);
    assert!(retry.records.is_empty() && retry.progress.imported_photos.is_empty());
}

#[test]
fn an_after_commit_replacement_cannot_supply_the_verified_identity() {
    struct ReplacePrimary(PathBuf);
    impl CopyHooks for ReplacePrimary {
        fn before_manifest_verify(&self, _: &Path) -> Result<()> {
            fs::remove_file(&self.0)?;
            fs::write(&self.0, b"other")?;
            File::options()
                .write(true)
                .open(&self.0)?
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_600_000_000))?;
            Ok(())
        }
    }
    let f = Fixture::new();
    f.write("A.JPG", b"photo");
    let plan = f.plan();
    let primary = plan.options.library_root.join("A.JPG");
    let progress = f.run_indexed(plan, ReplacePrimary(primary.clone()));
    let photo = f.catalog.photos().unwrap().remove(0);
    assert_eq!(photo.path, primary);
    assert_eq!(photo.modified_at, 1_600_000_000_000);
    assert!(progress.imported_photos.is_empty());
}

#[cfg(unix)]
#[test]
fn same_length_same_mtime_replacements_cannot_enter_the_terminal_scope() {
    struct Replace(PathBuf);
    impl CopyHooks for Replace {
        fn before_manifest_verify(&self, _: &Path) -> Result<()> {
            let original = fs::metadata(&self.0)?;
            let replacement = self.0.with_extension("replacement");
            fs::write(&replacement, b"other")?;
            File::options()
                .write(true)
                .open(&replacement)?
                .set_modified(original.modified()?)?;
            fs::rename(replacement, &self.0)?;
            let current = fs::metadata(&self.0)?;
            assert_eq!(current.modified()?, original.modified()?);
            assert_eq!(current.len(), original.len());
            Ok(())
        }
    }
    for name in ["A.ORF", "A.JPG"] {
        for reused in [false, true] {
            let f = Fixture::new();
            f.write("A.ORF", b"photo");
            f.write("A.JPG", b"photo");
            let plan = f.plan();
            assert!(plan.groups[0].group.companion.is_some());
            let target = plan.options.library_root.join(name);
            if reused {
                fs::create_dir(&plan.options.library_root).unwrap();
                fs::copy(f.source.join(name), &target).unwrap();
            }
            let progress = f.run_indexed(plan, Replace(target.clone()));
            assert_eq!(progress.phase, Phase::Completed);
            assert_eq!(progress.completed, 1);
            assert_eq!(fs::read(target).unwrap(), b"other");
            assert!(progress.imported_photos.is_empty());
            assert_eq!(
                f.catalog.ingest_history(1).unwrap()["total_imported_groups"],
                1
            );
        }
    }
}

#[test]
fn verified_raw_keeps_an_independent_jpeg_or_established_owner_out_of_scope() {
    for existing_owner in [false, true] {
        let f = Fixture::new();
        f.write("A.ORF", b"raw");
        let source = f.write("A.JPG", b"photo");
        let plan = f.plan();
        let library = plan.options.library_root.clone();
        fs::create_dir(&library).unwrap();
        let jpeg = library.join("A.JPG");
        fs::hard_link(source, &jpeg).unwrap();
        let path = if existing_owner {
            let owner = library.join("A.RAF");
            fs::write(&owner, b"earlier raw").unwrap();
            owner
        } else {
            jpeg.clone()
        };
        f.catalog
            .upsert_photos(&[Photo {
                filename: path.file_name().unwrap().to_string_lossy().into_owned(),
                folder: library.to_string_lossy().into_owned(),
                path: path.clone(),
                companion_path: existing_owner.then(|| jpeg.clone()),
                ..Default::default()
            }])
            .unwrap();
        f.catalog.set_sidecar_read_only(vec![library.clone()]);
        let previous = f.catalog.photos().unwrap().remove(0);
        let mut decision = crate::model::PhotoDecision::from(&previous);
        decision.rating = 4;
        decision.flag = Flag::Pick;
        f.catalog.set_decisions(&[decision]).unwrap();
        let progress = f.run_indexed(plan, DefaultHooks);
        assert_eq!(progress.phase, Phase::Completed);
        let photos = f.catalog.photos().unwrap();
        assert_eq!(photos.len(), 2);
        let old = photos.iter().find(|photo| photo.id == previous.id).unwrap();
        assert_eq!(old.path, path);
        assert_eq!(old.companion_path, previous.companion_path);
        assert_eq!(old.rating, 4);
        assert_eq!(old.flag, Flag::Pick);
        let raw = photos
            .iter()
            .find(|photo| photo.path == library.join("A.ORF"))
            .unwrap();
        assert!(raw.companion_path.is_none());
        assert_eq!(progress.imported_photos.len(), 1);
        assert!(progress.imported_photos[&raw.id].matches(raw));
    }
}

#[test]
fn a_primary_removed_while_the_job_finishes_is_neither_seen_nor_offered_for_culling() {
    struct RemovePrimary(PathBuf);
    impl CopyHooks for RemovePrimary {
        fn before_manifest_verify(&self, _: &Path) -> Result<()> {
            fs::remove_file(&self.0)?;
            Ok(())
        }
    }
    let f = Fixture::new();
    f.write("A.JPG", b"photo");
    let plan = f.plan();
    let primary = plan.options.library_root.join("A.JPG");
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let job = worker::start_job_with_hooks(
        plan,
        f.catalog.clone(),
        Control::default(),
        events,
        changed,
        Arc::new(RemovePrimary(primary)),
    );
    let progress = job_progress(&rx, &f.source, |p| p.phase.is_terminal());
    assert!(job.join().unwrap().is_empty());
    assert!(progress.imported_photos.is_empty());
    assert_eq!(progress.completed, 1);
    assert_eq!(
        f.catalog.ingest_history(1).unwrap()["total_imported_groups"],
        1
    );
    assert!(f.catalog.photos().unwrap().is_empty());
}

#[test]
fn committed_tiles_keep_their_own_receipt_when_name_size_and_time_match() {
    let f = Fixture::new();
    for (day, bytes) in [("day1", b"one"), ("day2", b"two")] {
        fs::create_dir(f.source.join(day)).unwrap();
        let file = f.write(&format!("{day}/A.JPG"), bytes);
        File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            .unwrap();
    }
    let plan = f.plan();
    let (events, _rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let committed = worker::start_job_with_hooks(
        plan.clone(),
        f.catalog.clone(),
        Control::default(),
        events,
        changed,
        Arc::new(DefaultHooks),
    )
    .join()
    .unwrap();
    assert_eq!(committed.len(), 2);
    assert_ne!(committed[0].1.record_id, committed[1].1.record_id);
    let db = rusqlite::Connection::open(f.catalog.path()).unwrap();
    for ((id, seen), planned) in committed.iter().zip(&plan.groups) {
        assert_eq!(*id, planned.group.id);
        assert_eq!(
            seen.destination,
            Some(plan.options.library_root.join(&planned.files[0].relative))
        );
        let relative: String = db
            .query_row(
                "SELECT source_relative FROM ingest_log WHERE id=?1",
                [seen.record_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(Path::new(&relative), planned.group.relative_path);
    }
}

#[test]
fn external_deletion_and_restore_refresh_the_current_scan_and_retire_stale_plans() {
    use worker::{Command, Event, Worker};
    let f = Fixture::new();
    f.write("A.jpg", b"photo");
    let plan = f.plan();
    let report = f.run(&plan, &DefaultHooks);
    let primary = &report.records[0].destinations[0];
    let trash = f.temp.path().join("trash");
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = Worker::start(f.catalog.clone(), events, changed);
    let scan = || {
        worker
            .send(Command::Scan {
                path: f.source.clone(),
                auto: None,
            })
            .unwrap();
        let Event::Scanned(scan) = next_event(&rx, |e| matches!(e, Event::Scanned(_))) else {
            unreachable!()
        };
        scan.groups[0].seen.clone()
    };
    let refresh = || {
        worker.send(Command::RefreshSeen(None)).unwrap();
        let Event::SeenChanged { groups, .. } =
            next_event(&rx, |e| matches!(e, Event::SeenChanged { .. }))
        else {
            unreachable!()
        };
        assert_eq!(groups.len(), 1);
        groups[0].1.clone()
    };
    let seen = scan().unwrap();
    fs::rename(primary, &trash).unwrap();
    assert!(refresh().is_none());
    let mut options = plan.options;
    options.selected_ids = None;
    worker.send(Command::Plan(options)).unwrap();
    let planned = next_event(&rx, |e| matches!(e, Event::Plan(_)));
    assert!(matches!(planned, Event::Plan(p) if p.plan.groups.len() == 1));
    fs::rename(&trash, primary).unwrap();
    assert_eq!(refresh(), Some(seen.clone()));
    worker.send(Command::Start).unwrap();
    let rejected = next_event(&rx, |e| matches!(e, Event::Error(_) | Event::Progress(_)));
    assert!(matches!(rejected, Event::Error(e) if e.contains("Compute an import plan first")));
    // A scan made while the library copy was missing also notices restoration.
    fs::rename(primary, &trash).unwrap();
    assert!(scan().is_none());
    fs::rename(&trash, primary).unwrap();
    assert_eq!(refresh(), Some(seen));
    worker.stop().unwrap();
}

#[test]
fn daily_numbers_can_restart_after_deleting_a_job_without_losing_history() {
    let f = Fixture::new();
    f.write("A.ORF", b"raw");
    f.write("A.JPG", b"companion");
    f.write("B.MOV", b"video");
    f.write("C.ORF", b"next morning");
    let mut scan = f.scan();
    scan.groups.sort_by_key(|g| g.primary.path.clone());
    assert_eq!(scan.groups.len(), 3);
    for (group, time) in scan.groups.iter_mut().zip([
        "2026-06-11T07:29:22+05:30",
        "2026-06-12T02:59:59+05:30",
        "2026-06-12T03:00:00+05:30",
    ]) {
        group.capture_ms = chrono::DateTime::parse_from_rfc3339(time)
            .unwrap()
            .timestamp_millis();
        group.photo.captured_offset = Some("+05:30".into());
        group.capture_kind = "offset".into();
    }
    let make = |options| plan(&scan, options, f.catalog.ingest_sequences().unwrap()).unwrap();
    let mut options = f.plan().options;
    options.day_start_hour = 3;
    options.video_folder = "Videos/".into();
    assert!(!options.restart_day_sequence);
    let first = f.run(&make(options.clone()), &DefaultHooks);
    assert_eq!(first.progress.completed, 3);
    for record in first.records {
        for file in record.files {
            fs::remove_file(&file.destinations[0]).unwrap();
        }
    }
    let library = options.library_root.clone();
    options.file_template = "{YYYY}{MM}{DD}_{time}_{seq_day:4}_{seq_stored:2}".into();
    // The persistent count includes the deleted photo pair and its day's video.
    assert!(
        make(options.clone())
            .example
            .unwrap()
            .ends_with("20260611_072922_0003_04.ORF")
    );
    options.restart_day_sequence = true;
    let corrected = make(options.clone());
    assert_eq!(
        corrected.example,
        Some(library.join("20260611_072922_0001_04.ORF"))
    );
    assert_eq!(
        corrected.video_example,
        Some(library.join("Videos/20260612_025959_0002_05.MOV"))
    );
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 3);
    let result = f.run(&corrected, &DefaultHooks);
    assert_eq!(result.progress.completed, 3, "{:?}", result.progress);
    for name in [
        "20260611_072922_0001_04.ORF",
        "20260611_072922_0001_04.JPG",
        "Videos/20260612_025959_0002_05.MOV",
        "20260612_030000_0001_06.ORF",
    ] {
        assert!(library.join(name).is_file(), "{name}");
    }
    assert_eq!(f.run(&corrected, &DefaultHooks).progress.skipped, 3);
    let totals = f.catalog.ingest_sequences().unwrap();
    assert_eq!(totals.stored, 6);
    assert_eq!(totals.days["2026-06-11"], 4);
    assert_eq!(totals.days["2026-06-12"], 2);
    options.restart_day_sequence = false;
    assert!(
        make(options)
            .example
            .unwrap()
            .ends_with("20260611_072922_0005_07.ORF")
    );
}

#[test]
fn repeated_plans_keep_stock_names_and_match_fresh_expansion() {
    let f = Fixture::new();
    fs::create_dir(f.source.join("other")).unwrap();
    f.write("A.ORF", b"raw");
    f.write("A.JPG", b"paired");
    f.write("A.XMP", b"sidecar");
    f.write("other/A.JPG", b"duplicate name");
    f.write("B.MOV", b"clip");
    let scan = f.scan();
    for &(preset, folder, file) in naming::PRESETS {
        let mut options = queue_options(&f);
        options.folder_template = folder.into();
        options.file_template = file.into();
        options.video_folder = "Videos/".into();
        options.job_code = "Shoot".into();
        options.selected_ids = Some(scan.groups.iter().map(|g| g.id).collect());
        let old = plan(&scan, options.clone(), SequenceState::default()).unwrap();
        let groups = old.groups.as_ptr();
        let timeline = old.timeline.as_ptr();
        options.library_root = f.temp.path().join("new-library");
        options.backup_roots.push(f.temp.path().join("backup"));
        options.imported_at_ms += 86_400_000;
        if folder.is_empty() {
            options.job_code = "Unused".into();
        }
        let fresh = plan(&scan, options.clone(), SequenceState::default()).unwrap();
        let reused =
            plan_with_previous(&scan, options, SequenceState::default(), Some(old)).unwrap();
        assert_eq!(reused.groups.as_ptr(), groups, "{preset}");
        assert_eq!(reused.timeline.as_ptr(), timeline, "{preset}");
        assert_eq!(
            serde_json::to_value(reused).unwrap(),
            serde_json::to_value(fresh).unwrap()
        );
    }
}

#[test]
fn checkbox_replans_match_fresh_names_collisions_and_sequence_state() {
    let f = Fixture::new();
    fs::create_dir(f.source.join("more")).unwrap();
    for filename in [
        "A.ORF",
        "A.JPG",
        "A.XMP",
        "A-1.JPG",
        "B.JPG",
        "C.MOV",
        "more/A.JPG",
    ] {
        f.write(filename, filename.as_bytes());
    }
    let mut scan = f.scan();
    for group in &mut scan.groups {
        group.capture_ms = 1_800_000_000_000;
    }
    let ids: Vec<_> = scan.groups.iter().map(|g| g.id).collect();
    assert_eq!(ids.len(), 5);
    for (folder, file) in [
        ("{date}{_job}", "{original}"),
        ("{seq_day}", "{original}"),
        ("", "{seq_stored:4}_{seq_session}_{letter}"),
        ("{letter}", "{original}"),
        ("", "same"),
    ] {
        let mut options = queue_options(&f);
        options.include_videos = true;
        options.video_folder = "Clips/".into();
        options.folder_template = folder.into();
        options.file_template = file.into();
        options.selected_ids = Some(ids.clone());
        let mut previous = plan(&scan, options.clone(), SequenceState::default()).unwrap();
        for mask in [30, 31, 14, 28, 7, 0, 21, 31] {
            let checked = ids
                .iter()
                .enumerate()
                .filter_map(|(index, &id)| (mask & (1 << index) != 0).then_some(id));
            options.selected_ids = Some(checked.collect());
            let fresh = plan(&scan, options.clone(), SequenceState::default()).unwrap();
            let updated = plan_with_previous(
                &scan,
                options.clone(),
                SequenceState::default(),
                Some(previous),
            )
            .unwrap();
            assert_eq!(
                serde_json::to_value(&updated).unwrap(),
                serde_json::to_value(&fresh).unwrap(),
                "{folder}/{file} checks {mask}"
            );
            previous = updated;
        }
    }
}

#[test]
fn repeated_plans_rebuild_changed_names_selection_routes_and_counters() {
    let f = Fixture::new();
    f.write("A.JPG", b"photo");
    f.write("B.MOV", b"clip");
    let scan = f.scan();
    let check = |before: IngestOptions, next: IngestOptions, sequences: SequenceState| {
        let old = plan(&scan, before, SequenceState::default()).unwrap();
        let fresh = plan(&scan, next.clone(), sequences.clone()).unwrap();
        let groups = |plan: &IngestPlan| serde_json::to_value(&plan.groups).unwrap();
        assert_ne!(groups(&old), groups(&fresh));
        let updated = plan_with_previous(&scan, next, sequences, Some(old)).unwrap();
        assert_eq!(
            serde_json::to_value(updated).unwrap(),
            serde_json::to_value(fresh).unwrap()
        );
    };
    let base = queue_options(&f);
    for (folder, file) in [
        ("{date}{_job}", "{original}"),
        ("", "{job}-{original}"),
        ("{import:YYYY}", "{original}"),
    ] {
        let mut old = base.clone();
        old.folder_template = folder.into();
        old.file_template = file.into();
        old.imported_at_ms = 0;
        let mut next = old.clone();
        next.job_code = "New".into();
        next.imported_at_ms = 1_700_000_000_000;
        check(old, next, SequenceState::default());
    }
    let mut next = base.clone();
    next.selected_ids = Some(vec![scan.groups[0].id]);
    check(base.clone(), next, SequenceState::default());
    let mut next = base.clone();
    next.include_videos = false;
    check(base.clone(), next, SequenceState::default());
    let mut old = base.clone();
    old.video_folder = old
        .library_root
        .join("Clips")
        .to_string_lossy()
        .into_owned();
    let mut next = old.clone();
    next.library_root = f.temp.path().join("other-library");
    check(old, next, SequenceState::default());
    let mut old = base;
    old.file_template = "{seq_stored}-{seq_day}".into();
    let mut state = SequenceState::default();
    state
        .days
        .insert(naming::day_key(&scan.groups[0], old.day_start_hour), 4);
    check(old.clone(), old.clone(), state);
    check(
        old.clone(),
        old,
        SequenceState {
            stored: 9,
            ..Default::default()
        },
    );
}

#[test]
fn worker_replans_after_preflight_failure_decisions_marks_and_a_fresh_scan() {
    use worker::{Command, Event, Worker};
    let f = Fixture::new();
    f.write("A.jpg", b"first");
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = Worker::start(f.catalog.clone(), events, changed);
    let scan = || {
        worker
            .send(Command::Scan {
                path: f.source.clone(),
                auto: None,
            })
            .unwrap();
        next_event(&rx, |e| matches!(e, Event::Scanned(_)));
    };
    let review = |options: IngestOptions| {
        worker.send(Command::Plan(options)).unwrap();
        let Event::Plan(plan) = next_event(&rx, |e| matches!(e, Event::Plan(_))) else {
            unreachable!()
        };
        plan
    };
    scan();
    let mut options = queue_options(&f);
    let first = review(options.clone());
    let source = first.plan.groups[0].group.photo.clone();
    let allocation = first.plan.groups.as_ptr();
    drop(first);
    options.job_code = "Updated".into();
    let revised = review(options.clone());
    assert_eq!(revised.plan.groups.as_ptr(), allocation);
    assert_eq!(revised.plan.options.job_code, "Updated");
    drop(revised);

    let mut unsafe_options = options.clone();
    unsafe_options.backup_roots.push(f.source.join("unsafe"));
    assert!(!review(unsafe_options).ready);
    assert!(review(options.clone()).ready);
    f.catalog.upsert_photos(&[source]).unwrap();
    let id = f.catalog.photos().unwrap()[0].id;
    f.catalog.set_rating(id, 5).unwrap();
    let rated = review(options.clone());
    assert_eq!(rated.plan.groups[0].group.photo.rating, 5);
    let marked_id = rated.plan.groups[0].group.id;
    drop(rated);
    worker.send(Command::MarkImported(vec![marked_id])).unwrap();
    next_event(&rx, |e| matches!(e, Event::Marked(1)));
    assert!(review(options.clone()).plan.groups.is_empty());

    f.write("B.jpg", b"second");
    scan();
    let replaced = review(options);
    assert_eq!(replaced.plan.groups.len(), 1);
    assert_eq!(replaced.plan.groups[0].group.photo.filename, "B.jpg");
    worker.stop().unwrap();
}

#[test]
fn only_the_last_reviewed_plan_can_be_started() {
    use worker::{Command, Event, Worker};
    let f = Fixture::new();
    f.write("A.mov", b"video");
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = Worker::start(f.catalog.clone(), events, changed);
    worker
        .send(Command::Scan {
            path: f.source.clone(),
            auto: None,
        })
        .unwrap();
    next_event(&rx, |e| matches!(e, Event::Scanned(_)));
    let review = |code: &str| {
        let mut options = f.plan().options;
        options.file_template = "{job}-{original}".into();
        options.job_code = code.into();
        worker.send(Command::Plan(options)).unwrap();
        let Event::Plan(plan) = next_event(&rx, |e| matches!(e, Event::Plan(_))) else {
            unreachable!()
        };
        plan
    };
    let old = review("first");
    let current = review("updated");
    let response = || {
        next_event(&rx, |e| {
            matches!(e, Event::Error(_) | Event::Accepted(_) | Event::Progress(_))
        })
    };
    worker.send(Command::StartReviewed(old)).unwrap();
    assert!(matches!(response(), Event::Error(e) if e.contains("Review its new names")));
    // A valid preview can fail preflight later. No acceptance or copy should
    // be reported until this exact source is back and the user retries.
    let away = f.temp.path().join("unmounted");
    fs::rename(&f.source, &away).unwrap();
    worker
        .send(Command::StartReviewed(current.clone()))
        .unwrap();
    assert!(matches!(response(), Event::Error(_)));
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 0);
    fs::rename(away, &f.source).unwrap();
    worker
        .send(Command::StartReviewed(current.clone()))
        .unwrap();
    assert!(matches!(response(), Event::Accepted(p) if Arc::ptr_eq(&p, &current)));
    let terminal = next_event(
        &rx,
        |e| matches!(e, Event::Progress(p) if p.phase.is_terminal()),
    );
    worker.stop().unwrap();
    assert!(matches!(terminal, Event::Progress(p) if p.phase == Phase::Completed));
    assert_eq!(
        fs::read(f.temp.path().join("library/updated-A.mov")).unwrap(),
        b"video"
    );
    assert!(!f.temp.path().join("library/first-A.mov").exists());
}

#[test]
fn worker_failed_replan_invalidates_previous_startable_plan() {
    use worker::{Command, Event, Worker};
    let f = Fixture::new();
    f.write("A.mov", b"video");
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = Worker::start(f.catalog.clone(), events, changed);
    worker
        .send(Command::Scan {
            path: f.source.clone(),
            auto: None,
        })
        .unwrap();
    next_event(&rx, |e| matches!(e, Event::Scanned(_)));
    let mut options = f.plan().options;
    worker.send(Command::Plan(options.clone())).unwrap();
    next_event(&rx, |e| matches!(e, Event::Plan(_)));
    options.file_template = "{unknown}".into();
    worker.send(Command::Plan(options)).unwrap();
    let error = next_event(&rx, |e| matches!(e, Event::Error(_)));
    assert!(matches!(error, Event::Error(e) if e.contains("Unknown naming token")));
    worker.send(Command::Start).unwrap();
    let error = next_event(&rx, |e| matches!(e, Event::Error(_) | Event::Progress(_)));
    worker.stop().unwrap();
    assert!(matches!(error, Event::Error(e) if e.contains("Compute an import plan first")));
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 0);
    assert!(!f.temp.path().join("library/A.mov").exists());
}

#[test]
fn worker_failed_new_scan_discards_previous_source() {
    use worker::{Command, Event, Worker};
    let f = Fixture::new();
    f.write("A.mov", b"video");
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = Worker::start(f.catalog.clone(), events, changed);
    worker
        .send(Command::Scan {
            path: f.source.clone(),
            auto: None,
        })
        .unwrap();
    next_event(&rx, |e| matches!(e, Event::Scanned(_)));
    worker
        .send(Command::Scan {
            path: f.temp.path().join("missing-card"),
            auto: None,
        })
        .unwrap();
    next_event(&rx, |e| matches!(e, Event::Error(_)));
    worker.send(Command::Plan(f.plan().options)).unwrap();
    let event = next_event(&rx, |e| matches!(e, Event::Error(_) | Event::Plan(_)));
    worker.stop().unwrap();
    assert!(matches!(event, Event::Error(e) if e.contains("Scan a source folder first")));
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 0);
}

#[test]
fn worker_final_history_update_failure_is_terminal_and_publishes_committed_photos() {
    use crate::model::{ColorLabel, PhotoDecision};
    use worker::{Command, Event, Worker};
    let f = Fixture::new();
    let source = f.source.join("A.jpg");
    image::RgbImage::from_pixel(2, 2, image::Rgb([10, 20, 30]))
        .save(&source)
        .unwrap();
    let source_photo = f.scan().groups.remove(0).photo;
    f.catalog.upsert_photos(&[source_photo]).unwrap();
    // A card is read-only for decision sidecars, as on removable media.
    f.catalog.set_sidecar_read_only(vec![f.source.clone()]);
    let id = f.catalog.photos().unwrap()[0].id;
    f.catalog
        .set_decisions(&[PhotoDecision {
            id,
            rating: 5,
            flag: Flag::Pick,
            label: ColorLabel::Green,
            trashed: false,
        }])
        .unwrap();
    let db = rusqlite::Connection::open(f.catalog.path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER test_fail_ingest_finish BEFORE UPDATE ON ingest_jobs
        BEGIN SELECT RAISE(ABORT, 'injected final history failure'); END;",
    )
    .unwrap();
    drop(db);
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, published) = crossbeam_channel::bounded(1);
    let worker = Worker::start(f.catalog.clone(), events, changed);
    worker
        .send(Command::Scan {
            path: f.source.clone(),
            auto: None,
        })
        .unwrap();
    next_event(&rx, |e| matches!(e, Event::Scanned(_)));
    let mut options = f.plan().options;
    options.folder_template = "Trips/Day 1".into();
    let destination = options.library_root.join("Trips/Day-1/A.jpg");
    worker.send(Command::Plan(options)).unwrap();
    next_event(&rx, |e| matches!(e, Event::Plan(_)));
    worker.send(Command::Start).unwrap();
    let committed = next_event(&rx, |e| matches!(e, Event::Committed { .. }));
    assert!(matches!(committed, Event::Committed { groups: records, .. } if records.len() == 1));
    let terminal = next_event(&rx, |e| {
        matches!(e, Event::Progress(p)
        if p.phase.is_terminal())
    });
    worker.stop().unwrap();
    let Event::Progress(progress) = terminal else {
        unreachable!()
    };
    assert_eq!(progress.phase, Phase::Failed);
    assert!(!progress.job_id.is_empty());
    assert_eq!(progress.completed, 1);
    assert_eq!(progress.total, 1);
    assert_eq!(progress.files, 1);
    assert_eq!(progress.photos, 1);
    assert_eq!(progress.imported_folder.as_deref(), destination.parent());
    assert!(
        progress
            .errors
            .iter()
            .any(|e| e.contains("injected final history failure"))
    );
    let manifest: Report = serde_json::from_slice(
        &fs::read(
            progress
                .manifest
                .as_ref()
                .expect("missing failure manifest"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(manifest.progress.phase, progress.phase);
    assert_eq!(manifest.progress.job_id, progress.job_id);
    assert_eq!(manifest.progress.completed, progress.completed);
    assert_eq!(manifest.progress.errors, progress.errors);
    assert_eq!(manifest.records.len(), 1);
    published
        .recv_timeout(Duration::from_secs(5))
        .expect("committed catalog changes were not published");
    assert_eq!(fs::read(&destination).unwrap(), fs::read(source).unwrap());
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 1);
    assert_eq!(
        f.catalog.ingest_history(10).unwrap()["total_imported_groups"],
        1
    );
    let reopened = Catalog::open(f.catalog.path()).unwrap();
    let photos = reopened.photos().unwrap();
    let imported = photos.iter().find(|p| p.path == destination).unwrap();
    assert!(progress.imported_photos[&imported.id].matches(imported));
    assert!(manifest.progress.imported_photos.is_empty());
    assert_eq!(imported.rating, 5);
    assert_eq!(imported.flag, Flag::Pick);
    assert_eq!(imported.label, ColorLabel::Green);
    assert_no_parts(f.temp.path());
}

#[test]
fn worker_job_begin_failure_emits_terminal_progress_with_job_identity() {
    use worker::{Command, Event, Worker};
    let f = Fixture::new();
    f.write("A.mov", b"video");
    let db = rusqlite::Connection::open(f.catalog.path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER test_fail_ingest_begin BEFORE INSERT ON ingest_jobs
        BEGIN SELECT RAISE(ABORT, 'injected job begin failure'); END;",
    )
    .unwrap();
    drop(db);
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = Worker::start(f.catalog.clone(), events, changed);
    worker
        .send(Command::Scan {
            path: f.source.clone(),
            auto: None,
        })
        .unwrap();
    next_event(&rx, |e| matches!(e, Event::Scanned(_)));
    worker.send(Command::Plan(f.plan().options)).unwrap();
    next_event(&rx, |e| matches!(e, Event::Plan(_)));
    worker.send(Command::Start).unwrap();
    let terminal = next_event(&rx, |e| {
        matches!(e, Event::Progress(p)
        if p.phase.is_terminal())
    });
    worker.stop().unwrap();
    let Event::Progress(progress) = terminal else {
        unreachable!()
    };
    assert_eq!(progress.phase, Phase::Failed);
    assert!(!progress.job_id.is_empty());
    assert_eq!(progress.total, 1);
    assert_eq!(progress.completed, 0);
    assert!(
        progress
            .errors
            .iter()
            .any(|e| e.contains("injected job begin failure"))
    );
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 0);
    assert!(!f.temp.path().join("library/A.mov").exists());
}

struct FailCommittedCleanup {
    first: AtomicBool,
    catalog: Catalog,
}
impl CopyHooks for FailCommittedCleanup {
    fn before_committed_cleanup(&self, _: &Path) -> Result<()> {
        if self.first.swap(false, Ordering::SeqCst) {
            // Cleanup runs only after the group's (batched) commit.
            assert!(self.catalog.ingest_sequences()?.stored >= 1);
            anyhow::bail!("injected postcommit cleanup failure");
        }
        Ok(())
    }
}

#[test]
fn postcommit_cleanup_failure_keeps_publication_counts_decisions_and_later_sequences() {
    use crate::model::ColorLabel;
    use worker::Event;
    let f = Fixture::new();
    for name in ["A.jpg", "B.jpg"] {
        image::RgbImage::from_pixel(2, 2, image::Rgb([10, 20, 30]))
            .save(f.source.join(name))
            .unwrap();
    }
    let mut scan = f.scan();
    scan.groups
        .sort_by(|a, b| a.primary.path.cmp(&b.primary.path));
    for group in &mut scan.groups {
        group.capture_ms = 1_700_000_000_000;
        group.capture_kind = "camera_local".into();
        group.photo.rating = 5;
        group.photo.flag = Flag::Pick;
        group.photo.label = ColorLabel::Green;
    }
    let mut options = f.plan().options;
    options.file_template = "{seq_stored:3}_{seq_session:3}_{seq_day:3}".into();
    let plan = plan(&scan, options, SequenceState::default()).unwrap();
    let library = plan.options.library_root.clone();
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, published) = crossbeam_channel::bounded(1);
    let job = worker::start_job_with_hooks(
        plan,
        f.catalog.clone(),
        Control::default(),
        events,
        changed,
        Arc::new(FailCommittedCleanup {
            first: AtomicBool::new(true),
            catalog: f.catalog.clone(),
        }),
    );
    let committed = next_event(&rx, |e| matches!(e, Event::Committed { .. }));
    assert!(matches!(committed, Event::Committed { groups: records, .. } if records.len() == 2));
    let terminal = next_event(&rx, |e| {
        matches!(e, Event::Progress(p)
        if p.phase.is_terminal())
    });
    job.join().unwrap();
    let Event::Progress(progress) = terminal else {
        unreachable!()
    };
    assert_eq!(progress.phase, Phase::Failed);
    assert_eq!(progress.completed, 2);
    assert_eq!(
        progress.failed, 0,
        "cleanup is a job error, not an uncommitted group"
    );
    assert_eq!(progress.files, 2);
    assert_eq!(progress.photos, 2);
    assert!(
        progress
            .errors
            .iter()
            .any(|e| e.contains("injected postcommit cleanup failure"))
    );
    published.recv_timeout(Duration::from_secs(5)).unwrap();
    let report: Report =
        serde_json::from_slice(&fs::read(progress.manifest.as_ref().unwrap()).unwrap()).unwrap();
    assert_eq!(report.records.len(), 2);
    assert_eq!(report.progress.phase, progress.phase);
    assert_eq!(report.progress.completed, progress.completed);
    assert_eq!(report.progress.errors, progress.errors);
    for (source, destination) in [("A.jpg", "001_001_001.jpg"), ("B.jpg", "002_002_002.jpg")] {
        assert_eq!(
            fs::read(f.source.join(source)).unwrap(),
            fs::read(library.join(destination)).unwrap()
        );
    }
    let state = f.catalog.ingest_sequences().unwrap();
    assert_eq!(state.stored, 2);
    assert_eq!(state.days.values().copied().sum::<u64>(), 2);
    let reopened = Catalog::open(f.catalog.path()).unwrap();
    let photos = reopened.photos().unwrap();
    assert_eq!(photos.len(), 2);
    for photo in photos {
        assert_eq!(photo.rating, 5);
        assert_eq!(photo.flag, Flag::Pick);
        assert_eq!(photo.label, ColorLabel::Green);
    }
    let history = reopened.ingest_history(10).unwrap();
    assert_eq!(history["jobs"][0]["verification"], "failed");
    assert_eq!(history["jobs"][0]["counts"]["completed"], 2);
    assert_eq!(history["total_imported_groups"], 2);
    assert_no_parts(f.temp.path());
}

struct CorruptManifest;
impl CopyHooks for CorruptManifest {
    fn before_manifest_verify(&self, path: &Path) -> Result<()> {
        fs::write(path, b"injected manifest corruption")?;
        Ok(())
    }
}

#[test]
fn manifest_verification_failure_removes_artifact_and_persists_failed_job() {
    let f = Fixture::new();
    f.write("A.mov", b"original video");
    let plan = f.plan();
    let report = f.run(&plan, &CorruptManifest);
    assert_eq!(report.progress.phase, Phase::Failed);
    assert_eq!(report.progress.completed, 1);
    assert_eq!(report.records.len(), 1);
    assert!(report.progress.manifest.is_none());
    assert!(
        report
            .progress
            .errors
            .iter()
            .any(|e| e.contains("Manifest"))
    );
    let history = f.catalog.ingest_history(10).unwrap();
    assert_eq!(history["jobs"][0]["verification"], "failed");
    assert_eq!(history["jobs"][0]["counts"]["phase"], "failed");
    assert_eq!(history["jobs"][0]["counts"]["completed"], 1);
    assert_eq!(
        history["jobs"][0]["errors"],
        serde_json::to_value(&report.progress.errors).unwrap()
    );
    assert_eq!(
        fs::read(plan.options.library_root.join("A.mov")).unwrap(),
        b"original video"
    );
    assert!(
        !plan
            .options
            .library_root
            .join(format!("shadowroom-ingest-{}.json", report.progress.job_id))
            .exists()
    );
    assert_no_parts(f.temp.path());
}

#[test]
fn manifest_failure_and_rejected_failure_update_report_both_errors_without_success_artifact() {
    let f = Fixture::new();
    f.write("A.mov", b"original video");
    let plan = f.plan();
    let db = rusqlite::Connection::open(f.catalog.path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_failed_job BEFORE UPDATE ON ingest_jobs
        WHEN NEW.verification = 'failed'
        BEGIN SELECT RAISE(ABORT, 'injected failed history refusal'); END;",
    )
    .unwrap();
    drop(db);
    let report = f.run(&plan, &CorruptManifest);
    assert_eq!(report.progress.phase, Phase::Failed);
    assert_eq!(report.progress.completed, 1);
    assert_eq!(report.records.len(), 1);
    assert!(report.progress.manifest.is_none());
    assert!(
        report
            .progress
            .errors
            .iter()
            .any(|e| e.contains("Manifest"))
    );
    assert!(
        report
            .progress
            .errors
            .iter()
            .any(|e| e.contains("injected failed history refusal"))
    );
    assert!(
        !plan
            .options
            .library_root
            .join(format!("shadowroom-ingest-{}.json", report.progress.job_id))
            .exists()
    );
    assert_eq!(
        fs::read(plan.options.library_root.join("A.mov")).unwrap(),
        b"original video"
    );
    // Artifact failure cannot certify success, even while failure UPDATEs refuse.
    let history = f.catalog.ingest_history(10).unwrap();
    assert_eq!(history["jobs"][0]["verification"], "finalizing");
    assert!(history["jobs"][0]["finished"].is_null());
    let db = rusqlite::Connection::open(f.catalog.path()).unwrap();
    db.execute_batch("DROP TRIGGER reject_failed_job").unwrap();
    drop(db);
    let reopened = Catalog::open(f.catalog.path()).unwrap();
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = worker::Worker::start(reopened.clone(), events, changed);
    let event = next_event(&rx, |e| matches!(e, worker::Event::History(_)));
    worker.stop().unwrap();
    let worker::Event::History(history) = event else {
        unreachable!()
    };
    assert_eq!(history["jobs"][0]["verification"], "failed");
    assert_eq!(history["jobs"][0]["counts"]["completed"], 1);
    assert!(!history["jobs"][0]["finished"].is_null());
    assert_eq!(reopened.ingest_sequences().unwrap().stored, 1);
    assert_eq!(history["total_imported_groups"], 1);
}

#[test]
fn startup_reconciles_rejected_finalization_using_committed_log_counts() {
    use worker::{Event, Worker};
    let f = Fixture::new();
    f.write("A.mov", b"original video");
    let plan = f.plan();
    let db = rusqlite::Connection::open(f.catalog.path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_finish BEFORE UPDATE ON ingest_jobs
        BEGIN SELECT RAISE(ABORT, 'injected history failure before restart'); END;",
    )
    .unwrap();
    let failed = f.run(&plan, &DefaultHooks);
    assert_eq!(failed.progress.phase, Phase::Failed);
    assert_eq!(
        f.catalog.ingest_history(10).unwrap()["jobs"][0]["verification"],
        "running"
    );
    db.execute_batch("DROP TRIGGER reject_finish").unwrap();
    drop(db);
    // A new catalog handle models reopening the previous process's durable state.
    let reopened = Catalog::open(f.catalog.path()).unwrap();
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = Worker::start(reopened.clone(), events, changed);
    let event = next_event(&rx, |e| matches!(e, Event::History(_)));
    worker.stop().unwrap();
    let Event::History(history) = event else {
        unreachable!()
    };
    let job = &history["jobs"][0];
    assert_eq!(job["verification"], "failed");
    assert!(!job["finished"].is_null());
    assert_eq!(job["counts"]["completed"], 1);
    assert_eq!(job["counts"]["total"], 1);
    assert_eq!(job["counts"]["files"], 1);
    assert_eq!(job["counts"]["videos"], 1);
    assert_eq!(job["counts"]["bytes"], failed.progress.bytes);
    assert!(
        job["errors"]
            .to_string()
            .contains("interrupted or its final history update failed")
    );
    assert_eq!(history["total_imported_groups"], 1);
    assert_eq!(reopened.ingest_sequences().unwrap().stored, 1);
    assert_eq!(
        fs::read(plan.options.library_root.join("A.mov")).unwrap(),
        b"original video"
    );
}

#[test]
fn startup_reconciliation_refusal_is_explicit_and_does_not_claim_repaired_history() {
    use worker::{Event, Worker};
    let f = Fixture::new();
    f.write("A.mov", b"original video");
    let plan = f.plan();
    f.catalog.ingest_begin("abandoned", &plan).unwrap();
    let db = rusqlite::Connection::open(f.catalog.path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_recovery BEFORE UPDATE ON ingest_jobs
        BEGIN SELECT RAISE(ABORT, 'injected recovery refusal'); END;",
    )
    .unwrap();
    drop(db);
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = Worker::start(f.catalog.clone(), events, changed);
    let event = next_event(&rx, |e| matches!(e, Event::Error(_)));
    worker.stop().unwrap();
    assert!(
        matches!(event, Event::Error(error) if error.contains("Recover abandoned ingest history")
        && error.contains("injected recovery refusal"))
    );
    assert_eq!(
        f.catalog.ingest_history(10).unwrap()["jobs"][0]["verification"],
        "running"
    );
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 0);
}

#[test]
fn abandoned_history_reconciliation_waits_for_catalog_ingest_lease() {
    let f = Fixture::new();
    f.write("A.mov", b"original video");
    f.catalog.ingest_begin("abandoned", &f.plan()).unwrap();
    let lease = f.catalog.ingest_lock.lock().unwrap();
    let catalog = f.catalog.clone();
    let (entered, started) = crossbeam_channel::bounded(1);
    let (done, result) = crossbeam_channel::bounded(1);
    let thread = thread::spawn(move || {
        entered.send(()).unwrap();
        done.send(catalog.ingest_reconcile_abandoned()).unwrap();
    });
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    let while_locked = result.recv_timeout(Duration::from_millis(50));
    drop(lease);
    let after_unlock = result.recv_timeout(Duration::from_secs(5));
    thread.join().unwrap();
    assert!(
        matches!(
            while_locked,
            Err(crossbeam_channel::RecvTimeoutError::Timeout)
        ),
        "reconciliation ignored the active job lease"
    );
    assert_eq!(after_unlock.unwrap().unwrap(), 1);
    assert_eq!(
        f.catalog.ingest_history(10).unwrap()["jobs"][0]["verification"],
        "failed"
    );
}

struct ObserveFinalizing {
    first: AtomicBool,
    catalog: Catalog,
}
impl CopyHooks for ObserveFinalizing {
    fn before_manifest_verify(&self, path: &Path) -> Result<()> {
        if self.first.swap(false, Ordering::SeqCst) {
            let history = self.catalog.ingest_history(10)?;
            assert_eq!(history["jobs"][0]["verification"], "finalizing");
            assert!(history["jobs"][0]["finished"].is_null());
            let candidate: Report = serde_json::from_slice(&fs::read(path)?)?;
            assert_eq!(candidate.progress.phase, Phase::Completed);
        }
        Ok(())
    }
}

#[test]
fn last_completed_history_write_failure_replaces_owned_manifest_with_failed_outcome() {
    let f = Fixture::new();
    f.write("A.mov", b"original video");
    let plan = f.plan();
    let db = rusqlite::Connection::open(f.catalog.path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_completed BEFORE UPDATE ON ingest_jobs
        WHEN NEW.verification = 'completed'
        BEGIN SELECT RAISE(ABORT, 'injected last completed write failure'); END;",
    )
    .unwrap();
    drop(db);
    let hooks = ObserveFinalizing {
        first: AtomicBool::new(true),
        catalog: f.catalog.clone(),
    };
    let report = f.run(&plan, &hooks);
    assert!(!hooks.first.load(Ordering::SeqCst));
    assert_eq!(report.progress.phase, Phase::Failed);
    assert_eq!(report.progress.completed, 1);
    assert_eq!(report.records.len(), 1);
    assert!(
        report
            .progress
            .errors
            .iter()
            .any(|e| e.contains("injected last completed write failure"))
    );
    let disk: Report =
        serde_json::from_slice(&fs::read(report.progress.manifest.as_ref().unwrap()).unwrap())
            .unwrap();
    assert_eq!(disk.progress.phase, Phase::Failed);
    assert_eq!(disk.progress.job_id, report.progress.job_id);
    assert_eq!(disk.progress.completed, report.progress.completed);
    assert_eq!(disk.progress.errors, report.progress.errors);
    assert_eq!(disk.records.len(), 1);
    let history = f.catalog.ingest_history(10).unwrap();
    assert_eq!(history["jobs"][0]["verification"], "failed");
    assert_eq!(
        history["jobs"][0]["errors"],
        serde_json::to_value(&report.progress.errors).unwrap()
    );
    assert_eq!(history["jobs"][0]["counts"]["completed"], 1);
    assert_eq!(
        fs::read(plan.options.library_root.join("A.mov")).unwrap(),
        b"original video"
    );
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 1);
    assert_no_parts(f.temp.path());
}

#[test]
fn rejected_terminal_history_writes_leave_failed_manifest_and_recoverable_finalizing_row() {
    use worker::{Event, Worker};
    let f = Fixture::new();
    f.write("A.mov", b"original video");
    let plan = f.plan();
    let db = rusqlite::Connection::open(f.catalog.path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_terminal BEFORE UPDATE ON ingest_jobs
        WHEN NEW.verification IN ('completed', 'failed')
        BEGIN SELECT RAISE(ABORT, 'injected terminal outcome refusal'); END;",
    )
    .unwrap();
    let hooks = ObserveFinalizing {
        first: AtomicBool::new(true),
        catalog: f.catalog.clone(),
    };
    let report = f.run(&plan, &hooks);
    assert_eq!(report.progress.phase, Phase::Failed);
    assert_eq!(report.progress.completed, 1);
    let manifest = report.progress.manifest.as_ref().unwrap();
    let disk: Report = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    assert_eq!(disk.progress.phase, Phase::Failed);
    assert_eq!(disk.progress.errors, report.progress.errors);
    assert_eq!(disk.progress.completed, 1);
    assert_eq!(disk.records.len(), 1);
    assert!(
        disk.progress
            .errors
            .iter()
            .any(|e| e.contains("Record failed ingest outcome"))
    );
    let history = f.catalog.ingest_history(10).unwrap();
    assert_eq!(history["jobs"][0]["verification"], "finalizing");
    assert!(history["jobs"][0]["finished"].is_null());
    db.execute_batch("DROP TRIGGER reject_terminal").unwrap();
    drop(db);
    let reopened = Catalog::open(f.catalog.path()).unwrap();
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = Worker::start(reopened.clone(), events, changed);
    let event = next_event(&rx, |e| matches!(e, Event::History(_)));
    worker.stop().unwrap();
    let Event::History(history) = event else {
        unreachable!()
    };
    assert_eq!(history["jobs"][0]["verification"], "failed");
    assert_eq!(history["jobs"][0]["counts"]["completed"], 1);
    assert_eq!(history["total_imported_groups"], 1);
    assert_eq!(reopened.ingest_sequences().unwrap().stored, 1);
    assert_eq!(
        fs::read(plan.options.library_root.join("A.mov")).unwrap(),
        b"original video"
    );
    let after_restart: Report = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    assert_eq!(after_restart.progress.phase, Phase::Failed);
}

#[cfg(unix)]
#[test]
fn replaced_failed_manifest_path_is_never_adopted_or_deleted() {
    struct ReplaceFailedManifest;
    impl CopyHooks for ReplaceFailedManifest {
        fn before_manifest_verify(&self, path: &Path) -> Result<()> {
            let candidate: Report = serde_json::from_slice(&fs::read(path)?)?;
            if candidate.progress.phase == Phase::Failed {
                fs::rename(path, path.with_extension("owned-moved"))?;
                fs::write(path, b"foreign entry must remain")?;
            }
            Ok(())
        }
    }
    let f = Fixture::new();
    f.write("A.mov", b"original video");
    let plan = f.plan();
    let db = rusqlite::Connection::open(f.catalog.path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_completed BEFORE UPDATE ON ingest_jobs
        WHEN NEW.verification='completed'
        BEGIN SELECT RAISE(ABORT, 'injected last write refusal'); END;",
    )
    .unwrap();
    drop(db);
    let report = f.run(&plan, &ReplaceFailedManifest);
    assert_eq!(report.progress.phase, Phase::Failed);
    assert_eq!(report.progress.completed, 1);
    assert!(report.progress.manifest.is_none());
    assert!(
        report
            .progress
            .errors
            .iter()
            .any(|e| e.contains("Owned artifact was replaced"))
    );
    assert!(
        report
            .progress
            .errors
            .iter()
            .any(|e| e.contains("Cleanup refused replaced path"))
    );
    let path = plan
        .options
        .library_root
        .join(format!("shadowroom-ingest-{}.json", report.progress.job_id));
    assert_eq!(fs::read(path).unwrap(), b"foreign entry must remain");
    assert_eq!(
        fs::read(plan.options.library_root.join("A.mov")).unwrap(),
        b"original video"
    );
    assert_eq!(
        f.catalog.ingest_history(10).unwrap()["jobs"][0]["verification"],
        "failed"
    );
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 1);
}

#[test]
fn every_reference_token_expands() {
    let f = Fixture::new();
    f.write("A.mov", b"primary video");
    let scan = f.scan();
    for &(_, token, _) in naming::TOKENS {
        for folder in [true, false] {
            let options = IngestOptions {
                library_root: f.temp.path().join("library"),
                folder_template: if folder { token.into() } else { String::new() },
                file_template: if folder {
                    "{original}".into()
                } else {
                    format!("x{token}")
                },
                job_code: "job".into(),
                include_videos: true,
                selected_ids: Some(scan.groups.iter().map(|g| g.id).collect()),
                ..Default::default()
            };
            plan(&scan, options, f.catalog.ingest_sequences().unwrap())
                .unwrap_or_else(|e| panic!("{token} (folder: {folder}): {e:#}"));
        }
    }
}

#[test]
fn pause_and_resume_acknowledge_real_progress_and_the_phase_actually_resumed() {
    let control = Control::default();
    control.report(&Progress {
        job_id: "job".into(),
        phase: Phase::Verifying,
        completed: 3,
        total: 9,
        bytes: 42,
        ..Default::default()
    });
    control.pause();
    let paused = control.snapshot();
    assert_eq!(paused.phase, Phase::Paused);
    assert_eq!(
        (paused.job_id.as_str(), paused.completed, paused.total),
        ("job", 3, 9)
    );
    assert_eq!(paused.bytes, 42);
    control.resume();
    let resumed = control.snapshot();
    assert_eq!(resumed.phase, Phase::Verifying, "not hard-coded copying");
    assert_eq!(resumed.completed, 3);
    // A pause racing job completion reports the terminal outcome, never Paused.
    control.pause();
    control.report(&Progress {
        job_id: "job".into(),
        phase: Phase::Completed,
        ..Default::default()
    });
    assert_eq!(control.snapshot().phase, Phase::Completed);
    control.reset();
    assert_eq!(control.snapshot().phase, Phase::Idle);
}

#[test]
fn worker_pause_without_a_job_is_rejected_not_faked() {
    use worker::{Command, Event, Worker};
    let f = Fixture::new();
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = Worker::start(f.catalog.clone(), events, changed);
    worker.send(Command::Pause).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let event = loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(remaining).expect("ingest event timeout") {
            crate::service::IoEvent::Ingest(event @ (Event::Error(_) | Event::Control(_))) => {
                break event;
            }
            _ => {}
        }
    };
    worker.stop().unwrap();
    assert!(matches!(event, Event::Error(e) if e.contains("No active import")));
}

#[test]
#[ignore]
fn bench_history_lookup_per_scanned_group() {
    let fixture = Fixture::new();
    {
        let mut connection = fixture.catalog.connection.lock().unwrap();
        let tx = connection.transaction().unwrap();
        for i in 0..20_000i64 {
            tx.execute("INSERT INTO ingest_log(source_volume,source_relative,original_filename,size,mtime_ns,capture_ms,capture_kind,content_hash,destinations,backups,job_id,imported_at,data) VALUES('v',?1,?1,?2,?3,?3,'offset',NULL,'[]','[]','job',?3,'{}')", rusqlite::params![format!("IMG_{i:05}.CR3"), 25_000_000 + i, 1_700_000_000_000 + i]).unwrap();
        }
        tx.commit().unwrap();
    }
    let groups: Vec<_> = (0..5_000i64)
        .map(|i| IngestGroup {
            id: i as usize,
            primary: SourceFile {
                path: format!("/card/DCIM/NEW_{i:05}.CR3").into(),
                size: 30_000_000 + i as u64,
                mtime_ns: 1_800_000_000_000_000_000 + i,
            },
            companion: None,
            sidecars: Vec::new(),
            kind: "photo".into(),
            capture_ms: 1_800_000_000_000 + i,
            capture_kind: "offset".into(),
            photo: Photo {
                filename: format!("NEW_{i:05}.CR3"),
                ..Default::default()
            },
            make: String::new(),
            serial: String::new(),
            volume: "v".into(),
            relative_path: format!("DCIM/NEW_{i:05}.CR3").into(),
            content_hash: None,
            seen: None,
            selected: true,
            warning: None,
        })
        .collect();
    for pass in 0..3 {
        let started = std::time::Instant::now();
        for group in &groups {
            assert!(fixture.catalog.ingest_seen(group).unwrap().is_none());
        }
        eprintln!(
            "BENCH ingest_seen 5000 new groups pass={pass}: {:?}",
            started.elapsed()
        );
    }
}

#[test]
fn throughput_ignores_paused_time_and_withholds_early_estimates() {
    let start = std::time::Instant::now();
    let mut rate = copy::Throughput::new(start);
    // 10 MB/s for 6 s of copying.
    for second in 1..=6u64 {
        rate.sample(
            second * 10_000_000,
            Duration::ZERO,
            start + Duration::from_secs(second),
        );
        if second < 5 {
            assert_eq!(rate.eta(100_000_000), None, "estimating at {second}s");
        }
    }
    let before = rate.eta(100_000_000).unwrap();
    assert!((9..=11).contains(&before), "{before}");
    // A 10-minute pause, then copying resumes at the same speed.
    let paused = Duration::from_secs(600);
    rate.sample(70_000_000, paused, start + paused + Duration::from_secs(7));
    let after = rate.eta(100_000_000).unwrap();
    assert!(
        (after as f64 - before as f64).abs() <= before as f64 * 0.25,
        "before {before} s, after {after} s"
    );
    assert!((rate.bytes_per_second() - 10_000_000.).abs() < 1_000_000.);
}

#[test]
fn control_reports_time_spent_paused() {
    let control = Control::default();
    control.reset();
    assert_eq!(control.paused_for(), Duration::ZERO);
    control.pause();
    thread::sleep(Duration::from_millis(20));
    assert!(control.paused_for() >= Duration::from_millis(20));
    control.resume();
    let total = control.paused_for();
    thread::sleep(Duration::from_millis(10));
    assert_eq!(
        control.paused_for(),
        total,
        "resumed time is not paused time"
    );
    control.reset();
    assert_eq!(control.paused_for(), Duration::ZERO);
}

/// Runs `plan` on a thread, reporting every progress update on a channel.
fn spawn_job(
    f: &Fixture,
    plan: &IngestPlan,
    control: &Control,
    hooks: impl CopyHooks + 'static,
) -> (
    crossbeam_channel::Receiver<Progress>,
    thread::JoinHandle<Result<Report>>,
) {
    let (tx, rx) = crossbeam_channel::unbounded();
    let catalog = f.catalog.clone();
    let control = control.clone();
    let plan = plan.clone();
    let job = thread::spawn(move || {
        execute_with(&plan, &catalog, &control, &Capacity, &hooks, |progress| {
            let _ = tx.send(progress.clone());
        })
    });
    (rx, job)
}
fn wait_for_progress(
    rx: &crossbeam_channel::Receiver<Progress>,
    predicate: impl Fn(&Progress) -> bool,
) -> Progress {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let progress = rx.recv_timeout(remaining).expect("progress timeout");
        if predicate(&progress) {
            return progress;
        }
    }
}
/// Pulls the "card" (renames its folder away, as an unmount removes the mount
/// point) once the `after`-th file write begins.
fn pull_card_after(source: PathBuf, after: usize) -> impl CopyHooks + 'static {
    let writes = std::sync::atomic::AtomicUsize::new(0);
    Hook(move |_: &Path, output: &mut File, bytes: &[u8]| {
        if writes.fetch_add(1, Ordering::SeqCst) + 1 == after {
            fs::rename(&source, source.with_extension("pulled"))?;
        }
        output.write_all(bytes)?;
        Ok(())
    })
}

#[test]
fn pulled_card_pauses_without_failures_and_resumes_on_reinsert() {
    let f = Fixture::new();
    for n in 0..6 {
        f.write(&format!("IMG_{n:04}.mov"), format!("clip {n}").as_bytes());
    }
    let plan = f.plan();
    let control = Control::default();
    let (rx, job) = spawn_job(&f, &plan, &control, pull_card_after(f.source.clone(), 3));
    let paused = wait_for_progress(&rx, |p| p.source_missing);
    assert_eq!(paused.phase, Phase::Paused);
    assert_eq!(paused.failed, 0, "a pulled card is not a failure");
    assert!(paused.errors.is_empty(), "{:?}", paused.errors);
    assert!(control.is_source_missing());
    assert_eq!(control.snapshot().phase, Phase::Paused);
    assert!(control.snapshot().source_missing);
    // Still missing a moment later: the job waits rather than failing the rest.
    thread::sleep(Duration::from_millis(400));
    assert!(control.is_source_missing());
    // Reinsert: the same folder, the same files.
    fs::rename(f.source.with_extension("pulled"), &f.source).unwrap();
    let report = job.join().unwrap().unwrap();
    assert_eq!(
        report.progress.phase,
        Phase::Completed,
        "{:?}",
        report.progress
    );
    assert_eq!(report.progress.completed, 6);
    assert_eq!(report.progress.failed, 0);
    assert!(report.progress.errors.is_empty());
    assert!(!report.progress.source_missing);
    assert!(report.progress.transferred <= report.progress.total_bytes);
    assert!(!control.is_source_missing());
    // Every photo exactly once: nothing was copied twice under a suffix.
    let mut names: Vec<_> = fs::read_dir(f.temp.path().join("library"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with("shadowroom-ingest-"))
        .collect();
    names.sort();
    assert_eq!(
        names,
        (0..6)
            .map(|n| format!("IMG_{n:04}.mov"))
            .collect::<Vec<_>>()
    );
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 6);
    assert_no_parts(f.temp.path());
    // The card was only ever read.
    for n in 0..6 {
        assert_eq!(
            fs::read(f.source.join(format!("IMG_{n:04}.mov"))).unwrap(),
            format!("clip {n}").as_bytes()
        );
    }
}

#[test]
fn cancel_while_waiting_for_a_pulled_card_keeps_verified_photos() {
    let f = Fixture::new();
    for n in 0..4 {
        f.write(&format!("IMG_{n:04}.mov"), format!("clip {n}").as_bytes());
    }
    let plan = f.plan();
    let control = Control::default();
    let (rx, job) = spawn_job(&f, &plan, &control, pull_card_after(f.source.clone(), 3));
    wait_for_progress(&rx, |p| p.source_missing);
    control.cancel();
    let report = job.join().unwrap().unwrap();
    assert_eq!(report.progress.phase, Phase::Cancelled);
    // The terminal report no longer waits for the card.
    assert!(!report.progress.source_missing);
    assert_eq!(report.progress.failed, 0);
    assert!(report.progress.completed <= 2);
    assert_eq!(
        f.catalog.ingest_sequences().unwrap().stored as usize,
        report.progress.completed,
        "{:?} {:?}",
        report.progress,
        f.catalog.ingest_history(10).unwrap()["jobs"]
    );
    assert_no_parts(f.temp.path());
    // Reinserted later, the same plan finishes without copying twice.
    fs::rename(f.source.with_extension("pulled"), &f.source).unwrap();
    let again = f.run(&plan, &DefaultHooks);
    assert_eq!(again.progress.phase, Phase::Completed);
    assert_eq!(
        again.progress.completed + again.progress.skipped,
        4,
        "{:?}",
        again.progress
    );
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 4);
}

#[test]
fn one_missing_file_on_a_present_card_fails_alone_without_pausing() {
    let f = Fixture::new();
    for n in 0..4 {
        f.write(&format!("IMG_{n:04}.mov"), format!("clip {n}").as_bytes());
    }
    let plan = f.plan();
    let gone = plan.groups[2].group.clone();
    fs::remove_file(&gone.primary.path).unwrap();
    let control = Control::default();
    let (rx, job) = spawn_job(&f, &plan, &control, DefaultHooks);
    let report = job.join().unwrap().unwrap();
    assert!(rx.try_iter().all(|p| !p.source_missing));
    assert_eq!(report.progress.phase, Phase::Failed);
    assert_eq!(report.progress.completed, 3);
    assert_eq!(report.progress.failed, 1);
    assert_eq!(report.progress.failed_ids, vec![gone.id]);
    assert_eq!(report.progress.errors.len(), 1);
}

fn queue_options(f: &Fixture) -> IngestOptions {
    IngestOptions {
        library_root: f.temp.path().join("library"),
        folder_template: String::new(),
        file_template: "{original}".into(),
        include_videos: true,
        ..Default::default()
    }
}
fn job_progress(
    rx: &crossbeam_channel::Receiver<crate::service::IoEvent>,
    source: &Path,
    predicate: impl Fn(&Progress) -> bool,
) -> Progress {
    match next_event(rx, |e| {
        matches!(e, worker::Event::Progress(p)
            if p.source.as_deref() == Some(source) && predicate(p))
    }) {
        worker::Event::Progress(progress) => progress,
        _ => unreachable!(),
    }
}

#[test]
fn queued_folder_ids_survive_overlapping_rescans_and_disjoint_auto_imports() {
    use worker::{Command, Event, Worker};
    let f = Fixture::new();
    f.write("A.mov", b"one");
    let b = f.temp.path().join("b");
    let c = f.temp.path().join("c");
    fs::create_dir(&b).unwrap();
    fs::create_dir(&c).unwrap();
    fs::write(b.join("B.mov"), b"two").unwrap();
    fs::write(c.join("C.mov"), b"three").unwrap();
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _) = crossbeam_channel::bounded(1);
    let worker = Worker::start(f.catalog.clone(), events, changed);
    worker.send(Command::HoldQueue(true)).unwrap();
    worker
        .send(Command::ScanFolders(vec![f.source.clone(), b.clone()]))
        .unwrap();
    next_event(&rx, |e| matches!(e, Event::Scanned(_)));
    worker.send(Command::Plan(queue_options(&f))).unwrap();
    let Event::Plan(p) = next_event(&rx, |e| matches!(e, Event::Plan(_))) else {
        unreachable!()
    };
    worker.send(Command::StartReviewed(p)).unwrap();
    next_event(&rx, |e| matches!(e, Event::Queue(q) if q.len() == 1));
    for roots in [vec![f.source.clone(), c.clone()], vec![c.clone(), b]] {
        let requested = roots[0].clone();
        worker.send(Command::ScanFolders(roots)).unwrap();
        let event = next_event(&rx, |e| {
            matches!(e, Event::QueuedSource(_) | Event::Scanning(_))
        });
        assert!(matches!(event, Event::QueuedSource(path) if path == requested));
    }
    worker
        .send(Command::Scan {
            path: c.clone(),
            auto: Some(queue_options(&f)),
        })
        .unwrap();
    let auto = next_event(&rx, |e| {
        matches!(e, Event::AutomaticPlan(_) | Event::Plan(_))
    });
    assert!(matches!(auto, Event::AutomaticPlan(p) if p.plan.source == c));
    next_event(&rx, |e| matches!(e, Event::Queue(q) if q.len() == 2));
    worker.send(Command::HoldQueue(false)).unwrap();
    for (source, count) in [(&f.source, 2), (&c, 1)] {
        let progress = job_progress(&rx, source, |p| p.phase.is_terminal());
        assert_eq!(progress.phase, Phase::Completed);
        assert_eq!(progress.completed, count);
    }
    worker.stop().unwrap();
}

#[test]
fn worker_scans_and_queues_a_second_card_while_the_first_waits_for_reinsertion() {
    use worker::{Command, Event, Worker};
    let f = Fixture::new();
    f.write("A_0001.mov", b"card a one");
    f.write("A_0002.mov", b"card a two");
    let card_b = f.temp.path().join("card-b");
    fs::create_dir(&card_b).unwrap();
    fs::write(card_b.join("B_0001.mov"), b"card b one").unwrap();
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _changed) = crossbeam_channel::bounded(8);
    let card_a = f.source.clone();
    // Card A is pulled as its first photo is written: its job holds, paused.
    let worker = Worker::start_with_hooks(
        f.catalog.clone(),
        events,
        changed,
        Arc::new(pull_card_after(card_a.clone(), 1)),
    );
    worker
        .send(Command::Scan {
            path: card_a.clone(),
            auto: None,
        })
        .unwrap();
    next_event(&rx, |e| matches!(e, Event::Scanned(_)));
    worker.send(Command::Plan(queue_options(&f))).unwrap();
    next_event(&rx, |e| matches!(e, Event::Plan(p) if p.ready));
    worker.send(Command::Start).unwrap();
    let held = job_progress(&rx, &card_a, |p| p.source_missing);
    assert_eq!(held.phase, Phase::Paused);
    assert!(worker.is_busy());

    // Card B scans read-only and plans while A's job owns the copier.
    worker
        .send(Command::Scan {
            path: card_b.clone(),
            auto: None,
        })
        .unwrap();
    let scanned = next_event(&rx, |e| matches!(e, Event::Scanned(_)));
    assert!(matches!(&scanned, Event::Scanned(scan) if scan.source == card_b));
    worker.send(Command::Plan(queue_options(&f))).unwrap();
    let Event::Plan(b) = next_event(&rx, |e| matches!(e, Event::Plan(p) if p.ready)) else {
        unreachable!()
    };
    worker.send(Command::StartReviewed(b.clone())).unwrap();
    let response = next_event(&rx, |e| matches!(e, Event::Accepted(_) | Event::Queue(_)));
    assert!(matches!(response, Event::Accepted(p) if Arc::ptr_eq(&p, &b)));
    let queued = next_event(&rx, |e| matches!(e, Event::Queue(q) if !q.is_empty()));
    assert!(
        matches!(&queued, Event::Queue(q) if q.len() == 1 && q[0].source == card_b && q[0].photos + q[0].videos == 1)
    );
    // Starting B twice is refused, and nothing has been copied from B yet.
    worker.send(Command::StartReviewed(b)).unwrap();
    let refused = next_event(&rx, |e| matches!(e, Event::Accepted(_) | Event::Error(_)));
    assert!(matches!(refused, Event::Error(e) if e.contains("already queued")));
    assert!(!f.temp.path().join("library/B_0001.mov").exists());

    // Editing a destination must leave B's accepted queue entry untouched.
    let mut changed = queue_options(&f);
    changed.library_root = f.temp.path().join("unapproved");
    worker.send(Command::Plan(changed)).unwrap();
    let revised = next_event(&rx, |e| matches!(e, Event::Plan(_)));
    assert!(
        matches!(revised, Event::Plan(p) if p.ready && p.plan.options.library_root.ends_with("unapproved"))
    );

    // A is reinserted: it finishes, then B starts by itself.
    fs::rename(card_a.with_extension("pulled"), &card_a).unwrap();
    let a = job_progress(&rx, &card_a, |p| p.phase.is_terminal());
    assert_eq!(a.phase, Phase::Completed, "{a:?}");
    assert_eq!((a.completed, a.failed), (2, 0));
    let b = job_progress(&rx, &card_b, |p| p.phase.is_terminal());
    assert_eq!(b.phase, Phase::Completed, "{b:?}");
    assert_eq!(b.completed, 1);
    worker.stop().unwrap();
    for name in ["A_0001.mov", "A_0002.mov", "B_0001.mov"] {
        assert!(f.temp.path().join("library").join(name).is_file(), "{name}");
    }
    assert!(!f.temp.path().join("unapproved").exists());
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 3);
}

/// Starts card A (pulled as its first photo is written, so its job holds),
/// then scans, plans and queues card B behind it.
fn a_held_and_b_queued(
    f: &Fixture,
) -> (
    worker::Worker,
    crossbeam_channel::Receiver<crate::service::IoEvent>,
    PathBuf,
    PathBuf,
) {
    a_held_and_b_queued_with(f, Arc::new(pull_card_after(f.source.clone(), 2)))
}

#[test]
fn cancel_skips_the_pulled_card_and_starts_the_queued_one() {
    use worker::{Command, Event};
    let f = Fixture::new();
    f.write("A_0001.mov", b"card a one");
    f.write("A_0002.mov", b"card a two");
    f.write("A_0003.mov", b"card a three");
    let (worker, rx, card_a, card_b) = a_held_and_b_queued(&f);
    // Drive discovery asks to scan (and auto-import) the copying card again:
    // ignored, neither a second scan nor a second queued job.
    worker
        .send(Command::ScanCard {
            path: card_a.clone(),
            auto: Some(queue_options(&f)),
        })
        .unwrap();
    // The app hears the refusal, so a view waiting for that scan returns.
    next_event(&rx, |e| matches!(e, Event::Busy(p) if *p == card_a));
    // "Skip CARD_A · start CARD_B": Cancel stops A only.
    worker.send(Command::Cancel).unwrap();
    let a = job_progress(&rx, &card_a, |p| p.phase.is_terminal());
    assert_eq!(a.phase, Phase::Cancelled);
    assert!(!a.source_missing, "{a:?}");
    assert_eq!(a.failed, 0, "{a:?}");
    // B starts by itself: no new Scan or Start.
    let copying = job_progress(&rx, &card_b, |p| p.phase == Phase::Copying);
    assert_eq!(copying.total, 1);
    let b = job_progress(&rx, &card_b, |p| p.phase.is_terminal());
    assert_eq!(b.phase, Phase::Completed, "{b:?}");
    worker.stop().unwrap();
    assert!(!matches!(
        rx.try_iter().last(),
        Some(crate::service::IoEvent::Ingest(Event::Queue(q))) if !q.is_empty()
    ));
    // A's verified photos stay imported; its History row reads Cancelled.
    let imported_a = (1..=3)
        .filter(|n| {
            f.temp
                .path()
                .join(format!("library/A_000{n}.mov"))
                .is_file()
        })
        .count();
    assert_eq!(imported_a, a.completed);
    assert!(f.temp.path().join("library/B_0001.mov").is_file());
    assert_eq!(
        f.catalog.ingest_sequences().unwrap().stored as usize,
        a.completed + 1
    );
    let history = f.catalog.ingest_history(10).unwrap();
    let rows = history["jobs"].as_array().unwrap();
    let row_a = rows
        .iter()
        .find(|row| row["source"].as_str() == Some(card_a.to_str().unwrap()))
        .unwrap();
    assert_eq!(row_a["verification"], "cancelled");
}

#[test]
fn a_queued_card_can_be_removed_alone_and_clear_queue_drops_the_rest() {
    use worker::{Command, Event};
    let f = Fixture::new();
    f.write("A_0001.mov", b"card a one");
    f.write("A_0002.mov", b"card a two");
    let (worker, rx, card_a, card_b) = a_held_and_b_queued(&f);
    let card_c = f.temp.path().join("card-c");
    fs::create_dir(&card_c).unwrap();
    fs::write(card_c.join("C_0001.mov"), b"card c one").unwrap();
    worker
        .send(Command::Scan {
            path: card_c.clone(),
            auto: None,
        })
        .unwrap();
    next_event(&rx, |e| matches!(e, Event::Scanned(_)));
    worker.send(Command::Plan(queue_options(&f))).unwrap();
    next_event(&rx, |e| matches!(e, Event::Plan(p) if p.ready));
    worker.send(Command::Start).unwrap();
    next_event(&rx, |e| matches!(e, Event::Queue(q) if q.len() == 2));
    // The ✕ on B drops only B.
    worker.send(Command::Dequeue(card_b.clone())).unwrap();
    let queue = next_event(&rx, |e| matches!(e, Event::Queue(_)));
    assert!(
        matches!(&queue, Event::Queue(q) if q.len() == 1 && q[0].source == card_c),
        "{queue:?}"
    );
    // Clear queue drops C; A keeps waiting for its card.
    worker.send(Command::ClearQueue).unwrap();
    next_event(&rx, |e| matches!(e, Event::Queue(q) if q.is_empty()));
    fs::rename(card_a.with_extension("pulled"), &card_a).unwrap();
    let a = job_progress(&rx, &card_a, |p| p.phase.is_terminal());
    assert_eq!(a.phase, Phase::Completed, "{a:?}");
    // Neither removed card ever starts.
    let deadline = std::time::Instant::now() + Duration::from_millis(600);
    while let Ok(event) =
        rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
    {
        if let crate::service::IoEvent::Ingest(Event::Progress(p)) = event {
            assert_eq!(p.source.as_deref(), Some(card_a.as_path()), "{p:?}");
        }
    }
    worker.stop().unwrap();
    assert!(!f.temp.path().join("library/B_0001.mov").exists());
    assert!(!f.temp.path().join("library/C_0001.mov").exists());
}

/// A read error while the card still answers: the job waits for the source
/// to settle before counting the photo as failed. Here the reader returns
/// EIO and the mount goes 500 ms later, as a real pull does.
#[test]
fn a_read_error_shortly_before_the_card_vanishes_is_deferred_not_failed() {
    let f = Fixture::new();
    for n in 0..6 {
        f.write(&format!("IMG_{n:04}.mov"), format!("clip {n}").as_bytes());
    }
    let plan = f.plan();
    let control = Control::default();
    let writes = std::sync::atomic::AtomicUsize::new(0);
    let source = f.source.clone();
    let hooks = Hook(move |_: &Path, output: &mut File, bytes: &[u8]| {
        if writes.fetch_add(1, Ordering::SeqCst) + 1 == 3 {
            let source = source.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(500));
                fs::rename(&source, source.with_extension("pulled")).unwrap();
            });
            return Err(std::io::Error::from_raw_os_error(libc::EIO).into());
        }
        output.write_all(bytes)?;
        Ok(())
    });
    let (rx, job) = spawn_job(&f, &plan, &control, hooks);
    let paused = wait_for_progress(&rx, |p| p.source_missing);
    assert_eq!(paused.failed, 0, "{paused:?}");
    assert!(paused.errors.is_empty(), "{:?}", paused.errors);
    fs::rename(f.source.with_extension("pulled"), &f.source).unwrap();
    let report = job.join().unwrap().unwrap();
    assert_eq!(
        report.progress.phase,
        Phase::Completed,
        "{:?}",
        report.progress
    );
    assert_eq!(report.progress.failed, 0);
    assert_eq!(report.progress.completed, 6);
    let mut names: Vec<_> = fs::read_dir(f.temp.path().join("library"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with("shadowroom-ingest-"))
        .collect();
    names.sort();
    assert_eq!(names.len(), 6, "{names:?}");
    assert_no_parts(f.temp.path());
}

/// A read error on a card that stays present is the photo's own failure.
/// Check the grace interval separately from filesystem and commit latency.
#[test]
fn read_errors_on_a_present_card_fail_only_the_affected_photos() {
    let f = Fixture::new();
    for n in 0..4 {
        f.write(&format!("IMG_{n:04}.mov"), format!("clip {n}").as_bytes());
    }
    let plan = f.plan();
    let control = Control::default();
    let hooks = Hook(|path: &Path, output: &mut File, bytes: &[u8]| {
        let name = path.file_name().unwrap().to_string_lossy();
        if name.contains("IMG_0001") || name.contains("IMG_0002") {
            return Err(std::io::Error::from_raw_os_error(libc::EIO).into());
        }
        output.write_all(bytes)?;
        Ok(())
    });
    let started = std::time::Instant::now();
    let (rx, job) = spawn_job(&f, &plan, &control, hooks);
    let report = job.join().unwrap().unwrap();
    let took = started.elapsed();
    assert!(rx.try_iter().all(|p| !p.source_missing));
    assert_eq!(report.progress.phase, Phase::Failed);
    assert_eq!(report.progress.completed, 2);
    assert_eq!(report.progress.failed, 2);
    assert_eq!(report.progress.failed_sources.len(), 2);
    assert!(
        report
            .progress
            .failed_sources
            .iter()
            .all(|path| path.starts_with(&f.source))
    );
    assert!(took >= Duration::from_millis(1400), "{took:?}");
}

#[test]
fn read_errors_on_a_present_card_fail_after_one_grace_period() {
    let f = Fixture::new();
    f.write("IMG_0001.mov", b"clip");
    let control = Control::default();
    let watch = copy::SourceWatch::new(&f.plan(), &DefaultHooks, &control);
    let start = std::time::Instant::now();
    let elapsed = std::cell::Cell::new(Duration::ZERO);
    let lost = || {
        watch.lost_with_clock(
            || start + elapsed.get(),
            |wait| {
                assert_eq!(wait, Duration::from_millis(250));
                elapsed.set(elapsed.get() + wait);
            },
        )
    };
    assert!(!lost());
    assert_eq!(elapsed.get(), Duration::from_millis(1500));
    assert!(!lost());
    assert_eq!(elapsed.get(), Duration::from_millis(1500));
    // The grace period must run again once the confirmation expires.
    elapsed.set(elapsed.get() + Duration::from_secs(3));
    assert!(!lost());
    assert_eq!(elapsed.get(), Duration::from_secs(6));
    // A previous confirmation must never mask an actual disconnect.
    fs::rename(&f.source, f.source.with_extension("pulled")).unwrap();
    assert!(lost());
    assert_eq!(elapsed.get(), Duration::from_secs(6));
}

/// Test card whose volume identity follows where it is mounted, as a
/// filesystem UUID does.
struct Remount {
    mounted: Arc<std::sync::Mutex<Option<PathBuf>>>,
    writes: std::sync::atomic::AtomicUsize,
    pull_after: usize,
}
const TEST_CARD: &str = "uuid:7E57-CA4D";
impl CopyHooks for Remount {
    fn write_chunk(&self, _: &Path, output: &mut File, bytes: &[u8]) -> Result<()> {
        if self.writes.fetch_add(1, Ordering::SeqCst) + 1 == self.pull_after {
            let mut mounted = self.mounted.lock().unwrap();
            let card = mounted.take().unwrap();
            fs::rename(&card, card.with_extension("pulled"))?;
        }
        output.write_all(bytes)?;
        Ok(())
    }
    fn volume_identity(&self, path: &Path) -> String {
        match self.mounted.lock().unwrap().as_deref() {
            Some(mount) if path.starts_with(mount) => TEST_CARD.into(),
            _ => "uuid:0000-ROOT".into(),
        }
    }
    fn volume_mounts(&self, volume: &str) -> Vec<PathBuf> {
        if volume != TEST_CARD {
            return Vec::new();
        }
        self.mounted.lock().unwrap().iter().cloned().collect()
    }
}

#[test]
fn a_card_back_at_another_mount_point_resumes_there_without_duplicates() {
    let f = Fixture::new();
    for n in 0..6 {
        f.write(&format!("IMG_{n:04}.mov"), format!("clip {n}").as_bytes());
    }
    let mut plan = f.plan();
    for planned in &mut plan.groups {
        planned.group.volume = TEST_CARD.into();
    }
    let mounted = Arc::new(std::sync::Mutex::new(Some(f.source.clone())));
    let hooks = Remount {
        mounted: mounted.clone(),
        writes: std::sync::atomic::AtomicUsize::new(0),
        pull_after: 3,
    };
    let control = Control::default();
    let (rx, job) = spawn_job(&f, &plan, &control, hooks);
    wait_for_progress(&rx, |p| p.source_missing);
    // The old mount point stays behind, empty and no longer the card; the
    // card comes back as EOS_DIGITAL1.
    let moved = f.temp.path().join("card1");
    fs::rename(f.source.with_extension("pulled"), &moved).unwrap();
    fs::create_dir(&f.source).unwrap();
    *mounted.lock().unwrap() = Some(moved.clone());
    let report = job.join().unwrap().unwrap();
    assert_eq!(
        report.progress.phase,
        Phase::Completed,
        "{:?}",
        report.progress
    );
    assert_eq!(report.progress.completed, 6);
    assert_eq!(report.progress.failed, 0);
    // Progress keeps naming the scanned source, so the view still matches,
    // and says where the card is now and which card it is.
    assert_eq!(report.progress.source.as_deref(), Some(f.source.as_path()));
    assert_eq!(
        report.progress.current_source.as_deref(),
        Some(moved.as_path())
    );
    assert_eq!(report.progress.volume.as_deref(), Some(TEST_CARD));
    let mut names: Vec<_> = fs::read_dir(f.temp.path().join("library"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with("shadowroom-ingest-"))
        .collect();
    names.sort();
    assert_eq!(
        names,
        (0..6)
            .map(|n| format!("IMG_{n:04}.mov"))
            .collect::<Vec<_>>()
    );
    assert_eq!(f.catalog.ingest_sequences().unwrap().stored, 6);
    assert_no_parts(f.temp.path());
    for n in 0..6 {
        assert_eq!(
            fs::read(moved.join(format!("IMG_{n:04}.mov"))).unwrap(),
            format!("clip {n}").as_bytes()
        );
    }
}

/// A card with a label but no filesystem UUID is never followed to another
/// path: another card could carry the same name.
#[test]
fn a_label_only_card_is_not_followed_to_another_path() {
    let f = Fixture::new();
    for n in 0..3 {
        f.write(&format!("IMG_{n:04}.mov"), format!("clip {n}").as_bytes());
    }
    let mut plan = f.plan();
    for planned in &mut plan.groups {
        planned.group.volume = "label:EOS_DIGITAL".into();
    }
    struct LabelOnly(Arc<std::sync::Mutex<Option<PathBuf>>>);
    impl CopyHooks for LabelOnly {
        fn volume_identity(&self, _: &Path) -> String {
            "label:EOS_DIGITAL".into()
        }
        fn volume_mounts(&self, _: &str) -> Vec<PathBuf> {
            self.0.lock().unwrap().iter().cloned().collect()
        }
    }
    let watched = Arc::new(std::sync::Mutex::new(Some(f.source.clone())));
    let hooks = LabelOnly(watched.clone());
    let control = Control::default();
    let watch = super::copy::SourceWatch::new(&plan, &hooks, &control);
    let moved = f.temp.path().join("card1");
    fs::rename(&f.source, &moved).unwrap();
    *watched.lock().unwrap() = Some(moved);
    assert!(!watch.present());
    assert!(!watch.relocate());
}

/// The job tells the app where it reads after the card came back elsewhere,
/// and names failures under the scanned source (as the scan's tiles and
/// "Retry failed" do), not the new mount point.
#[test]
fn a_relocated_source_is_reported_and_failures_keep_the_scanned_names() {
    let f = Fixture::new();
    for n in 0..2 {
        f.write(&format!("IMG_{n:04}.mov"), format!("clip {n}").as_bytes());
    }
    let mut plan = f.plan();
    for planned in &mut plan.groups {
        planned.group.volume = TEST_CARD.into();
    }
    let mounted = Arc::new(std::sync::Mutex::new(Some(f.source.clone())));
    let hooks = Remount {
        mounted: mounted.clone(),
        writes: std::sync::atomic::AtomicUsize::new(0),
        pull_after: usize::MAX,
    };
    let control = Control::default();
    let watch = super::copy::SourceWatch::new(&plan, &hooks, &control);
    assert_eq!(watch.identity().as_deref(), Some(TEST_CARD));
    assert_eq!(watch.inside(), Some(PathBuf::new()));
    let probe = plan.groups[0].group.primary.path.clone();
    let moved = f.temp.path().join("card1");
    fs::rename(&f.source, &moved).unwrap();
    fs::create_dir(&f.source).unwrap();
    *mounted.lock().unwrap() = Some(moved.clone());
    assert!(watch.relocate());
    assert_eq!(watch.current(), moved);
    assert_eq!(
        watch.scanned(&moved.join("IMG_0001.mov")),
        probe.with_file_name("IMG_0001.mov")
    );
    // A path outside the source is left alone.
    let elsewhere = f.temp.path().join("other/x.mov");
    assert_eq!(watch.scanned(&elsewhere), elsewhere);
}

/// Reads like `pull_card_after`, and keeps the dispatcher busy scanning
/// `slow` for `delay` (a slow third card).
struct SlowScan<H> {
    inner: H,
    slow: PathBuf,
    delay: Duration,
}
impl<H: CopyHooks> CopyHooks for SlowScan<H> {
    fn write_chunk(&self, path: &Path, output: &mut File, bytes: &[u8]) -> Result<()> {
        self.inner.write_chunk(path, output, bytes)
    }
    fn before_scan(&self, path: &Path) {
        if path == self.slow {
            thread::sleep(self.delay);
        }
    }
}

/// Starts card A (pulled as its first photo is written, so its job holds),
/// then scans, plans and queues card B behind it, through `hooks`.
fn a_held_and_b_queued_with(
    f: &Fixture,
    hooks: Arc<dyn CopyHooks>,
) -> (
    worker::Worker,
    crossbeam_channel::Receiver<crate::service::IoEvent>,
    PathBuf,
    PathBuf,
) {
    use worker::{Command, Event, Worker};
    let card_b = f.temp.path().join("card-b");
    fs::create_dir(&card_b).unwrap();
    fs::write(card_b.join("B_0001.mov"), b"card b one").unwrap();
    let (events, rx) = crossbeam_channel::unbounded();
    let (changed, _changed) = crossbeam_channel::bounded(8);
    let card_a = f.source.clone();
    let worker = Worker::start_with_hooks(f.catalog.clone(), events, changed, hooks);
    for card in [&card_a, &card_b] {
        worker
            .send(Command::Scan {
                path: card.clone(),
                auto: None,
            })
            .unwrap();
        next_event(&rx, |e| matches!(e, Event::Scanned(_)));
        worker.send(Command::Plan(queue_options(f))).unwrap();
        next_event(&rx, |e| matches!(e, Event::Plan(p) if p.ready));
        worker.send(Command::Start).unwrap();
        if card == &card_a {
            job_progress(&rx, &card_a, |p| p.source_missing);
        }
    }
    next_event(&rx, |e| matches!(e, Event::Queue(q) if q.len() == 1));
    (worker, rx, card_a, card_b)
}

/// R5-io-02: "Skip CARD_A · start CARD_B" while the dispatcher is busy
/// scanning a third card. A ends during that scan, so the Cancel command and
/// A's end are both waiting when the dispatcher returns; whichever it reads
/// first, the Cancel never reaches B (it names A's launch).
#[test]
fn a_cancel_read_after_the_next_card_started_never_cancels_it() {
    use worker::{Command, Event};
    for round in 0..8 {
        let f = Fixture::new();
        f.write("A_0001.mov", b"card a one");
        f.write("A_0002.mov", b"card a two");
        let card_c = f.temp.path().join("card-c");
        fs::create_dir(&card_c).unwrap();
        fs::write(card_c.join("C_0001.mov"), b"card c one").unwrap();
        let hooks = SlowScan {
            inner: pull_card_after(f.source.clone(), 2),
            slow: card_c.clone(),
            delay: Duration::from_millis(400),
        };
        let (worker, rx, card_a, card_b) = a_held_and_b_queued_with(&f, Arc::new(hooks));
        worker
            .send(Command::Scan {
                path: card_c.clone(),
                auto: None,
            })
            .unwrap();
        next_event(&rx, |e| matches!(e, Event::Scanning(p) if *p == card_c));
        worker.send(Command::Cancel).unwrap();
        let a = job_progress(&rx, &card_a, |p| p.phase.is_terminal());
        assert_eq!(a.phase, Phase::Cancelled, "round {round}: {a:?}");
        let b = job_progress(&rx, &card_b, |p| p.phase.is_terminal());
        assert_eq!(b.phase, Phase::Completed, "round {round}: {b:?}");
        worker.stop().unwrap();
        assert!(f.temp.path().join("library/B_0001.mov").is_file());
    }
}

/// A quit holds the queue: the running card ends (here: cancelled while
/// its card is out) and the queued card does not start; the queue is kept.
/// Releasing it (Escape: Shadowroom stays open) starts the queued card.
#[test]
fn a_held_queue_keeps_its_cards_until_released() {
    use worker::{Command, Event};
    let f = Fixture::new();
    f.write("A_0001.mov", b"card a one");
    f.write("A_0002.mov", b"card a two");
    let (worker, rx, card_a, card_b) = a_held_and_b_queued(&f);
    worker.send(Command::HoldQueue(true)).unwrap();
    worker.send(Command::Cancel).unwrap();
    let a = job_progress(&rx, &card_a, |p| p.phase.is_terminal());
    assert_eq!(a.phase, Phase::Cancelled);
    // B waits: no progress of B, and the queue is not emptied.
    let deadline = std::time::Instant::now() + Duration::from_millis(800);
    while let Ok(event) =
        rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
    {
        match event {
            crate::service::IoEvent::Ingest(Event::Progress(p)) => {
                assert_ne!(p.source.as_deref(), Some(card_b.as_path()), "{p:?}")
            }
            crate::service::IoEvent::Ingest(Event::Queue(q)) => {
                assert_eq!(q.len(), 1, "{q:?}")
            }
            _ => {}
        }
    }
    assert!(!f.temp.path().join("library/B_0001.mov").exists());
    worker.send(Command::HoldQueue(false)).unwrap();
    let b = job_progress(&rx, &card_b, |p| p.phase.is_terminal());
    assert_eq!(b.phase, Phase::Completed, "{b:?}");
    worker.stop().unwrap();
    assert!(f.temp.path().join("library/B_0001.mov").is_file());
}

fn time_group(day: &str, label: &str, ids: &[usize]) -> TimeGroup {
    TimeGroup {
        month: day[..7].into(),
        day: day.into(),
        label: label.into(),
        ids: ids.to_vec(),
    }
}

fn at(day: &str, hm: &str) -> chrono::NaiveDateTime {
    chrono::NaiveDateTime::parse_from_str(&format!("{day} {hm}"), "%Y-%m-%d %H:%M").unwrap()
}

#[test]
fn timeline_labels_the_start_of_each_session_in_camera_time() {
    let fixture = Fixture::new();
    let times = ["18:27", "18:29", "18:31", "19:31", "20:32"];
    for i in 0..times.len() {
        fixture.write(&format!("{i}.mov"), b"video");
    }
    let mut scan = fixture.scan();
    for (group, time) in scan.groups.iter_mut().zip(times) {
        group.capture_ms = at("2026-10-31", time).and_utc().timestamp_millis();
        group.photo.captured_offset = Some("+05:30".into());
    }
    // Local midnight starts a new session even across a two-minute gap.
    // Exactly one hour stays in that session, 61 minutes starts the next.
    let sessions = timeline(&scan, 60);
    let labels: Vec<_> = sessions
        .iter()
        .map(|s| {
            (
                s.month.as_str(),
                s.day.as_str(),
                s.label.as_str(),
                s.ids.len(),
            )
        })
        .collect();
    assert_eq!(
        labels,
        [
            ("2026-10", "2026-10-31", "23:57", 2),
            ("2026-11", "2026-11-01", "00:01", 2),
            ("2026-11", "2026-11-01", "02:02", 1),
        ]
    );
}

#[test]
fn overnight_plans_rebuild_folders_and_sessions_when_the_cutoff_changes() {
    let f = Fixture::new();
    for name in ["A.JPG", "B.JPG", "C.JPG", "D.JPG"] {
        f.write(name, name.as_bytes());
    }
    let mut scan = f.scan();
    for (g, stamp) in scan.groups.iter_mut().zip([
        "2026-12-31T23:55:00-08:00",
        "2027-01-01T00:15:00-08:00",
        "2027-01-01T02:59:59-08:00",
        "2027-01-01T03:00:00-08:00",
    ]) {
        g.capture_ms = chrono::DateTime::parse_from_rfc3339(stamp)
            .unwrap()
            .timestamp_millis();
        g.photo.captured_offset = Some("-08:00".into());
    }
    let mut options = queue_options(&f);
    options.folder_template = "{YYYY}/{date}".into();
    options.file_template = "{date}_{time}_{seq_day:3}".into();
    let mut previous = None;
    for (shoot, hour) in [(false, 3), (true, 3), (true, 0), (true, 3), (false, 3)] {
        options.day_start_hour = hour;
        options.group_by_shoot_day = shoot;
        let result =
            plan_with_previous(&scan, options.clone(), Default::default(), previous).unwrap();
        let fresh = plan(&scan, options.clone(), Default::default()).unwrap();
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            serde_json::to_value(&fresh).unwrap()
        );
        let sessions: Vec<_> = result
            .timeline
            .iter()
            .map(|s| {
                (
                    s.month.as_str(),
                    s.day.as_str(),
                    s.label.as_str(),
                    s.ids.len(),
                )
            })
            .collect();
        let path = &result.groups[1].files[0].relative;
        if shoot && hour == 3 {
            assert_eq!(
                sessions,
                [
                    ("2026-12", "2026-12-31", "23:55", 2),
                    ("2026-12", "2026-12-31", "02:59", 1),
                    ("2027-01", "2027-01-01", "03:00", 1),
                ]
            );
            assert_eq!(path, Path::new("2026/2026-12-31/2027-01-01_001500_002.JPG"));
            assert_eq!(
                result.groups[3].files[0].relative,
                Path::new("2027/2027-01-01/2027-01-01_030000_001.JPG")
            );
        } else {
            assert_eq!(
                sessions,
                [
                    ("2026-12", "2026-12-31", "23:55", 1),
                    ("2027-01", "2027-01-01", "00:15", 1),
                    ("2027-01", "2027-01-01", "02:59", 2),
                ]
            );
            assert_eq!(path.parent(), Some(Path::new("2027/2027-01-01")));
            let seq = if hour == 0 { "001" } else { "002" };
            assert!(path.ends_with(format!("2027-01-01_001500_{seq}.JPG")));
        }
        previous = Some(result);
    }
}

#[test]
fn adjacent_links_match_exhaustive_session_membership_for_every_cutoff() {
    // Independent reference: compare each shot to every member of the open
    // session. A close neighbor may be present long after the first photo.
    let mut time = at("2028-02-29", "21:45");
    let captures: Vec<_> = (0..180)
        .map(|i| {
            time += chrono::Duration::milliseconds(
                [0, 1, 899_999, 900_000, 900_001, 3_600_000, 3_600_001][i % 7],
            );
            time
        })
        .collect();
    for hour in 0..24 {
        for gap in [1, 15, 30, 60, 120, 1440] {
            let day =
                |t: chrono::NaiveDateTime| (t - chrono::Duration::hours(i64::from(hour))).date();
            let mut expected: Vec<Vec<usize>> = Vec::new();
            for (i, &t) in captures.iter().enumerate() {
                if !expected.last().is_some_and(|members| {
                    members.iter().any(|&j| {
                        day(captures[j]) == day(t)
                            && (t - captures[j]).num_milliseconds() <= i64::from(gap) * 60_000
                    })
                }) {
                    expected.push(Vec::new());
                }
                expected.last_mut().unwrap().push(i);
            }
            let actual = timeline_from_times(captures.iter().copied().enumerate(), gap, hour);
            assert_eq!(actual.len(), expected.len());
            for (session, ids) in actual.iter().zip(expected) {
                assert_eq!(session.day, day(captures[ids[0]]).to_string());
                assert_eq!(session.ids, ids, "hour {hour}, gap {gap}");
            }
        }
    }
}

#[test]
fn timeline_days_put_one_header_over_each_days_sessions() {
    // Sun 25 Oct: 00:52 (3 photos) and 09:33 (2); Fri 27 Nov: 09:45–10:30, 12:30.
    let groups = [
        time_group("2026-10-25", "00:52", &[0, 1, 2]),
        time_group("2026-10-25", "09:33", &[3, 4]),
        time_group("2026-11-27", "09:45", &[5, 6, 7]),
        time_group("2026-11-27", "12:30", &[8]),
    ];
    let times = [
        at("2026-10-25", "00:52"),
        at("2026-10-25", "00:58"),
        at("2026-10-25", "01:10"),
        at("2026-10-25", "09:33"),
        at("2026-10-25", "09:33"),
        at("2026-11-27", "09:45"),
        at("2026-11-27", "10:02"),
        at("2026-11-27", "10:30"),
        at("2026-11-27", "12:30"),
    ];
    let days = timeline_days(&groups, |id| Some(times[id]));
    assert_eq!(
        days.iter().map(|d| d.day.as_str()).collect::<Vec<_>>(),
        ["2026-10-25", "2026-11-27"],
        "one header per day, never one per session"
    );
    assert_eq!(days[0].total(), 5);
    assert_eq!(days[1].total(), 4);
    assert_eq!(days[0].ids().collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
    let labels: Vec<Vec<String>> = days
        .iter()
        .map(|d| {
            d.sessions
                .iter()
                .map(TimelineSession::range_label)
                .collect()
        })
        .collect();
    assert_eq!(
        labels,
        [
            vec!["00:52–01:10".to_string(), "09:33".to_string()],
            vec!["09:45–10:30".to_string(), "12:30".to_string()],
        ]
    );
}

#[test]
fn timeline_days_count_only_what_the_filter_shows() {
    let groups = [
        time_group("2026-10-25", "00:52", &[0, 1]),
        time_group("2026-10-25", "09:33", &[2, 3]),
        time_group("2026-11-27", "09:45", &[4]),
    ];
    let times = [
        at("2026-10-25", "00:52"),
        at("2026-10-25", "01:40"),
        at("2026-10-25", "09:33"),
        at("2026-10-25", "09:50"),
        at("2026-11-27", "09:45"),
    ];
    // "New" hides 1 (already imported), the whole 09:33 session and 27 Nov.
    let shown = [0usize];
    let days = timeline_days(&groups, |id| shown.contains(&id).then(|| times[id]));
    assert_eq!(days.len(), 1, "a day with nothing shown has no header");
    assert_eq!(days[0].sessions.len(), 1, "an empty session is dropped");
    assert_eq!(days[0].total(), 1);
    // The range narrows to what is shown.
    assert_eq!(days[0].sessions[0].range_label(), "00:52");
    assert!(timeline_days(&groups, |_| None).is_empty());
}

#[test]
fn timeline_days_merge_a_day_split_across_groups_and_follow_the_gap() {
    // Groups arrive in capture order, but an offset can interleave a day.
    let groups = [
        time_group("2026-10-25", "08:00", &[0]),
        time_group("2026-10-26", "07:00", &[1]),
        time_group("2026-10-25", "23:30", &[2]),
    ];
    let times = [
        at("2026-10-25", "08:00"),
        at("2026-10-26", "07:00"),
        at("2026-10-25", "23:30"),
    ];
    let days = timeline_days(&groups, |id| Some(times[id]));
    assert_eq!(days.len(), 2);
    assert_eq!(days[0].day, "2026-10-25");
    assert_eq!(days[0].sessions.len(), 2);
    assert_eq!(days[0].total(), 2);
    // Built from a real scan: a wider gap folds sessions, never days.
    let fixture = Fixture::new();
    fixture.write("A.mov", b"first video");
    fixture.write("B.mov", b"second video");
    let scan = fixture.scan();
    assert_eq!(scan.groups.len(), 2);
    let lookup: HashMap<usize, &IngestGroup> = scan.groups.iter().map(|g| (g.id, g)).collect();
    for gap in [15, 120] {
        let days = timeline_days(&timeline(&scan, gap), |id| {
            lookup.get(&id).map(|g| naming::wall_time(g))
        });
        assert_eq!(
            days.iter().map(TimelineDay::total).sum::<usize>(),
            scan.groups.len()
        );
        let mut keys: Vec<_> = days.iter().map(|d| d.day.clone()).collect();
        keys.dedup();
        assert_eq!(keys.len(), days.len());
    }
}

#[test]
fn preflight_checks_each_member_against_only_the_selected_folder_trees() {
    let f = Fixture::new();
    f.write("A.mov", b"video");
    let second = f.temp.path().join("card2");
    let nested = second.join("DCIM/100MEDIA");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("B.jpg"), b"photo").unwrap();
    let sidecar = nested.join("B.xmp");
    fs::write(&sidecar, b"sidecar").unwrap();
    let scan = scan_folders(
        &[f.source.clone(), second],
        &f.catalog,
        |_| {},
        &Control::default(),
    )
    .unwrap();
    let mut plan = plan(&scan, queue_options(&f), SequenceState::default()).unwrap();
    preflight(&plan, &Capacity).unwrap();

    // This sibling shares a string prefix with both selected roots.
    let outside = f.temp.path().join("card20/B.xmp");
    fs::create_dir(outside.parent().unwrap()).unwrap();
    fs::write(&outside, b"sidecar").unwrap();
    plan.groups
        .iter_mut()
        .flat_map(|g| &mut g.files)
        .find(|file| file.source.path == sidecar)
        .unwrap()
        .source
        .path = outside;
    let error = preflight(&plan, &Capacity).unwrap_err();
    assert_eq!(error.to_string(), "Source outside scan root");
}

#[test]
fn nested_selected_roots_watch_their_own_volumes_in_any_capture_order() {
    let f = Fixture::new();
    let child = f.source.join("day");
    fs::create_dir(&child).unwrap();
    f.write("frame.jpg", b"photo");
    f.write("day/clip.mov", b"video");
    let mut plan = f.plan();
    assert_eq!(plan.groups.len(), 2);
    plan.additional_sources.push(child.clone());
    for group in &mut plan.groups {
        group.group.volume = if group.group.primary.path.starts_with(&child) {
            "uuid:child"
        } else {
            "uuid:parent"
        }
        .into();
    }
    plan.groups.sort_by_key(|group| group.group.volume.clone());
    struct TwoVolumes;
    impl CopyHooks for TwoVolumes {
        fn volume_identity(&self, path: &Path) -> String {
            if path.ends_with("day") {
                "uuid:child"
            } else {
                "uuid:parent"
            }
            .into()
        }
    }
    let control = Control::default();
    let watch = super::copy::SourceWatch::new(&plan, &TwoVolumes, &control);
    assert!(watch.present());
    assert!(watch.identity().is_none());
    fs::rename(&child, f.source.join("away")).unwrap();
    assert!(!watch.present());
    assert!(!watch.relocate());
}
