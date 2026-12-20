//! Release workloads outside GPUI. Run serially with --ignored --nocapture --test-threads=1.
use shadowroom::{
    catalog::Catalog,
    duplicates::ScanPhase,
    model::Photo,
    rename::{RenameOptions, occupied_on_disk, plan},
    service::{CATALOG_FILE, IoCommand, IoEvent, start_io},
    settings::Settings,
};
use std::time::{Duration, Instant};

#[test]
#[ignore = "100k catalog with 2,048 on-disk photos"]
fn selection_timing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("shoot");
    std::fs::create_dir(&root).unwrap();
    let catalog = Catalog::open(&dir.path().join(CATALOG_FILE)).unwrap();
    // Only the selected shoot needs files. Make each pair identical, with
    // distinct content across pairs, so the scan must verify all 64 matches.
    for batch in 0..100 {
        let mut photos = Vec::new();
        for n in batch * 1000..(batch + 1) * 1000 {
            let filename = format!("IMG_{n:06}.bmp");
            let path = if n < 2048 {
                let path = root.join(&filename);
                let color = image::Rgb([(n / 2) as u8, (n / 512) as u8, 128]);
                image::RgbImage::from_pixel(16, 16, color)
                    .save(&path)
                    .unwrap();
                path
            } else {
                dir.path().join(format!("other/{batch}")).join(&filename)
            };
            photos.push(Photo {
                filename,
                folder: path.parent().unwrap().display().to_string(),
                path,
                captured_at: Some(1_780_000_000_000 + n),
                camera: "NIKON Z 8".into(),
                lens: "NIKKOR Z 24-120mm f/4 S".into(),
                width: 16,
                height: 16,
                ..Default::default()
            });
        }
        catalog.upsert_photos(&photos).unwrap();
    }
    drop(catalog);
    let start = Instant::now();
    let (commands, events, photos, _) = start_io(
        dir.path().into(),
        Settings {
            auto_discover_drives: false,
            grouping_mode: "off".into(),
            ..Default::default()
        },
        None,
    );
    let wait = Duration::from_secs(30);
    let (ack, done) = crossbeam_channel::bounded(1);
    commands.send(IoCommand::Flush(ack)).unwrap();
    done.recv_timeout(wait).unwrap();
    eprintln!("Catalog startup: {:?}", start.elapsed());
    let snapshot = photos.lock().unwrap().take().unwrap();
    assert_eq!(snapshot.upserts.len(), 100_000);
    let ids: Vec<_> = snapshot
        .upserts
        .iter()
        .filter(|p| p.path.starts_with(&root))
        .map(|p| p.id)
        .collect();
    assert_eq!(ids.len(), 2048);
    drop(snapshot);
    let start = Instant::now();
    commands
        .send(IoCommand::ScanDuplicates {
            id: 1,
            ids: ids[..128].to_vec(),
        })
        .unwrap();
    loop {
        if let IoEvent::DuplicateScan(scan) = events.recv_timeout(wait).unwrap()
            && !scan.phase.is_active()
        {
            eprintln!("Scan 128: {:?}", start.elapsed());
            assert_eq!(scan.phase, ScanPhase::Completed);
            assert_eq!(
                (scan.total, scan.total_groups(), scan.total_photos()),
                (128, 64, 128)
            );
            assert!(scan.errors.is_empty());
            break;
        }
    }
    for count in [1, 128, 2048] {
        let start = Instant::now();
        commands
            .send(IoCommand::PrepareRename {
                token: 2,
                ids: ids[..count].to_vec(),
                library_root: root.clone(),
            })
            .unwrap();
        let sources = loop {
            if let IoEvent::RenamePrepared { result, .. } = events.recv_timeout(wait).unwrap() {
                break result.unwrap();
            }
        };
        eprintln!("Prepare {count}: {:?}", start.elapsed());
        assert_eq!(sources.sources.len(), count);
        for template in ["{date}_{seq_day:4}", "{date}"] {
            let options = RenameOptions {
                file_template: template.into(),
                folder_template: String::new(),
                move_folders: false,
                job_code: String::new(),
                day_start_hour: 0,
                group_by_shoot_day: false,
                now_ms: 0,
            };
            let start = Instant::now();
            let preview = plan(&sources, &options, occupied_on_disk).unwrap();
            eprintln!("Preview {count} {template}: {:?}", start.elapsed());
            assert_eq!(preview.groups.len(), count);
            assert_eq!(
                preview.suffixed(),
                if template == "{date}" { count - 1 } else { 0 }
            );
        }
    }
    let (ack, done) = crossbeam_channel::bounded(1);
    commands.send(IoCommand::Shutdown(ack)).unwrap();
    done.recv_timeout(wait).unwrap();
}

/// Time only the overlay on a detailed opaque 24 MP image. Compare the output
/// hash between builds. Image generation and BGRA conversion are untimed.
#[test]
#[ignore = "24 megapixel overlay"]
fn focus_peaking_timing() {
    use rand::{RngCore, SeedableRng};
    let (w, h) = (6000, 4000);
    let mut rgba = vec![0; w * h * 4];
    rand::rngs::StdRng::seed_from_u64(734).fill_bytes(&mut rgba);
    for (i, p) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i % w, i / w);
        let level = (((x + y) / 37 + x / 31 + y / 23) % 4) as u8 * 53;
        for channel in &mut p[..3] {
            *channel = level + (*channel & 31);
        }
        p[3] = 255;
    }
    let mut bgra = rgba.clone();
    for p in bgra.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    let start = Instant::now();
    shadowroom::peaking::highlight(&rgba, &mut bgra, w as u32, h as u32);
    eprintln!("Peaking 24MP: {:?}", start.elapsed());
    eprintln!("BGRA BLAKE3: {}", blake3::hash(&bgra));
}
