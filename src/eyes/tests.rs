use super::*;
use crate::model::Flag;
use std::sync::atomic::AtomicBool;

fn face(ear: f32) -> FaceEyes {
    FaceEyes {
        bbox: [0.4, 0.3, 0.1, 0.15],
        detection: 0.9,
        presence: 0.99,
        ear: [ear, ear],
        yaw: 0.05,
        eye_distance: 60.,
    }
}

fn report(ears: &[f32]) -> EyeReport {
    EyeReport {
        version: ANALYSIS_VERSION,
        width: 2560,
        height: 1707,
        faces: ears.iter().map(|&e| face(e)).collect(),
    }
}

const OPEN: f32 = 0.30;
const SHUT: f32 = 0.06;

fn frame(id: i64, flag: Flag, report: Option<&EyeReport>) -> Frame<'_> {
    Frame {
        id,
        flag,
        trashed: false,
        report,
    }
}

fn options(require_better_frame: bool) -> AutoRejectOptions {
    AutoRejectOptions {
        sensitivity: Sensitivity::Medium,
        require_better_frame,
    }
}

#[test]
fn confidence_follows_eye_aspect_and_sensitivity_orders_thresholds() {
    assert_eq!(face(0.30).closed_confidence(), 0.);
    assert_eq!(face(0.05).closed_confidence(), 1.);
    let squint = face(0.17);
    // A squint counts only at High sensitivity.
    assert!(!squint.is_closed(Sensitivity::Low));
    assert!(!squint.is_closed(Sensitivity::Medium));
    assert!(squint.is_closed(Sensitivity::High));
    assert!(face(SHUT).is_closed(Sensitivity::Low));
    let thresholds: Vec<f32> = Sensitivity::ALL.iter().map(|s| s.threshold()).collect();
    assert!(thresholds.windows(2).all(|w| w[0] > w[1]));
    for s in Sensitivity::ALL {
        assert_eq!(Sensitivity::parse(s.as_str()), s);
    }
    assert_eq!(Sensitivity::parse("garbage"), Sensitivity::Medium);
}

#[test]
fn small_profile_and_doubtful_faces_are_never_judged() {
    let mut small = face(SHUT);
    small.eye_distance = MIN_EYE_DISTANCE - 1.;
    let mut profile = face(SHUT);
    profile.yaw = 0.9;
    let mut doubtful = face(SHUT);
    doubtful.presence = 0.2;
    for f in [&small, &profile, &doubtful] {
        assert!(!f.judged());
        assert!(!f.is_closed(Sensitivity::High));
    }
    let r = EyeReport {
        faces: vec![small, profile, doubtful],
        ..report(&[])
    };
    let v = r.verdict(Sensitivity::High);
    assert_eq!((v.faces, v.closed), (0, 0));
    assert!(!v.has_closed());
    // No faces at all: ignored, never "closed".
    assert!(!report(&[]).verdict(Sensitivity::High).has_closed());
}

#[test]
fn verdict_counts_closed_faces_and_reports_the_strongest_confidence() {
    let v = report(&[OPEN, SHUT, 0.12]).verdict(Sensitivity::Medium);
    assert_eq!((v.faces, v.closed), (3, 2));
    assert_eq!(v.confidence, 1.);
    let open = report(&[OPEN, OPEN, OPEN]).verdict(Sensitivity::Medium);
    assert!(open.better_than(&v) && !v.better_than(&open));
    // Fewer people visible is not "better", even with fewer closed eyes.
    let fewer = report(&[OPEN]).verdict(Sensitivity::Medium);
    assert!(!fewer.better_than(&report(&[OPEN, SHUT]).verdict(Sensitivity::Medium)));
}

#[test]
fn burst_aware_plan_rejects_only_when_a_better_frame_survives() {
    let (open, blink, two_blinks, faceless) = (
        report(&[OPEN, OPEN]),
        report(&[OPEN, SHUT]),
        report(&[SHUT, SHUT]),
        report(&[]),
    );
    let frames = [
        frame(1, Flag::None, Some(&blink)),
        frame(2, Flag::None, Some(&open)),
        frame(3, Flag::None, Some(&two_blinks)),
        // A lone closed-eye frame with no burst.
        frame(4, Flag::None, Some(&blink)),
        // A burst where every frame has someone blinking equally.
        frame(5, Flag::None, Some(&blink)),
        frame(6, Flag::None, Some(&blink)),
        frame(7, Flag::None, Some(&faceless)),
        frame(8, Flag::None, None),
    ];
    let groups = vec![vec![1, 2, 3], vec![4], vec![5, 6, 7, 8]];
    assert_eq!(
        plan_auto_reject(&frames, &groups, options(true)),
        vec![1, 3]
    );
    // Without the burst rule, every undecided closed-eye frame is proposed.
    assert_eq!(
        plan_auto_reject(&frames, &groups, options(false)),
        vec![1, 3, 4, 5, 6]
    );
}

