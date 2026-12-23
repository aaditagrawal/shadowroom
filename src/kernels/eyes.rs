//! Closed-eye analysis (`kernels/eyes/`): the networks, their input and their output.
use super::{Kernel, blood};
use std::cell::RefCell;

blood! {
    fn sr_eyes_model(file: *const u8, file_len: usize, format: u32, plan: *mut u32, plan_len: usize, weights: *mut f32, weights_len: usize, need: *mut u64, need_len: usize) -> i32;
    fn sr_auto_reject(state: *const u8, state_len: usize, group: *const u32, group_len: usize, end: *const u32, end_len: usize, faces: *const f32, faces_len: usize, groups: u32, threshold: f32, room: *mut u32, room_len: usize, reject: *mut u8, reject_len: usize, need: *mut u64, need_len: usize) -> i32;
    fn sr_eyes_analyze(rgba: *const u8, rgba_len: usize, width: u32, height: u32, detector: *const u32, detector_len: usize, detector_weights: *const f32, detector_weights_len: usize, mesh: *const u32, mesh_len: usize, mesh_weights: *const f32, mesh_weights_len: usize, scratch: *mut f32, scratch_len: usize, faces: *mut f32, faces_len: usize, counts: *mut u64, counts_len: usize) -> i32;
    #[cfg_attr(not(test), allow(dead_code))]
    fn sr_eyes_net(plan: *const u32, plan_len: usize, weights: *const f32, weights_len: usize, input: *const f32, input_len: usize, height: u32, width: u32, channels: u32, scratch: *mut f32, scratch_len: usize, out: *mut f32, out_len: usize, need: *mut u64, need_len: usize) -> i32;
}

