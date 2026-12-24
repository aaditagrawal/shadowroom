use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

fn plan(root: &Path, names: &[&str], kind: ExportKind) -> ExportPlan {
    let photos = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let folder = root.join(format!("card-{i}"));
            fs::create_dir(&folder).unwrap();
            let path = folder.join(name);
            fs::write(&path, [i as u8]).unwrap();
            Photo {
                path,
                id: i as i64 + 1,
                size_bytes: 1,
                ..Default::default()
            }
        })
        .collect();
    ExportPlan {
        photos,
        destination: root.join("out"),
        video_destination: None,
        kind,
        source_roots: Vec::new(),
    }
}

fn partial(plan: ExportPlan, sync: &SyncFile<'_>) -> PicksReport {
    let error = plan.execute_with_sync(sync).unwrap_err();
    let failure = error.downcast_ref::<ExportFailure>().unwrap();
    let report: PicksReport =
        serde_json::from_slice(&fs::read(&failure.manifest_path).unwrap()).unwrap();
    assert_eq!(report.state, ManifestState::PartialFailure);
    assert_eq!(failure.completed, report.completed_files);
    report
}

#[test]
fn out_of_order_sync_completion_keeps_the_verified_manifest_in_plan_order() {
    let dir = tempfile::tempdir().unwrap();
    let plan = plan(
        dir.path(),
        &["first.jpg", "second.jpg"],
        ExportKind::Selection,
    );
    // These members must stay together even if the batch age limit passes.
    fs::write(plan.photos[0].path.with_extension("xmp"), b"edit").unwrap();
    let out = plan.destination.clone();
    let (finished, second) = bounded(1);
    let count = plan
        .execute_with_sync(&|path, file| {
            if path.ends_with("first.jpg") {
                second.recv_timeout(Duration::from_secs(5))?;
                file.sync_all()?;
            } else if path.ends_with("first.xmp") {
                file.sync_all()?;
                finished.send(())?;
            } else {
                file.sync_all()?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(count, 3);
    let report: PicksReport =
        serde_json::from_slice(&fs::read(out.join("shadowroom-selection-manifest.json")).unwrap())
            .unwrap();
    assert_eq!(report.groups[0].photo_id, 1);
    assert_eq!(report.groups[1].photo_id, 2);
    assert_eq!(report.groups[0].files[0].kind, FileKind::Original);
    assert_eq!(report.groups[0].files[1].kind, FileKind::Sidecar);
}

#[test]
fn picker_counts_shared_sidecars_once_per_export_group() {
    let root = tempfile::tempdir().unwrap();
    let mut plan = plan(root.path(), &["frame.nef"], ExportKind::Selection);
    let raw = &plan.photos[0].path;
    let jpeg = raw.with_extension("jpg");
    let other = raw.with_extension("cr2");
    fs::write(&jpeg, b"jpeg").unwrap();
    fs::write(&other, b"other").unwrap();
    fs::write(raw.with_extension("xmp"), b"edits").unwrap();
    plan.photos[0].companion_path = Some(jpeg);
    plan.photos.push(Photo {
        id: 2,
        path: other,
        ..Default::default()
    });
    let sidecars =
        export_sidecar_count_by_group(plan.photos.iter().map(|photo| {
            std::iter::once(photo.path.as_path()).chain(photo.companion_path.as_deref())
        }));
    assert_eq!(sidecars, 2);
    let out = plan.destination.clone();
    assert_eq!(plan.execute().unwrap(), 3 + sidecars);
    for name in ["frame.xmp", "frame-1.xmp"] {
        assert_eq!(fs::read(out.join(name)).unwrap(), b"edits");
    }
}

#[test]
fn sync_failure_releases_a_shared_sidecar_before_a_later_single_captures_the_name() {
    let dir = tempfile::tempdir().unwrap();
    let plan = plan(
        dir.path(),
        &["shot.jpg", "shot.nef", "shot.nef"],
        ExportKind::Selection,
    );
    for (i, photo) in plan.photos[..2].iter().enumerate() {
        fs::write(photo.path.with_extension("xmp"), [i as u8]).unwrap();
    }
    let out = plan.destination.clone();
    let report = partial(plan, &|path, file| {
        if path.ends_with("shot.jpg") {
            bail!("simulated writeback failure");
        }
        Ok(file.sync_all()?)
    });
    assert_eq!(report.failed_groups, 1);
    assert_eq!(report.completed_files, 3);
    assert_eq!(report.groups[0].files[0].status, FileStatus::Failed);
    assert_eq!(report.groups[0].files[1].status, FileStatus::RolledBack);
    assert_eq!(report.groups[1].basename.as_deref(), Some("shot"));
    assert_eq!(report.groups[2].basename.as_deref(), Some("shot-1"));
    assert_eq!(fs::read(out.join("shot.nef")).unwrap(), [1]);
    assert_eq!(fs::read(out.join("shot.xmp")).unwrap(), [1]);
    assert_eq!(fs::read(out.join("shot-1.nef")).unwrap(), [2]);
    assert!(!out.join("shot.jpg").exists());
}

#[test]
fn failed_sync_does_not_hide_later_independent_or_flattened_xmps() {
    let dir = tempfile::tempdir().unwrap();
    let mut plan = plan(
        dir.path(),
        &["shot.nef", "shot.jpg", "other.nef", "shot.nef"],
        ExportKind::Xmp,
    );
    plan.photos[1].flag = Flag::Reject;
    plan.photos[1].rating = 5;
    let failed = AtomicBool::new(false);
    let out = plan.destination.clone();
    let error = plan
        .execute_with_sync(&|path, file| {
            if path.ends_with("shot.xmp") && !failed.swap(true, Ordering::SeqCst) {
                bail!("simulated writeback failure");
            }
            Ok(file.sync_all()?)
        })
        .unwrap_err();
    let failure = error.downcast_ref::<ExportFailure>().unwrap();
    assert_eq!(failure.completed, 3);
    let rows: Vec<XmpEntry> =
        serde_json::from_slice(&fs::read(&failure.manifest_path).unwrap()).unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].status, XmpStatus::Failed);
    assert!(rows[0].sidecar.is_none() && rows[0].bytes.is_none() && rows[0].blake3.is_none());
    assert_eq!(rows[1].sidecar.as_deref(), Some("shot.xmp"));
    assert_eq!(rows[2].sidecar.as_deref(), Some("other.xmp"));
    assert_eq!(rows[3].sidecar.as_deref(), Some("shot-1.xmp"));
    assert!(!out.join("shot-2.xmp").exists());
    for (index, row) in rows.iter().enumerate().skip(1) {
        let xml = fs::read_to_string(out.join(row.sidecar.as_ref().unwrap())).unwrap();
        assert_eq!(row.photo_id as usize, index + 1);
        assert_eq!(row.status, XmpStatus::Written);
        assert_eq!(row.bytes, Some(xml.len()));
        assert_eq!(
            row.blake3,
            Some(blake3::hash(xml.as_bytes()).to_hex().to_string())
        );
        assert_eq!(xml.contains("xmp:Rating=\"-1\""), index == 1);
        assert_eq!(xml.contains("shadowroom:PriorRating=\"5\""), index == 1);
        assert_eq!(xml.contains("shadowroom:Flag=\"reject\""), index == 1);
    }
}

#[test]
fn original_and_output_replacements_during_sync_do_not_pass_verification_or_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let plan = plan(
        dir.path(),
        &["source.jpg", "output.jpg", "changed.nef", "good.jpg"],
        ExportKind::Picks,
    );
    let source = plan.photos[0].path.clone();
    let out = plan.destination.clone();
    let report = partial(plan, &|path, file| {
        file.sync_all()?;
        if path.ends_with("source.jpg") {
            let modified = fs::metadata(&source)?.modified()?;
            fs::rename(&source, source.with_extension("old"))?;
            fs::write(&source, [42])?;
            OpenOptions::new()
                .write(true)
                .open(&source)?
                .set_modified(modified)?;
        } else if path.ends_with("output.jpg") {
            fs::rename(path, path.with_extension("old"))?;
            fs::write(path, [1])?; // Identical data, different reservation.
        } else if path.ends_with("changed.nef") {
            fs::write(path, [43])?;
        }
        Ok(())
    });
    assert_eq!(report.completed_files, 1);
    assert_eq!(report.failed_groups, 3);
    assert_eq!(report.groups[0].files[0].status, FileStatus::Failed);
    assert_eq!(report.groups[1].files[0].status, FileStatus::CleanupFailed);
    assert!(report.groups[1].files[0].output_retained);
    assert_eq!(report.groups[2].files[0].status, FileStatus::Failed);
    assert_eq!(report.groups[3].files[0].status, FileStatus::Verified);
    assert!(!out.join("source.jpg").exists());
    assert!(!out.join("changed.nef").exists());
    assert_eq!(fs::read(source).unwrap(), [42]);
    assert_eq!(fs::read(out.join("output.jpg")).unwrap(), [1]);
    assert_eq!(fs::read(out.join("good.jpg")).unwrap(), [3]);
}