#[test]
fn only_selected_keepers_from_the_same_burst_can_justify_a_rejection() {
    let (open, blink, fewer) = (
        report(&[OPEN, OPEN]),
        report(&[SHUT, OPEN]),
        report(&[OPEN]),
    );
    let index = HashMap::from([(1, 7), (2, 7), (3, 7), (4, 13)]);
    let frames = [
        frame(1, Flag::None, Some(&blink)),
        frame(3, Flag::None, Some(&fewer)),
        frame(4, Flag::None, Some(&open)),
        frame(2, Flag::Pick, Some(&open)),
    ];
    assert!(plan_auto_reject_indexed(&frames[..3], &index, options(true)).is_empty());
    assert_eq!(
        plan_auto_reject_indexed(&frames, &index, options(true)),
        [1]
    );
    assert_eq!(
        plan_auto_reject_indexed(&frames[..1], &HashMap::new(), options(false)),
        [1]
    );
}

#[test]
fn plan_never_overrides_decisions_or_trusts_a_rejected_better_frame() {
    let (open, blink) = (report(&[OPEN]), report(&[SHUT]));
    let mut trashed = frame(4, Flag::None, Some(&blink));
    trashed.trashed = true;
    let frames = [
        frame(1, Flag::Pick, Some(&blink)),
        frame(2, Flag::Reject, Some(&open)),
        frame(3, Flag::None, Some(&blink)),
        trashed,
    ];
    let groups = vec![vec![1, 2, 3, 4]];
    // The only better frame (2) is already rejected; the pick is kept.
    assert!(plan_auto_reject(&frames, &groups, options(true)).is_empty());
    assert_eq!(plan_auto_reject(&frames, &groups, options(false)), vec![3]);
}

#[test]
fn plan_keeps_the_best_frame_of_every_burst() {
    // Randomized bursts: whatever the mix, the frames with the fewest closed
    // eyes among the most faces are never all rejected.
    let mut rng = 0x2545_f491_4f6c_dd1du64;
    let mut next = |n: u64| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng % n
    };
    for _ in 0..200 {
        let len = 2 + next(6) as usize;
        let reports: Vec<EyeReport> = (0..len)
            .map(|_| {
                let ears: Vec<f32> = (0..next(4))
                    .map(|_| if next(2) == 0 { OPEN } else { SHUT })
                    .collect();
                report(&ears)
            })
            .collect();
        let frames: Vec<Frame> = reports
            .iter()
            .enumerate()
            .map(|(i, r)| frame(i as i64, Flag::None, Some(r)))
            .collect();
        let group = vec![(0..len as i64).collect::<Vec<_>>()];
        let rejected = plan_auto_reject(&frames, &group, options(true));
        for (i, report) in reports.iter().enumerate() {
            let verdict = report.verdict(Sensitivity::Medium);
            let better = reports
                .iter()
                .any(|r| r.verdict(Sensitivity::Medium).better_than(&verdict));
            assert_eq!(
                rejected.contains(&(i as i64)),
                verdict.has_closed() && better
            );
        }
        assert!(rejected.len() < len, "a whole burst was rejected");
        for id in &rejected {
            let mine = reports[*id as usize].verdict(Sensitivity::Medium);
            assert!(
                reports
                    .iter()
                    .enumerate()
                    .any(|(j, r)| !rejected.contains(&(j as i64))
                        && r.verdict(Sensitivity::Medium).better_than(&mine)),
                "rejected frame has no surviving better frame"
            );
        }
    }
}

#[test]
fn bundled_models_verify_and_load() {
    ensure_models().unwrap();
    let models = models().unwrap();
    assert_eq!(models.mesh, [256, 256, 3]);
    assert!(models.detector.ops.len() > 40);
    assert!(models.landmarks.ops.len() > 150);
    let names: Vec<&str> = models
        .detector
        .outputs
        .iter()
        .map(|(n, _)| n.as_str())
        .collect();
    for name in ["cls_8", "obj_16", "bbox_32", "kps_8"] {
        assert!(names.contains(&name), "missing {name}");
    }
}

