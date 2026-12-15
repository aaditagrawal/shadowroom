//! Fast first paint for Import. A camera JPEG's EXIF thumbnail is a temporary,
//! memory-only image. Keep the normal pipeline responsible for final pixels.
use super::*;

const PREFIX_BYTES: usize = 128 * 1024;
const PROBE_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn is_jpeg(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg"))
}

pub(super) fn try_import_camera_thumbnail(shared: &Arc<Shared>, task: &Task) -> bool {
    let source = &task.key.source;
    if !(PREFIX_BYTES as u64..=SOURCE_LIMIT).contains(&source.size) || !is_jpeg(&source.path) {
        return false;
    }
    let Ok(mut permit) = reserve(shared, task, PROBE_BYTES) else {
        return false;
    };
    let Ok(mut file) = File::open(&source.path) else {
        return false;
    };
    if !file.metadata().is_ok_and(|meta| meta.len() == source.size) {
        return false;
    }
    let mut prefix = vec![0; PREFIX_BYTES];
    if file.read_exact(&mut prefix).is_err() {
        return false;
    }
    let preview = camera_thumbnail(&prefix);
    drop(prefix);
    let mut state = shared.state.lock().unwrap();
    state.stats.camera_thumbnail_bytes += PREFIX_BYTES as u64;
    if !current(shared, task) {
        return true;
    }
    let Some(preview) = preview else {
        return false;
    };
    let mut key = task.key.clone();
    key.camera_thumbnail = true;
    settle_display(shared, &mut state);
    permit.transfer(&mut state, preview.byte_len());
    if !state.insert_preview(key.clone(), Arc::new(preview)) {
        return false;
    }
    state.mark_fresh(&key);
    state.stats.camera_thumbnails += 1;
    true
}

fn camera_thumbnail(prefix: &[u8]) -> Option<Preview> {
    if !prefix.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    // Read only the image named by IFD1, with offsets bounded to APP1. An
    // arbitrary embedded JPEG (maker notes, MPO, etc.) may be a different shot.
    let exif = exif::Reader::new()
        .read_from_container(&mut Cursor::new(prefix))
        .ok()?;
    let field = |tag, ifd| exif.get_field(tag, ifd)?.value.get_uint(0);
    let offset = field(exif::Tag::JPEGInterchangeFormat, exif::In::THUMBNAIL)? as usize;
    let length = field(exif::Tag::JPEGInterchangeFormatLength, exif::In::THUMBNAIL)? as usize;
    let encoded = exif.buf().get(offset..offset.checked_add(length)?)?;
    let orientation = |ifd| field(exif::Tag::Orientation, ifd).filter(|n| (1..=8).contains(n));
    let primary = orientation(exif::In::PRIMARY).unwrap_or(1);
    let rotation = orientation(exif::In::THUMBNAIL).unwrap_or(primary);
    let dimensions = |bytes: &[u8], orientation| {
        let mut reader = jpeg_decoder::Decoder::new(Cursor::new(bytes));
        reader.read_info().ok()?;
        let info = reader.info()?;
        let (w, h) = (u32::from(info.width), u32::from(info.height));
        validate_dimensions(w, h).ok()?;
        Some(if (5..=8).contains(&orientation) {
            (h, w)
        } else {
            (w, h)
        })
    };
    let (width, height) = dimensions(prefix, primary)?;
    let (w, h) = dimensions(encoded, rotation)?;
    // Reject icons, suspicious dimensions, and crops inconsistent with the
    // source. Both short-lived headers and thumbnail pixels fit the permit.
    if w.min(h) < 64 || w.max(h) > 384 || (width * h).abs_diff(height * w) > width * h / 8 {
        return None;
    }
    let (mut image, icc, _, _) =
        decode_pixels(encoded, PreviewKind::Thumbnail, PROBE_BYTES - 1024 * 1024).ok()?;
    let color = convert_to_srgb(&mut image, icc.as_deref());
    Some(make_preview(
        apply_orientation(image, rotation),
        PreviewKind::Thumbnail,
        width,
        height,
        color,
        false,
    ))
}