#[test]
fn a_replaced_running_manifest_is_left_alone_and_completed_count_is_returned() {
    let dir = tempfile::tempdir().unwrap();
    let plan = plan(dir.path(), &["one.jpg"], ExportKind::Selection);
    let out = plan.destination.clone();
    let path = out.join("shadowroom-selection-manifest.json");
    let error = plan
        .execute_with_sync(&|_, file| {
            file.sync_all()?;
            let running: RunningManifest = serde_json::from_slice(&fs::read(&path)?)?;
            assert_eq!(running.state, ManifestState::Running);
            fs::rename(&path, out.join("previous.json"))?;
            fs::write(&path, "someone else's manifest")?;
            Ok(())
        })
        .unwrap_err();
    let failure = error.downcast_ref::<ExportFailure>().unwrap();
    assert_eq!(failure.completed, 1);
    assert_eq!(failure.manifest_path, path);
    assert_eq!(fs::read_to_string(path).unwrap(), "someone else's manifest");
    assert_eq!(fs::read(out.join("one.jpg")).unwrap(), [0]);
    assert_eq!(fs::read_dir(&out).unwrap().count(), 3);
}

#[test]
fn a_window_reuses_only_identical_name_probes_and_rechecks_older_files_after_commit() {
    let dir = tempfile::tempdir().unwrap();
    let plan = plan(dir.path(), &["same.jpg"; 3], ExportKind::Selection);
    let out = &plan.destination;
    fs::create_dir(out).unwrap();
    fs::write(out.join("same.jpg"), b"before").unwrap();
    for n in 1..128 {
        fs::write(out.join(format!("same-{n}.jpg")), b"before").unwrap();
    }
    let mut batch = Batch::default();
    let mut cache = SidecarCache::default();
    let (jobs, receiver) = bounded(1);
    drop(receiver);
    let sync = |_: &Path, file: &fs::File| Ok(file.sync_all()?);
    for photo in &plan.photos[..2] {
        let mut group = Group::new(photo, out, false, &mut cache);
        let reserved = batch.reserve(&group).unwrap().unwrap();
        group.assign(reserved);
        group.write(None, &jobs, &sync);
        batch.pending.push(group);
    }
    let key = batch.pending[0].key;
    assert_eq!(batch.names[&key].attempts.get(), 130);
    batch.drain(&sync, &mut |report| {
        assert_eq!(report.status, GroupStatus::Verified)
    });
    fs::remove_file(out.join("same.jpg")).unwrap();
    let third = Group::new(&plan.photos[2], out, false, &mut cache);
    let reserved = batch.reserve(&third).unwrap().unwrap();
    assert_eq!(reserved.number, 0);
    assert_eq!(fs::read(out.join("same-128.jpg")).unwrap(), [0]);
    assert_eq!(fs::read(out.join("same-129.jpg")).unwrap(), [1]);
}