/// The deterministic input the reference outputs below were computed from.
fn pattern(h: usize, w: usize, c: usize, scale: f32) -> net::Tensor {
    let mut data = Vec::with_capacity(h * w * c);
    for y in 0..h {
        for x in 0..w {
            for ch in 0..c {
                data.push(((y * 31 + x * 17 + ch * 7) % 64) as f32 / 63. * scale);
            }
        }
    }
    net::Tensor::new(h, w, c, data).unwrap()
}

fn close(actual: &[f32], expected: &[f32], tolerance: f32) {
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(expected) {
        assert!(
            (a - e).abs() <= tolerance * e.abs().max(1.),
            "{actual:?} != {expected:?}"
        );
    }
}

/// Interpreter parity with ONNX Runtime 1.x (YuNet) and LiteRT (face mesh)
/// on the same synthetic input; see `assets/models/README.md` for the files.
#[test]
fn interpreter_matches_reference_runtimes() {
    let models = models().unwrap();
    let out: HashMap<String, net::Tensor> = models
        .detector
        .run(pattern(640, 640, 3, 255.))
        .unwrap()
        .into_iter()
        .collect();
    let sum = |name: &str| out[name].data.iter().sum::<f32>();
    close(&[sum("cls_8")], &[3880.861], 1e-3);
    close(&[sum("bbox_8")], &[22309.332], 1e-3);
    close(
        &out["bbox_8"].data[1234 * 4..][..4],
        &[0.522894, 0.154217, 1.165712, 1.544901],
        1e-3,
    );
    close(
        &out["kps_32"].data[57 * 10..][..10],
        &[
            -0.219048, -1.278995, 2.092107, -0.990698, 1.42352, 1.563754, -0.367019, 3.992454,
            1.779229, 4.174653,
        ],
        1e-3,
    );
    let mesh: HashMap<String, net::Tensor> = models
        .landmarks
        .run(pattern(256, 256, 3, 1.))
        .unwrap()
        .into_iter()
        .collect();
    let landmarks = &mesh["Identity"].data;
    assert_eq!(landmarks.len(), 478 * 3);
    close(&[landmarks.iter().sum::<f32>()], &[144300.58], 1e-3);
    close(
        &landmarks[..9],
        &[
            161.17543, 161.41597, 0., 161.35744, 154.9184, -17.905281, 157.81934, 160.59216,
            -5.057498,
        ],
        2e-3,
    );
    close(&mesh["Identity_1"].data, &[-27.782446], 1e-3);
}

/// A faceless synthetic image analyzes to an empty report, and the content
/// cache follows a copy of the file to a new path without re-analysis.
#[test]
fn content_cache_reuses_reports_for_copied_files() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("IMG_0001.JPG");
    let image = image::RgbImage::from_fn(320, 240, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 96])
    });
    image.save(&source).unwrap();
    let cache = scan::EyeCache::open(&dir.path().join("cache/eyes.sqlite3")).unwrap();
    let stop = AtomicBool::new(false);
    let (first, hit) = scan::analyze_file(&source, Some(&cache), &stop)
        .unwrap()
        .unwrap();
    assert!(!hit);
    assert!(first.faces.is_empty());
    assert_eq!(first.version, ANALYSIS_VERSION);
    let (_, hit) = scan::analyze_file(&source, Some(&cache), &stop)
        .unwrap()
        .unwrap();
    assert!(hit, "unchanged path must hit the fingerprint cache");
    let copy = dir.path().join("renamed/DSC_9999.jpg");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::copy(&source, &copy).unwrap();
    let (again, hit) = scan::analyze_file(&copy, Some(&cache), &stop)
        .unwrap()
        .unwrap();
    assert!(hit, "identical content must hit the content cache");
    assert_eq!(again, first);
    // A stale analysis version is a miss, not a wrong answer.
    let hash = blake3::hash(&std::fs::read(&copy).unwrap())
        .to_hex()
        .to_string();
    let mut old = first.clone();
    old.version = ANALYSIS_VERSION + 1;
    cache.store(&hash, &old).unwrap();
    assert!(cache.report(&hash).unwrap().is_none());
}