#[cfg(test)]
mod tests {
    use super::super::tests::jpeg;
    use super::*;
    use crate::model::Photo;
    use std::time::{Duration, Instant};

    fn tagged_jpeg(thumb: &[u8], rotation: u16, little: bool) -> Vec<u8> {
        let orientation = exif::Field {
            tag: exif::Tag::Orientation,
            ifd_num: exif::In::PRIMARY,
            value: exif::Value::Short(vec![rotation]),
        };
        let mut writer = exif::experimental::Writer::new();
        writer.push_field(&orientation);
        writer.set_jpeg(thumb, exif::In::THUMBNAIL);
        let mut tiff = Cursor::new(Vec::new());
        writer.write(&mut tiff, little).unwrap();
        let mut app1 = vec![0xff, 0xe1];
        app1.extend_from_slice(&((tiff.get_ref().len() + 8) as u16).to_be_bytes());
        app1.extend_from_slice(b"Exif\0\0");
        app1.extend(tiff.into_inner());
        let mut source = jpeg(640, 480);
        source.splice(2..2, app1);
        source.resize(PREFIX_BYTES * 2, 0);
        source
    }

    #[test]
    fn only_valid_matching_ifd1_images_are_used_and_orientation_is_preserved() {
        for little in [true, false] {
            let tagged = tagged_jpeg(&jpeg(160, 120), 6, little);
            let camera = camera_thumbnail(&tagged[..PREFIX_BYTES]).unwrap();
            assert_eq!((camera.source_width, camera.source_height), (480, 640));
            assert_eq!((camera.width, camera.height), (120, 160));
            assert!(camera_thumbnail(&tagged[..512]).is_none());
        }
        assert!(camera_thumbnail(&jpeg(640, 480)).is_none());
        for bad in [
            b"invalid".to_vec(),
            jpeg(32, 24),
            jpeg(160, 64),
            jpeg(512, 384),
        ] {
            assert!(camera_thumbnail(&tagged_jpeg(&bad, 1, true)).is_none());
        }
    }

    fn request_and_wait(pipeline: &MediaPipeline, photo: &Photo) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !pipeline.request_import_thumbnails(std::iter::once(photo), std::iter::empty(), true)
        {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        while !pipeline.shared.state.lock().unwrap().pending.is_empty() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn lookup(pipeline: &MediaPipeline, photo: &Photo, allow_camera: bool) -> PreviewLookup {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match pipeline.grid_thumbnail(photo, allow_camera) {
                PreviewLookup::Busy => {
                    assert!(Instant::now() < until);
                    thread::yield_now();
                }
                lookup => return lookup,
            }
        }
    }

