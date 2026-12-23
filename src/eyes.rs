//! On-device closed-eye detection for culling.
//!
//! Two bundled, unmodified networks run on the CPU through a small built-in
//! interpreter: YuNet finds faces and their eye positions, then MediaPipe's
//! face mesh places eyelid landmarks on each face, aligned so the eyes are
//! level. Eye openness is the eye aspect ratio (eyelid gap over eye width),
//! which is independent of face size and head roll. Nothing leaves the
//! computer, and no model is downloaded.
//!
//! Results are suggestions: [`plan_auto_reject`] only ever proposes Reject for
//! undecided frames, and the desktop applies them as one undoable decision.
//! Reports are cached by file content ([`scan`]) and are always rebuildable.
mod formats;
mod net;
pub mod scan;

use crate::kernels::eyes::{Format, Frames, Model};
use anyhow::{Context, Result, ensure};
use net::{Net, Tensor};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::OnceLock};

/// Bumped whenever analysis output changes meaning; older cached reports are ignored.
pub const ANALYSIS_VERSION: u32 = 1;

const DETECTOR: &[u8] = include_bytes!("../assets/models/face_detection_yunet_2023mar.onnx");
const DETECTOR_BLAKE3: &str = "3d5938c4cd5a02dc416f1cd1f7fc1f662a22adc370477112c871954587e63431";
const LANDMARKS: &[u8] = include_bytes!("../assets/models/face_landmarks_detector.tflite");
const LANDMARKS_BLAKE3: &str = "6b99c671d448eb3fbd02dcbf949d0a607b2a3db0ae0abc6feaea5062c8641fe8";

/// Detection passes (long edge in pixels). YuNet finds faces from about
/// 10 to 300 pixels, so the second, smaller pass catches close-ups.
const DETECTION_EDGES: [usize; 2] = [640, 320];
const DETECTION_SCORE: f32 = 0.6;
const NMS_IOU: f32 = 0.3;
const MAX_FACES: usize = 24;
/// Faces whose eyes are closer than this (analysis pixels) are too small to judge.
pub const MIN_EYE_DISTANCE: f32 = 20.;
/// Mesh crop: the face box, squared and enlarged like MediaPipe's own graph.
const CROP_SCALE: f32 = 1.5;
/// Below this mesh face-presence probability the face is not judged.
const MIN_PRESENCE: f32 = 0.5;
/// A turned head hides one eye; beyond this yaw estimate the face is not judged.
const MAX_YAW: f32 = 0.55;
/// Eye aspect ratios mapped to closed confidence 0 (open) and 1 (closed).
const OPEN_EAR: f32 = 0.25;
const CLOSED_EAR: f32 = 0.10;

/// How readily a face counts as having closed eyes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sensitivity {
    /// Only clearly shut eyes.
    Low,
    #[default]
    Medium,
    /// Also heavy squints and half blinks.
    High,
}
impl Sensitivity {
    pub const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];
    /// The closed confidence a face needs to count as closed.
    pub fn threshold(self) -> f32 {
        match self {
            Self::Low => 0.9,
            Self::Medium => 0.75,
            Self::High => 0.5,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
    pub fn parse(value: &str) -> Self {
        match value {
            "low" => Self::Low,
            "high" => Self::High,
            _ => Self::Medium,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }
}

/// One detected face.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FaceEyes {
    /// x, y, width, height as fractions of the oriented image.
    pub bbox: [f32; 4],
    /// Face detector confidence.
    pub detection: f32,
    /// Face mesh presence probability for the aligned crop.
    pub presence: f32,
    /// Eye aspect ratio of the subject's right and left eye.
    pub ear: [f32; 2],
    /// Head turn estimate: 0 frontal, ±1 full profile.
    pub yaw: f32,
    /// Distance between the eyes, in analysis pixels.
    pub eye_distance: f32,
}
impl FaceEyes {
    /// Large, frontal and clearly a face: its eyes can be judged at all.
    pub fn judged(&self) -> bool {
        self.presence >= MIN_PRESENCE
            && self.eye_distance >= MIN_EYE_DISTANCE
            && self.yaw.abs() <= MAX_YAW
    }
    /// Confidence (0–1) that this face's eyes are closed.
    pub fn closed_confidence(&self) -> f32 {
        let ear = (self.ear[0] + self.ear[1]) / 2.;
        ((OPEN_EAR - ear) / (OPEN_EAR - CLOSED_EAR)).clamp(0., 1.)
    }
    pub fn is_closed(&self, sensitivity: Sensitivity) -> bool {
        self.judged() && self.closed_confidence() >= sensitivity.threshold()
    }
}

/// Analysis of one photo. Cached by content; never a source of truth.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EyeReport {
    pub version: u32,
    /// Analysis image size (display orientation).
    pub width: u32,
    pub height: u32,
    pub faces: Vec<FaceEyes>,
}
impl EyeReport {
    pub fn verdict(&self, sensitivity: Sensitivity) -> Verdict {
        let mut verdict = Verdict::default();
        for face in self.faces.iter().filter(|f| f.judged()) {
            verdict.faces += 1;
            let confidence = face.closed_confidence();
            if confidence >= sensitivity.threshold() {
                verdict.closed += 1;
                verdict.confidence = verdict.confidence.max(confidence);
            }
        }
        verdict
    }
}