#[test]
fn flattened_names_and_manifest_order_survive_multiple_windows_and_an_occupied_prefix() {
    let dir = tempfile::tempdir().unwrap();
    const COUNT: usize = WINDOW * 2 + 3;
    let plan = plan(dir.path(), &["same.jpg"; COUNT], ExportKind::Selection);
    let out = plan.destination.clone();
    fs::create_dir(&out).unwrap();
    fs::write(out.join("same.jpg"), b"older").unwrap();
    assert_eq!(plan.execute().unwrap(), COUNT);
    assert_eq!(fs::read(out.join("same.jpg")).unwrap(), b"older");
    let report: PicksReport =
        serde_json::from_slice(&fs::read(out.join("shadowroom-selection-manifest.json")).unwrap())
            .unwrap();
    assert_eq!(report.completed_files, COUNT);
    assert_eq!(report.groups.len(), COUNT);
    for (i, group) in report.groups.iter().enumerate() {
        assert_eq!(group.photo_id, (i + 1) as i64);
        assert_eq!(group.status, GroupStatus::Verified);
        let file = &group.files[0];
        let path = out.join(format!("same-{}.jpg", i + 1));
        assert_eq!(file.destination.as_deref(), Some(path.as_path()));
        assert_eq!(fs::read(path).unwrap(), [i as u8]);
        assert_eq!(
            file.blake3,
            Some(blake3::hash(&[i as u8]).to_hex().to_string())
        );
    }
}