#[test]
fn job_reports_progress_errors_and_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("a.png");
    image::RgbImage::from_pixel(64, 48, image::Rgb([20, 30, 40]))
        .save(&good)
        .unwrap();
    let targets = vec![
        scan::EyeTarget { id: 1, path: good },
        scan::EyeTarget {
            id: 2,
            path: dir.path().join("missing.jpg"),
        },
    ];
    let job = scan::EyeJob::start(7, targets, Some(dir.path().join("eyes.sqlite3")), 2).unwrap();
    let mut results = Vec::new();
    let mut last = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        if let Some(update) = job.take_update() {
            results.extend(update.results.iter().map(|(id, _)| *id));
            let done = !update.phase.is_active();
            last = Some(update);
            if done {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let last = last.unwrap();
    assert_eq!(last.phase, crate::duplicates::ScanPhase::Completed);
    assert_eq!((last.total, last.processed), (2, 2));
    assert_eq!(results, vec![1]);
    assert_eq!(last.errors.len(), 1);
}

/// Model evaluation over a folder of photos (not run by default):
/// `SHADOWROOM_EYES_EVAL=/path/to/jpegs cargo test --release --lib eyes::tests::evaluate_folder -- --ignored --nocapture`
/// Prints one tab-separated row per face for comparison against a reference.
#[test]
#[ignore = "needs SHADOWROOM_EYES_EVAL photos"]
fn evaluate_folder() {
    let dir = std::env::var_os("SHADOWROOM_EYES_EVAL").expect("set SHADOWROOM_EYES_EVAL");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| Some(e.ok()?.path()))
        .collect();
    paths.sort();
    let stop = AtomicBool::new(false);
    let started = std::time::Instant::now();
    let mut faces = 0;
    for path in &paths {
        let t = std::time::Instant::now();
        let Ok(Some((report, _))) = scan::analyze_file(path, None, &stop) else {
            println!("{}\terror", path.display());
            continue;
        };
        for f in &report.faces {
            faces += 1;
            println!(
                "{}\t{:.0}ms\tdet {:.2}\tpres {:.2}\tyaw {:+.2}\teyes {:.0}px\tear {:.3} {:.3}\tconf {:.2}\tjudged {}\tbox {:.4} {:.4} {:.4} {:.4}",
                path.file_name().unwrap().to_string_lossy(),
                t.elapsed().as_secs_f64() * 1000.,
                f.detection,
                f.presence,
                f.yaw,
                f.eye_distance,
                f.ear[0],
                f.ear[1],
                f.closed_confidence(),
                f.judged(),
                f.bbox[0],
                f.bbox[1],
                f.bbox[2],
                f.bbox[3]
            );
        }
    }
    println!(
        "{} photos, {faces} faces, {:.1} ms/photo",
        paths.len(),
        started.elapsed().as_secs_f64() * 1000. / paths.len().max(1) as f64
    );
}

/// Throughput of the background job and one 20 MP photo (not run by default):
/// `SHADOWROOM_EYES_EVAL=/path/to/jpegs cargo test --release --lib eyes::tests::benchmark_job -- --ignored --nocapture`
#[test]
#[ignore = "needs SHADOWROOM_EYES_EVAL photos"]
fn benchmark_job() {
    let dir = std::env::var_os("SHADOWROOM_EYES_EVAL").expect("set SHADOWROOM_EYES_EVAL");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| Some(e.ok()?.path()))
        .collect();
    paths.sort();
    ensure_models().unwrap();
    let targets: Vec<_> = paths
        .iter()
        .enumerate()
        .map(|(i, path)| scan::EyeTarget {
            id: i as i64,
            path: path.clone(),
        })
        .collect();
    let threads = scan::default_threads();
    let started = std::time::Instant::now();
    let job = scan::EyeJob::start(1, targets, None, threads).unwrap();
    let processed = loop {
        if let Some(update) = job.take_update()
            && !update.phase.is_active()
        {
            break update.processed;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let elapsed = started.elapsed().as_secs_f64();
    println!(
        "job: {processed} photos on {threads} threads in {elapsed:.1} s = {:.1} photos/s",
        processed as f64 / elapsed
    );
    // A Sony RX100-sized JPEG: decode (DCT-scaled) plus analysis.
    let big = tempfile::tempdir().unwrap();
    let path = big.path().join("DSC00001.JPG");
    image::open(&paths[0])
        .unwrap()
        .resize_exact(5472, 3648, image::imageops::FilterType::Triangle)
        .to_rgb8()
        .save(&path)
        .unwrap();
    let stop = AtomicBool::new(false);
    let mut best = f64::MAX;
    for _ in 0..3 {
        let t = std::time::Instant::now();
        let (report, _) = scan::analyze_file(&path, None, &stop).unwrap().unwrap();
        best = best.min(t.elapsed().as_secs_f64() * 1000.);
        assert_eq!(report.width, 2560);
    }
    println!("20 MP JPEG, single thread: {best:.0} ms (best of 3)");
}