/// A photo-level summary at one sensitivity.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Verdict {
    /// Faces large and frontal enough to judge.
    pub faces: usize,
    /// Of those, faces with closed eyes.
    pub closed: usize,
    /// Highest closed confidence among the closed faces.
    pub confidence: f32,
}
impl Verdict {
    /// Someone's eyes are closed. Photos without judged faces never are.
    pub fn has_closed(&self) -> bool {
        self.closed > 0
    }
    /// Strictly better as a keeper: fewer closed eyes, no fewer faces.
    pub fn better_than(&self, other: &Self) -> bool {
        self.closed < other.closed && self.faces >= other.faces
    }
}

/// The decision state the planner needs for one photo.
#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
    pub id: i64,
    pub flag: crate::model::Flag,
    pub trashed: bool,
    pub report: Option<&'a EyeReport>,
}

#[derive(Clone, Copy, Debug)]
pub struct AutoRejectOptions {
    pub sensitivity: Sensitivity,
    /// Reject only when the same burst holds a strictly better frame.
    pub require_better_frame: bool,
}

/// Photos to mark Reject: undecided, analyzed frames with closed eyes.
///
/// Picks, existing rejects, trashed photos, photos without judged faces and
/// photos not yet analyzed are never proposed. With `require_better_frame`
/// a frame is proposed only when its burst (from `groups`) contains another
/// frame that is not rejected or trashed and is [`Verdict::better_than`] it,
/// so the best frames of every burst always survive.
pub fn plan_auto_reject(
    frames: &[Frame],
    groups: &[Vec<i64>],
    options: AutoRejectOptions,
) -> Vec<i64> {
    let mut group_of = HashMap::new();
    if options.require_better_frame {
        for (g, ids) in groups.iter().enumerate() {
            group_of.extend(ids.iter().map(|&id| (id, g)));
        }
    }
    plan_auto_reject_indexed(frames, &group_of, options)
}

/// Reuse the catalog's burst index. Both candidates and better frames come
/// exclusively from `frames`, even when a burst extends past the selection.
pub fn plan_auto_reject_indexed(
    frames: &[Frame],
    group_of: &HashMap<i64, usize>,
    options: AutoRejectOptions,
) -> Vec<i64> {
    // Without the burst rule this is one filter: flattening would cost more than it.
    options
        .require_better_frame
        .then(|| plan_in_kernel(frames, group_of, options.sensitivity))
        .flatten()
        .unwrap_or_else(|| plan_in_rust(frames, group_of, options))
}