/// Good test: caught the exporter keeping a name reserved after a copy failed.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_copy_releases_a_name_too_long_to_suffix() {
    let dir = tempfile::tempdir().unwrap();
    let name = format!("{}.jpg", "x".repeat(251));
    let plan = plan(dir.path(), &[&name, &name], ExportKind::Selection);
    let out = plan.destination.clone();
    let failed = AtomicBool::new(false);
    let report = partial(plan, &|_, file| {
        if !failed.swap(true, Ordering::SeqCst) {
            bail!("simulated writeback failure");
        }
        Ok(file.sync_all()?)
    });
    assert_eq!(report.failed_groups, 1);
    assert_eq!(report.completed_files, 1);
    assert_eq!(report.groups[1].status, GroupStatus::Verified);
    assert_eq!(fs::read(out.join(name)).unwrap(), [1]);
}

#[test]
#[ignore = "times a complete selection and XMP export with occupied names and a warm file cache"]
fn benchmark_verified_export_batches() {
    const COUNT: usize = 256;
    const TAKEN: usize = 1024;
    let root = tempfile::tempdir().unwrap();
    let mut source = plan(root.path(), &["frame.jpg"; COUNT], ExportKind::Selection);
    for (i, photo) in source.photos.iter_mut().enumerate() {
        fs::write(&photo.path, [i as u8; 4096]).unwrap();
        photo.size_bytes = 4096;
    }
    let db = Catalog::open(&root.path().join("catalog.sqlite3")).unwrap();
    assert_eq!(db.upsert_photos(&source.photos).unwrap(), COUNT);
    // Indexing assigns IDs in path order (card-10 precedes card-2). As with
    // the serial exporter, collision suffixes follow catalog ID order.
    let photos = db.photos().unwrap();
    let ids: Vec<_> = photos.iter().map(|p| p.id).collect();
    for (kind, ext) in [(ExportKind::Selection, "jpg"), (ExportKind::Xmp, "xmp")] {
        let out = root.path().join(ext);
        fs::create_dir(&out).unwrap();
        let path = |i| {
            if i == 0 {
                out.join(format!("frame.{ext}"))
            } else {
                out.join(format!("frame-{i}.{ext}"))
            }
        };
        for i in 0..TAKEN {
            fs::write(path(i), b"older").unwrap();
        }
        let start = Instant::now();
        let count = db
            .prepare_export_kind(&out, kind, &ids)
            .unwrap()
            .execute()
            .unwrap();
        let elapsed = start.elapsed();
        assert_eq!(count, COUNT);
        assert_eq!(fs::read_dir(&out).unwrap().count(), TAKEN + COUNT + 1);
        for i in 0..TAKEN {
            assert_eq!(fs::read(path(i)).unwrap(), b"older");
        }
        if kind == ExportKind::Xmp {
            let manifest: Vec<XmpEntry> = serde_json::from_slice(
                &fs::read(out.join("shadowroom-xmp-manifest.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(manifest.len(), COUNT);
            for (i, (photo, entry)) in photos.iter().zip(&manifest).enumerate() {
                let target = path(i + TAKEN);
                assert_eq!(entry.photo_id, photo.id);
                assert_eq!(entry.source, photo.path);
                assert_eq!(
                    entry.sidecar.as_deref(),
                    target.file_name().unwrap().to_str()
                );
                assert_eq!(fs::read(target).unwrap(), xmp(photo).as_bytes());
            }
        } else {
            let manifest: PicksReport = serde_json::from_slice(
                &fs::read(out.join("shadowroom-selection-manifest.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(manifest.groups.len(), COUNT);
            for (i, (photo, group)) in photos.iter().zip(&manifest.groups).enumerate() {
                let target = path(i + TAKEN);
                assert_eq!(group.photo_id, photo.id);
                assert_eq!(group.original, photo.path);
                assert_eq!(group.files[0].destination.as_ref(), Some(&target));
                assert_eq!(fs::read(target).unwrap(), fs::read(&photo.path).unwrap());
            }
        }
        eprintln!("{kind:?}: {COUNT} files after {TAKEN} occupied names in {elapsed:?}");
    }
}