    #[test]
    fn paired_camera_preview_paints_before_full_read_then_refines_without_cache_pollution() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("OM1.JPG");
        let bytes = tagged_jpeg(&jpeg(160, 120), 6, true);
        fs::write(&path, &bytes).unwrap();
        let mut photo = Photo {
            id: -1,
            path: temp.path().join("missing.ORF"),
            companion_path: Some(path),
            companion_size_bytes: bytes.len() as u64,
            companion_modified_at: 1,
            ..Default::default()
        };
        let pipeline = MediaPipeline::new(temp.path().join("cache"), 16 * 1024 * 1024);
        request_and_wait(&pipeline, &photo);
        {
            let state = pipeline.shared.state.lock().unwrap();
            assert_eq!(state.stats.camera_thumbnail_bytes, PREFIX_BYTES as u64);
            assert_eq!(state.stats.camera_thumbnails, 1);
            assert_eq!(state.stats.source_reads, 0);
            assert_eq!(state.stats.disk_writes, 0);
            assert!(state.persist.is_empty());
            assert!(
                state
                    .satisfying(&photo_key(&photo, PreviewKind::Thumbnail))
                    .is_none()
            );
        }
        assert!(matches!(lookup(&pipeline, &photo, true),
            PreviewLookup::Ready { preview, camera_thumbnail: true } if preview.width == 120));
        assert!(matches!(
            lookup(&pipeline, &photo, false),
            PreviewLookup::Missing
        ));
        photo.companion_modified_at += 1;
        assert!(matches!(
            lookup(&pipeline, &photo, true),
            PreviewLookup::Missing
        ));
        photo.companion_modified_at -= 1;
        request_and_wait(&pipeline, &photo);
        let state = pipeline.shared.state.lock().unwrap();
        let preview = &state.previews[&photo_key(&photo, PreviewKind::Thumbnail)].value;
        assert_eq!((preview.width, preview.height), (288, 384));
        assert_eq!(state.stats.source_reads, 1);
        assert_eq!(state.stats.camera_thumbnails, 1);
        assert_eq!(state.stats.errors, 0);
        assert!(state.sources.is_empty());
        assert!(state.previews.keys().all(|key| !key.camera_thumbnail));
        assert!(state.stats.peak_estimated_bytes <= state.budget);
    }

    #[test]
    fn broken_camera_thumbnail_falls_back_to_the_real_jpeg() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("image.jpeg");
        let bytes = tagged_jpeg(b"broken", 1, false);
        fs::write(&path, &bytes).unwrap();
        let photo = Photo {
            id: -2,
            path,
            modified_at: 1,
            size_bytes: bytes.len() as u64,
            ..Default::default()
        };
        let pipeline = MediaPipeline::new(temp.path().join("cache"), 16 * 1024 * 1024);
        request_and_wait(&pipeline, &photo);
        let state = pipeline.shared.state.lock().unwrap();
        assert_eq!(state.stats.camera_thumbnails, 0);
        assert_eq!(state.stats.source_reads, 1);
        assert_eq!(state.stats.decoded, 1);
        assert_eq!(state.stats.errors, 0);
        assert_eq!(
            state.previews[&photo_key(&photo, PreviewKind::Thumbnail)]
                .value
                .width,
            384
        );
    }

    #[test]
    fn moving_the_grid_keeps_running_requests_and_loupe_priority() {
        let temp = tempfile::tempdir().unwrap();
        let pipeline = MediaPipeline::new(temp.path().into(), 16 * 1024 * 1024);
        let mut state = pipeline.shared.state.lock().unwrap();
        let key = |path: &str| make_key(Path::new(path), 1, 1, PreviewKind::Thumbnail);
        let active = key("running");
        let loupe = make_key(Path::new("loupe"), 1, 1, PreviewKind::Fit);
        state.pending.insert(active.clone(), 0);
        assert!(state.enqueue(loupe.clone(), 0, GridPass::Other));
        assert!(state.enqueue(key("visible"), 0, GridPass::Import));
        assert!(state.enqueue(key("old"), 0, GridPass::Catalog));
        assert!(state.enqueue(key("refine"), 0, GridPass::Refine));
        assert!(state.enqueue(key("ahead"), 0, GridPass::Ahead));
        state.queue.sort_by_key(Task::priority);
        assert_eq!(state.queue.last().unwrap().key, loupe);
        assert!(matches!(
            pipeline.grid_thumbnail(&Photo::default(), true),
            PreviewLookup::Busy
        ));
        assert!(!pipeline.request_import_thumbnails(std::iter::empty(), std::iter::empty(), true));
        state.clear_grid_queue();
        assert_eq!(state.queue.len(), 1);
        assert_eq!(state.pending.len(), 2);
        assert!(state.pending.contains_key(&loupe));
        assert!(!state.enqueue(active, 0, GridPass::Import));
        assert!(state.enqueue(key("old"), 0, GridPass::Import));
        assert_eq!(pipeline.shared.generation.load(Ordering::Relaxed), 0);
        state.queue.clear();
        state.pending.clear();
    }

    #[test]
    fn grid_helpers_only_take_budgeted_local_jpegs_and_skip_stale_generations() {
        let temp = tempfile::tempdir().unwrap();
        let budget = 512 * 1024 * 1024;
        let pipeline = MediaPipeline::new(temp.path().into(), budget);
        let mut task = Task {
            key: make_key(
                Path::new("companion.JPG"),
                1,
                4_000_000,
                PreviewKind::Thumbnail,
            ),
            generation: 0,
            sequence: 1,
            grid: GridPass::Import,
        };
        assert!(task.grid_jpeg(budget));
        assert!(!task.grid_jpeg(32 * 1024 * 1024));
        task.key.kind = PreviewKind::Fit;
        assert!(!task.grid_jpeg(budget));
        task.key.kind = PreviewKind::Thumbnail;
        task.key.source.path = "sensor.orf".into();
        assert!(!task.grid_jpeg(budget));
        task.key.source.path = "companion.JPG".into();
        pipeline.cancel_pending();
        process_task(&pipeline.shared, &task, true).unwrap();
        let state = pipeline.shared.state.lock().unwrap();
        assert!(state.previews.is_empty());
        assert_eq!(state.stats.camera_thumbnail_bytes, 0);
        assert_eq!(state.stats.source_reads, 0);
    }

    /// Use a directory of camera JPEGs; each pass gets an empty private cache.
    #[test]
    #[ignore = "set SHADOWROOM_IMPORT_BENCH_DIR to a directory of JPEG files"]
    fn import_grid_timing() {
        let root = PathBuf::from(std::env::var_os("SHADOWROOM_IMPORT_BENCH_DIR").unwrap());
        let mut paths: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg")))
            .collect();
        paths.sort();
        assert!(!paths.is_empty());
        let photos: Vec<_> = paths
            .into_iter()
            .take(42)
            .enumerate()
            .map(|(i, path)| Photo {
                id: -(i as i64) - 1,
                size_bytes: path.metadata().unwrap().len(),
                path,
                ..Default::default()
            })
            .collect();
        for workers in [2, 4, 6] {
            let temp = tempfile::tempdir().unwrap();
            let pipeline = MediaPipeline::new(temp.path().into(), 512 * 1024 * 1024);
            pipeline.shared.grid_workers.set(()).unwrap();
            for _ in 2..workers {
                let shared = pipeline.shared.clone();
                thread::spawn(move || worker_loop(shared, true));
            }
            let start = Instant::now();
            let mut first = None;
            let mut covered = None;
            let mut changed = true;
            loop {
                if pipeline.request_import_thumbnails(photos.iter(), std::iter::empty(), changed) {
                    changed = false;
                }
                let state = pipeline.shared.state.lock().unwrap();
                let visible = state.previews.len();
                let stats = state.stats;
                drop(state);
                let elapsed = start.elapsed();
                if visible > 0 {
                    first.get_or_insert(elapsed);
                }
                if visible == photos.len() {
                    covered.get_or_insert(elapsed);
                }
                if stats.decoded == photos.len() as u64 {
                    println!(
                        "grid workers={workers} tiles={} first={:.2?} coverage={:.2?} refined={elapsed:.2?} peak_mib={} camera={} source_reads={}",
                        photos.len(),
                        first.unwrap(),
                        covered.unwrap(),
                        stats.peak_estimated_bytes / (1024 * 1024),
                        stats.camera_thumbnails,
                        stats.source_reads
                    );
                    break;
                }
                assert_eq!(stats.errors, 0);
                assert!(elapsed < Duration::from_secs(45));
                pipeline.wait_for_change(Duration::from_millis(5));
            }
            assert!(pipeline.shutdown(Duration::from_secs(4)));
        }
    }
}