/// Floats in whole cache lines: a vector load that crosses a line costs twice.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Line([f32; Self::FLOATS]);
impl Line {
    const FLOATS: usize = 16;
    fn zeroed(floats: usize) -> Vec<Self> {
        vec![Self([0.; Self::FLOATS]); floats.div_ceil(Self::FLOATS)]
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Format {
    Onnx = 1,
    Tflite = 2,
}

/// A network in the form the kernels run.
pub(crate) struct Model {
    plan: Vec<u32>,
    weights: Vec<Line>,
}

/// 1 done, 2 refused, 3 when `plan` words or `weights` floats are fewer than `need`.
fn read_model(
    file: &[u8],
    format: Format,
    plan: &mut [u32],
    weights: &mut [Line],
    need: &mut [u64; 2],
) -> i32 {
    // SAFETY: each pointer covers its length and the outputs are exclusively ours.
    unsafe {
        sr_eyes_model(
            file.as_ptr(),
            file.len(),
            format as u32,
            plan.as_mut_ptr(),
            plan.len(),
            weights.as_mut_ptr().cast(),
            weights.len() * Line::FLOATS,
            need.as_mut_ptr(),
            need.len(),
        )
    }
}

impl Model {
    /// `None` when the kernels are off or do not support the model.
    pub(crate) fn load(file: &[u8], format: Format) -> Option<Self> {
        static KERNEL: Kernel = Kernel::new("sr_eyes_model");
        // Half floats double in size and blocks are padded; both buffers shrink below.
        let mut plan = vec![0u32; 16 * 1024];
        let mut weights = Line::zeroed(file.len());
        loop {
            let mut need = [0u64; 2];
            let code =
                KERNEL.run(|| read_model(file, format, &mut plan, &mut weights, &mut need))?;
            let (words, floats) = (need[0] as usize, need[1] as usize);
            match code {
                1 => {
                    plan.truncate(words);
                    plan.shrink_to_fit();
                    weights.truncate(floats.div_ceil(Line::FLOATS));
                    weights.shrink_to_fit();
                    return Some(Self { plan, weights });
                }
                3 if words > plan.len() || floats > weights.len() * Line::FLOATS => {
                    plan.resize(words.max(plan.len()), 0);
                    weights = Line::zeroed(floats);
                }
                _ => return None,
            }
        }
    }
}

/// Most faces one photo reports, and the floats that describe each.
pub(crate) const MAX_FACES: usize = 24;
pub(crate) const FACE: usize = 10;

thread_local! {
    /// Room for every tensor of a photo. Scan threads end with their job and free it.
    static SCRATCH: RefCell<Vec<Line>> = const { RefCell::new(Vec::new()) };
}

/// Faces in straight RGBA pixels: box, detection, presence, both eye ratios, yaw, eye distance.
pub(crate) fn analyze(
    rgba: &[u8],
    size: (u32, u32),
    detector: &Model,
    mesh: &Model,
) -> Option<Vec<[f32; FACE]>> {
    static KERNEL: Kernel = Kernel::new("sr_eyes_analyze");
    let mut faces = [[0f32; FACE]; MAX_FACES];
    let mut counts = [0u64; 2];
    SCRATCH.with_borrow_mut(|scratch| {
        loop {
            // SAFETY: each pointer covers its length; `scratch`, `faces` and
            // `counts` are separate exclusive borrows.
            let code = KERNEL.run(|| unsafe {
                sr_eyes_analyze(
                    rgba.as_ptr(),
                    rgba.len(),
                    size.0,
                    size.1,
                    detector.plan.as_ptr(),
                    detector.plan.len(),
                    detector.weights.as_ptr().cast(),
                    detector.weights.len() * Line::FLOATS,
                    mesh.plan.as_ptr(),
                    mesh.plan.len(),
                    mesh.weights.as_ptr().cast(),
                    mesh.weights.len() * Line::FLOATS,
                    scratch.as_mut_ptr().cast(),
                    scratch.len() * Line::FLOATS,
                    faces.as_flattened_mut().as_mut_ptr(),
                    FACE * MAX_FACES,
                    counts.as_mut_ptr(),
                    counts.len(),
                )
            })?;
            let floats = counts[1] as usize;
            match code {
                1 => return Some(faces[..counts[0] as usize].to_vec()),
                3 if floats > scratch.len() * Line::FLOATS => *scratch = Line::zeroed(floats),
                _ => return None,
            }
        }
    })
}

/// Runs one network and returns its outputs back to back in declaration order.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn network(
    model: &Model,
    input: &[f32],
    (height, width, channels): (usize, usize, usize),
) -> Option<Vec<f32>> {
    static KERNEL: Kernel = Kernel::new("sr_eyes_net");
    let (mut scratch, mut out) = (Vec::<Line>::new(), Vec::<f32>::new());
    for _ in 0..2 {
        let mut need = [0u64; 2];
        // SAFETY: as for `analyze`.
        let code = KERNEL.run(|| unsafe {
            sr_eyes_net(
                model.plan.as_ptr(),
                model.plan.len(),
                model.weights.as_ptr().cast(),
                model.weights.len() * Line::FLOATS,
                input.as_ptr(),
                input.len(),
                height as u32,
                width as u32,
                channels as u32,
                scratch.as_mut_ptr().cast(),
                scratch.len() * Line::FLOATS,
                out.as_mut_ptr(),
                out.len(),
                need.as_mut_ptr(),
                need.len(),
            )
        })?;
        match code {
            1 => return Some(out),
            3 => {
                scratch = Line::zeroed(need[0] as usize);
                out = vec![0f32; need[1] as usize];
            }
            _ => return None,
        }
    }
    None
}

/// Photos of one selection as the reject planner reads them.
#[derive(Default)]
pub(crate) struct Frames {
    state: Vec<u8>,
    group: Vec<u32>,
    end: Vec<u32>,
    faces: Vec<[f32; 5]>,
    groups: u32,
}

impl Frames {
    pub(crate) const PICKED: u8 = 1;
    pub(crate) const REJECTED: u8 = 2;
    pub(crate) const TRASHED: u8 = 4;
    pub(crate) const CHECKED: u8 = 8;

    pub(crate) fn with_capacity(frames: usize) -> Self {
        Self {
            state: Vec::with_capacity(frames),
            group: Vec::with_capacity(frames),
            end: Vec::with_capacity(frames),
            faces: Vec::with_capacity(frames * 2),
            groups: 0,
        }
    }

    /// `faces` holds presence, eye distance, yaw and both eye ratios of each face.
    pub(crate) fn push(
        &mut self,
        state: u8,
        group: Option<usize>,
        faces: impl Iterator<Item = [f32; 5]>,
    ) -> Option<()> {
        self.state.push(state);
        self.faces.extend(faces);
        self.end.push(self.faces.len().try_into().ok()?);
        self.group.push(match group {
            None => u32::MAX,
            Some(group) => {
                let group = u32::try_from(group).ok().filter(|&g| g < u32::MAX)?;
                self.groups = self.groups.max(group + 1);
                group
            }
        });
        Some(())
    }