/// The plan with `require_better_frame`.
fn plan_in_kernel(
    frames: &[Frame],
    group_of: &HashMap<i64, usize>,
    sensitivity: Sensitivity,
) -> Option<Vec<i64>> {
    use crate::model::Flag;

    if !crate::kernels::available() {
        return None;
    }
    let mut flat = Frames::with_capacity(frames.len());
    for f in frames {
        let mut state = match f.flag {
            Flag::None => 0,
            Flag::Pick => Frames::PICKED,
            Flag::Reject => Frames::REJECTED,
        };
        if f.trashed {
            state |= Frames::TRASHED;
        }
        let faces = f.report.map_or(&[][..], |report| &report.faces);
        if f.report.is_some() {
            state |= Frames::CHECKED;
        }
        let faces = faces
            .iter()
            .map(|f| [f.presence, f.eye_distance, f.yaw, f.ear[0], f.ear[1]]);
        flat.push(state, group_of.get(&f.id).copied(), faces)?;
    }
    let reject = flat.auto_reject(sensitivity.threshold())?;
    let marked = frames.iter().zip(reject).filter(|(_, reject)| *reject != 0);
    Some(marked.map(|(f, _)| f.id).collect())
}

fn plan_in_rust(
    frames: &[Frame],
    group_of: &HashMap<i64, usize>,
    options: AutoRejectOptions,
) -> Vec<i64> {
    use crate::model::Flag;

    let eligible = frames.iter().filter_map(|f| {
        if f.flag == Flag::Reject || f.trashed {
            return None;
        }
        Some((f, f.report?.verdict(options.sensitivity)))
    });
    if !options.require_better_frame {
        return eligible
            .filter(|(f, verdict)| f.flag == Flag::None && verdict.has_closed())
            .map(|(f, _)| f.id)
            .collect();
    }
    let mut candidates = Vec::new();
    let mut best: HashMap<usize, Vec<Verdict>> = HashMap::new();
    for (f, verdict) in eligible {
        let Some(&group) = group_of.get(&f.id) else {
            continue;
        };
        // One comparison per distinct face count suffices even in a
        // long burst. A pick can be a better frame, never a candidate.
        let keepers = best.entry(group).or_default();
        if let Some(previous) = keepers.iter_mut().find(|v| v.faces == verdict.faces) {
            if verdict.closed < previous.closed {
                *previous = verdict;
            }
        } else {
            keepers.push(verdict);
        }
        if f.flag == Flag::None && verdict.has_closed() {
            candidates.push((f.id, group, verdict));
        }
    }
    candidates
        .into_iter()
        .filter(|(_, group, verdict)| best[group].iter().any(|v| v.better_than(verdict)))
        .map(|(id, _, _)| id)
        .collect()
}

struct Models {
    detector: Net,
    landmarks: Net,
    mesh: [usize; 3],
}

fn verify(bytes: &[u8], expected: &str, name: &str) -> Result<()> {
    let actual = blake3::hash(bytes).to_hex();
    ensure!(
        actual.as_str() == expected,
        "bundled {name} model is damaged (BLAKE3 {actual})"
    );
    Ok(())
}

fn models() -> Result<&'static Models> {
    static MODELS: OnceLock<std::result::Result<Models, String>> = OnceLock::new();
    MODELS
        .get_or_init(|| {
            let load = || -> Result<Models> {
                verify(DETECTOR, DETECTOR_BLAKE3, "face detector")?;
                verify(LANDMARKS, LANDMARKS_BLAKE3, "face mesh")?;
                Ok(Models {
                    detector: formats::load_onnx(DETECTOR).context("load face detector")?,
                    landmarks: formats::load_tflite(LANDMARKS).context("load face mesh")?,
                    mesh: formats::tflite_input_shape(LANDMARKS)?,
                })
            };
            load().map_err(|e| format!("{e:#}"))
        })
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Both networks in the form `kernels/eyes/` runs, or `None` to use the interpreter above.
fn kernel_models() -> Option<&'static [Model; 2]> {
    static MODELS: OnceLock<Option<[Model; 2]>> = OnceLock::new();
    MODELS
        .get_or_init(|| {
            if !crate::kernels::available() {
                return None;
            }
            verify(DETECTOR, DETECTOR_BLAKE3, "face detector").ok()?;
            verify(LANDMARKS, LANDMARKS_BLAKE3, "face mesh").ok()?;
            Some([
                Model::load(DETECTOR, Format::Onnx)?,
                Model::load(LANDMARKS, Format::Tflite)?,
            ])
        })
        .as_ref()
}

/// Checks the bundled models once; cheap after the first call.
pub fn ensure_models() -> Result<()> {
    if kernel_models().is_some() {
        return Ok(());
    }
    models().map(|_| ())
}