    /// One byte per frame, set for those with closed eyes and a better frame in their group.
    pub(crate) fn auto_reject(&self, threshold: f32) -> Option<Vec<u8>> {
        static KERNEL: Kernel = Kernel::new("sr_auto_reject");
        let mut reject = vec![0u8; self.state.len()];
        let mut room = vec![0u32; self.state.len() * 4 + self.groups as usize];
        let mut need = [0u64; 1];
        // SAFETY: each pointer covers its length and the outputs are separate and ours.
        let code = KERNEL.run(|| unsafe {
            sr_auto_reject(
                self.state.as_ptr(),
                self.state.len(),
                self.group.as_ptr(),
                self.group.len(),
                self.end.as_ptr(),
                self.end.len(),
                self.faces.as_flattened().as_ptr(),
                self.faces.as_flattened().len(),
                self.groups,
                threshold,
                room.as_mut_ptr(),
                room.len(),
                reject.as_mut_ptr(),
                reject.len(),
                need.as_mut_ptr(),
                need.len(),
            )
        })?;
        (code == 1).then_some(reject)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// What the loader answers for a possibly damaged file: anything but 0, which is a trap.
    pub(crate) fn answer(file: &[u8], format: Format) -> i32 {
        let mut weights = Line::zeroed(file.len());
        read_model(
            file,
            format,
            &mut vec![0; 16 * 1024],
            &mut weights,
            &mut [0; 2],
        )
    }

    #[test]
    fn damaged_bundled_models_never_trap() {
        if !crate::kernels::available() {
            return;
        }
        let files: [(&[u8], Format); 2] = [
            (
                include_bytes!("../../assets/models/face_detection_yunet_2023mar.onnx"),
                Format::Onnx,
            ),
            (
                include_bytes!("../../assets/models/face_landmarks_detector.tflite"),
                Format::Tflite,
            ),
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            ((seed >> 11) % n as u64) as usize
        };
        for (file, format) in files {
            assert_eq!(answer(file, format), 1);
            assert_eq!(answer(&[], format), 2);
            let mut refused = 0;
            for round in 0..400 {
                let mut bytes = file.to_vec();
                if round % 4 == 0 {
                    bytes.truncate(below(file.len()));
                } else {
                    for _ in 0..1 + below(8) {
                        // Both formats keep their structure near the start or the end.
                        let at = match below(3) {
                            0 => below(file.len()),
                            1 => below(4096),
                            _ => file.len() - 1 - below(65536),
                        };
                        bytes[at] = [0, 1, 127, 128, 255, bytes[at] ^ 4][below(6)];
                    }
                }
                let code = answer(&bytes, format);
                assert!((1..=3).contains(&code), "round {round}: {code}");
                refused += usize::from(code == 2);
            }
            assert!(refused > 100, "{refused} refused");
        }
    }

    #[test]
    fn wrong_sizes_are_errors() {
        if !crate::kernels::available() {
            return;
        }
        let frames =
            |state: &[u8], group: &[u32], end: &[u32], room: &mut [u32], threshold: f32| {
                let (mut reject, mut need) = ([0u8; 2], [0u64; 1]);
                let faces = [0.9f32, 60., 0., 0.05, 0.05, 0.9, 60., 0., 0.3, 0.3];
                // SAFETY: each pointer covers its length.
                let code = unsafe {
                    sr_auto_reject(
                        state.as_ptr(),
                        state.len(),
                        group.as_ptr(),
                        group.len(),
                        end.as_ptr(),
                        end.len(),
                        faces.as_ptr(),
                        faces.len(),
                        1,
                        threshold,
                        room.as_mut_ptr(),
                        room.len(),
                        reject.as_mut_ptr(),
                        reject.len(),
                        need.as_mut_ptr(),
                        need.len(),
                    )
                };
                (code, reject, need[0])
            };
        let checked = [Frames::CHECKED; 2];
        let mut room = [0; 9];
        assert_eq!(
            frames(&checked, &[0, 0], &[1, 2], &mut room, 0.5),
            (1, [1, 0], 9)
        );
        assert_eq!(
            frames(&checked, &[0, 0], &[1, 2], &mut room[..8], 0.5),
            (3, [0, 0], 9)
        );
        assert_eq!(frames(&checked[..1], &[0, 0], &[1, 2], &mut room, 0.5).0, 0);
        assert_eq!(frames(&checked, &[0, 1], &[1, 2], &mut room, 0.5).0, 0);
        assert_eq!(frames(&checked, &[0, 0], &[2, 1], &mut room, 0.5).0, 0);
        assert_eq!(frames(&checked, &[0, 0], &[1, 3], &mut room, 0.5).0, 0);
        assert_eq!(frames(&checked, &[0, 0], &[1, 2], &mut room, f32::NAN).0, 0);
    }
}