/// Straight 8-bit RGBA pixels in display orientation.
#[derive(Clone, Copy)]
pub struct Image<'a> {
    pub width: usize,
    pub height: usize,
    pub rgba: &'a [u8],
}
impl Image<'_> {
    #[inline]
    fn px(&self, x: usize, y: usize) -> [f32; 3] {
        let i = (y * self.width + x) * 4;
        [
            f32::from(self.rgba[i]),
            f32::from(self.rgba[i + 1]),
            f32::from(self.rgba[i + 2]),
        ]
    }
    /// Bilinear sample at a continuous pixel position; black outside.
    fn bilinear(&self, x: f32, y: f32) -> [f32; 3] {
        let (x, y) = (x - 0.5, y - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let mut out = [0.; 3];
        for (dy, wy) in [(0., 1. - fy), (1., fy)] {
            for (dx, wx) in [(0., 1. - fx), (1., fx)] {
                let (sx, sy) = (x0 + dx, y0 + dy);
                if sx < 0. || sy < 0. || sx >= self.width as f32 || sy >= self.height as f32 {
                    continue;
                }
                let p = self.px(sx as usize, sy as usize);
                let w = wx * wy;
                for c in 0..3 {
                    out[c] += p[c] * w;
                }
            }
        }
        out
    }
}

/// A face candidate in analysis-image pixels.
#[derive(Clone, Debug)]
struct Detection {
    score: f32,
    /// x, y, w, h
    bbox: [f32; 4],
    /// right eye, left eye, nose, right mouth, left mouth (subject's sides).
    points: [[f32; 2]; 5],
}

fn iou(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let iw = ((a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0])).max(0.);
    let ih = ((a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1])).max(0.);
    let inter = iw * ih;
    inter / (a[2] * a[3] + b[2] * b[3] - inter).max(f32::EPSILON)
}

/// Area-averaged BGR resample of the whole image into a zero-padded tensor.
fn detector_input(image: &Image, edge: usize) -> Result<(Tensor, f32)> {
    let long = image.width.max(image.height) as f32;
    let scale = edge as f32 / long;
    let sw = ((image.width as f32 * scale).round() as usize).max(1);
    let sh = ((image.height as f32 * scale).round() as usize).max(1);
    let (pw, ph) = (sw.div_ceil(32) * 32, sh.div_ceil(32) * 32);
    let mut data = vec![0f32; pw * ph * 3];
    let (fx, fy) = (
        image.width as f32 / sw as f32,
        image.height as f32 / sh as f32,
    );
    for y in 0..sh {
        let y0 = (y as f32 * fy) as usize;
        let y1 = (((y + 1) as f32 * fy) as usize).clamp(y0 + 1, image.height);
        for x in 0..sw {
            let x0 = (x as f32 * fx) as usize;
            let x1 = (((x + 1) as f32 * fx) as usize).clamp(x0 + 1, image.width);
            let mut sum = [0f32; 3];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let p = image.px(sx, sy);
                    sum[0] += p[0];
                    sum[1] += p[1];
                    sum[2] += p[2];
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as f32;
            let o = (y * pw + x) * 3;
            // YuNet takes BGR in 0–255.
            data[o] = sum[2] / n;
            data[o + 1] = sum[1] / n;
            data[o + 2] = sum[0] / n;
        }
    }
    Ok((Tensor::new(ph, pw, 3, data)?, scale))
}

fn detect_pass(image: &Image, edge: usize, out: &mut Vec<Detection>) -> Result<()> {
    let models = models()?;
    let (input, scale) = detector_input(image, edge)?;
    let (ph, pw) = (input.h, input.w);
    let outputs: HashMap<String, Tensor> = models.detector.run(input)?.into_iter().collect();
    for stride in [8usize, 16, 32] {
        let get = |name: &str| {
            outputs
                .get(&format!("{name}_{stride}"))
                .with_context(|| format!("face detector output {name}_{stride} missing"))
        };
        let (cls, obj, bbox, kps) = (get("cls")?, get("obj")?, get("bbox")?, get("kps")?);
        let (cols, rows) = (pw / stride, ph / stride);
        ensure!(
            cls.data.len() == cols * rows
                && bbox.data.len() == cols * rows * 4
                && kps.data.len() == cols * rows * 10,
            "face detector output size mismatch"
        );
        for i in 0..rows * cols {
            let score = (cls.data[i].clamp(0., 1.) * obj.data[i].clamp(0., 1.)).sqrt();
            if score < DETECTION_SCORE {
                continue;
            }
            let (r, c) = ((i / cols) as f32, (i % cols) as f32);
            let s = stride as f32;
            let b = &bbox.data[i * 4..][..4];
            let (cx, cy) = ((c + b[0]) * s, (r + b[1]) * s);
            let (w, h) = (b[2].exp() * s, b[3].exp() * s);
            let k = &kps.data[i * 10..][..10];
            let points = std::array::from_fn(|n| {
                [(k[2 * n] + c) * s / scale, (k[2 * n + 1] + r) * s / scale]
            });
            out.push(Detection {
                score,
                bbox: [
                    (cx - w / 2.) / scale,
                    (cy - h / 2.) / scale,
                    w / scale,
                    h / scale,
                ],
                points,
            });
        }
    }
    Ok(())
}

fn detect(image: &Image) -> Result<Vec<Detection>> {
    let mut all = Vec::new();
    for edge in DETECTION_EDGES {
        detect_pass(image, edge, &mut all)?;
    }
    all.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut keep: Vec<Detection> = Vec::new();
    for d in all {
        if keep.len() == MAX_FACES {
            break;
        }
        if keep.iter().all(|k| iou(&k.bbox, &d.bbox) < NMS_IOU) {
            keep.push(d);
        }
    }
    Ok(keep)
}

// Face mesh indices: outer corner, inner corner, three upper and three lower lid points.
const RIGHT_EYE: (usize, usize, [usize; 3], [usize; 3]) =
    (33, 133, [160, 159, 158], [144, 145, 153]);
const LEFT_EYE: (usize, usize, [usize; 3], [usize; 3]) =
    (263, 362, [387, 386, 385], [373, 374, 380]);
const NOSE_TIP: usize = 1;

fn eye_aspect(mesh: &[f32], eye: (usize, usize, [usize; 3], [usize; 3])) -> f32 {
    let p = |i: usize| [mesh[i * 3], mesh[i * 3 + 1]];
    let d = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let width = d(p(eye.0), p(eye.1)).max(f32::EPSILON);
    let height: f32 = eye
        .2
        .iter()
        .zip(eye.3)
        .map(|(&u, l)| d(p(u), p(l)))
        .sum::<f32>()
        / 3.;
    height / width
}

/// Runs the face mesh on one detected face and measures its eyes.
fn measure(image: &Image, face: &Detection) -> Result<FaceEyes> {
    let models = models()?;
    let [mh, mw, mc] = models.mesh;
    ensure!(mc == 3, "face mesh expects RGB input");
    let [re, le] = [face.points[0], face.points[1]];
    let angle = (le[1] - re[1]).atan2(le[0] - re[0]);
    let (cos, sin) = (angle.cos(), angle.sin());
    let center = [
        face.bbox[0] + face.bbox[2] / 2.,
        face.bbox[1] + face.bbox[3] / 2.,
    ];
    let size = face.bbox[2].max(face.bbox[3]) * CROP_SCALE;
    // Supersample when the crop shrinks a large face, to avoid aliasing.
    let n = ((size / mw as f32).ceil() as usize).clamp(1, 4);
    let mut data = vec![0f32; mh * mw * 3];
    for v in 0..mh {
        for u in 0..mw {
            let mut sum = [0f32; 3];
            for sy in 0..n {
                for sx in 0..n {
                    let fu = (u as f32 + (sx as f32 + 0.5) / n as f32) / mw as f32 - 0.5;
                    let fv = (v as f32 + (sy as f32 + 0.5) / n as f32) / mh as f32 - 0.5;
                    let (du, dv) = (fu * size, fv * size);
                    let p = image.bilinear(
                        center[0] + du * cos - dv * sin,
                        center[1] + du * sin + dv * cos,
                    );
                    for c in 0..3 {
                        sum[c] += p[c];
                    }
                }
            }
            let o = (v * mw + u) * 3;
            let norm = 255. * (n * n) as f32;
            for c in 0..3 {
                data[o + c] = sum[c] / norm;
            }
        }
    }
    let outputs = models.landmarks.run(Tensor::new(mh, mw, 3, data)?)?;
    let mesh = &outputs
        .iter()
        .find(|(_, t)| t.data.len() >= 468 * 3)
        .context("face mesh landmarks missing")?
        .1
        .data;
    let presence_logit = outputs
        .iter()
        .find(|(name, t)| t.data.len() == 1 && name.as_str() == "Identity_1")
        .or_else(|| outputs.iter().find(|(_, t)| t.data.len() == 1))
        .map_or(0., |(_, t)| t.data[0]);
    let presence = 1. / (1. + (-presence_logit).exp());
    let x = |i: usize| mesh[i * 3];
    let (outer_r, outer_l) = (x(RIGHT_EYE.0), x(LEFT_EYE.0));
    let span = outer_l - outer_r;
    let yaw = if span.abs() > f32::EPSILON {
        ((x(NOSE_TIP) - outer_r) / span - 0.5) * 2.
    } else {
        1.
    };
    let (w, h) = (image.width as f32, image.height as f32);
    Ok(FaceEyes {
        bbox: [
            face.bbox[0] / w,
            face.bbox[1] / h,
            face.bbox[2] / w,
            face.bbox[3] / h,
        ],
        detection: face.score,
        presence,
        ear: [eye_aspect(mesh, RIGHT_EYE), eye_aspect(mesh, LEFT_EYE)],
        yaw: yaw.clamp(-1., 1.),
        eye_distance: (le[0] - re[0]).hypot(le[1] - re[1]),
    })
}

/// Finds faces and measures their eyes. Blocking CPU work: call off the UI thread.
pub fn analyze(image: &Image) -> Result<EyeReport> {
    ensure!(
        image.width > 0 && image.height > 0 && image.rgba.len() == image.width * image.height * 4,
        "analysis image size does not match its pixels"
    );
    if let Some(faces) = analyze_in_kernel(image) {
        return Ok(report(image, faces));
    }
    interpret(image)
}

fn analyze_in_kernel(image: &Image) -> Option<Vec<FaceEyes>> {
    let [detector, mesh] = kernel_models()?;
    let size = (image.width.try_into().ok()?, image.height.try_into().ok()?);
    let faces = crate::kernels::eyes::analyze(image.rgba, size, detector, mesh)?;
    Some(
        faces
            .into_iter()
            .map(
                |[
                    x,
                    y,
                    w,
                    h,
                    detection,
                    presence,
                    right,
                    left,
                    yaw,
                    eye_distance,
                ]| FaceEyes {
                    bbox: [x, y, w, h],
                    detection,
                    presence,
                    ear: [right, left],
                    yaw,
                    eye_distance,
                },
            )
            .collect(),
    )
}

fn report(image: &Image, faces: Vec<FaceEyes>) -> EyeReport {
    EyeReport {
        version: ANALYSIS_VERSION,
        width: image.width as u32,
        height: image.height as u32,
        faces,
    }
}

/// The same analysis without the kernels.
fn interpret(image: &Image) -> Result<EyeReport> {
    let mut faces = Vec::new();
    for face in detect(image)? {
        let eye_distance =
            (face.points[1][0] - face.points[0][0]).hypot(face.points[1][1] - face.points[0][1]);
        // Too small to judge: record the face without running the mesh.
        if eye_distance < MIN_EYE_DISTANCE {
            let (w, h) = (image.width as f32, image.height as f32);
            faces.push(FaceEyes {
                bbox: [
                    face.bbox[0] / w,
                    face.bbox[1] / h,
                    face.bbox[2] / w,
                    face.bbox[3] / h,
                ],
                detection: face.score,
                presence: 0.,
                ear: [OPEN_EAR; 2],
                yaw: 0.,
                eye_distance,
            });
            continue;
        }
        faces.push(measure(image, &face)?);
    }
    Ok(report(image, faces))
}

#[cfg(test)]
mod kernel_tests;
#[cfg(test)]
mod tests;
