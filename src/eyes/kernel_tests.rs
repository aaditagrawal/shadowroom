//! The kernels in `kernels/eyes/` must repeat the interpreter bit by bit.
use super::{
    net::{Kind, Net, Padding, Tensor},
    *,
};
use crate::kernels::eyes::{network, tests::answer};

struct Random(u64);
impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % n as u64) as usize
    }
    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
    /// Within ±1, and often exactly zero like the output of a ReLU.
    fn float(&mut self) -> f32 {
        match self.below(4) {
            0 => 0.,
            _ => self.below(2_000_001) as f32 / 1e6 - 1.,
        }
    }
    fn floats(&mut self, n: usize) -> Vec<f32> {
        (0..n).map(|_| self.float()).collect()
    }
}

fn bits(values: &[f32]) -> Vec<u32> {
    values.iter().map(|v| v.to_bits()).collect()
}

/// Whether weights and values are finite. The kernels skip or add products with zero, which are
/// NaN for an infinity. The bundled networks have none: their input is bytes, and no pool
/// window lies outside its image.
fn finite(net: Net, input: &[f32], (h, w, c): (usize, usize, usize)) -> bool {
    let weights = |op: &net::Op| match &op.kind {
        Kind::Conv(conv) => conv.weights.iter().chain(&conv.bias).all(|v| v.is_finite()),
        _ => true,
    };
    if !net.ops.iter().all(weights) {
        return false;
    }
    let all = Net {
        outputs: (0..net.ops.len())
            .map(|n| (String::new(), net.ops[n].output))
            .collect(),
        ..net
    };
    interpreted(&all, input, (h, w, c)).is_some_and(|v| v.iter().all(|v| v.is_finite()))
}

/// `None` when the interpreter refuses the input.
fn interpreted(net: &Net, input: &[f32], (h, w, c): (usize, usize, usize)) -> Option<Vec<f32>> {
    let outputs = net
        .run(Tensor::new(h, w, c, input.to_vec()).unwrap())
        .ok()?;
    Some(outputs.into_iter().flat_map(|(_, t)| t.data).collect())
}

#[test]
fn bundled_networks_give_identical_outputs() {
    let Some([detector, mesh]) = kernel_models() else {
        return;
    };
    let models = models().unwrap();
    // The kernels skip or add products with zero. That is exact for finite weights unless a sum
    // is still the negative zero it started from.
    for op in models.detector.ops.iter().chain(&models.landmarks.ops) {
        if let Kind::Conv(conv) = &op.kind {
            assert!(conv.weights.iter().all(|v| v.is_finite()));
            let exact = |v: &f32| v.is_finite() && v.to_bits() != (-0f32).to_bits();
            assert!(conv.bias.iter().all(exact));
        }
    }
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let mut check = |net: &Net, model: &Model, h: usize, w: usize, scale: f32| {
        let input: Vec<f32> = (0..h * w * 3)
            .map(|_| random.below(256) as f32 / 255. * scale)
            .collect();
        let expected = interpreted(net, &input, (h, w, 3)).unwrap();
        let actual = network(model, &input, (h, w, 3)).unwrap();
        assert!(bits(&actual) == bits(&expected), "{h}x{w}");
    };
    for (h, w) in [(32, 32), (32, 256), (224, 32), (96, 160), (320, 224)] {
        check(&models.detector, detector, h, w, 255.);
    }
    for _ in 0..2 {
        check(&models.landmarks, mesh, 256, 256, 1.);
    }
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v > 127 {
        out.push(v as u8 | 128);
        v >>= 7;
    }
    out.push(v as u8);
}
fn number(field: u64, v: i64) -> Vec<u8> {
    let mut out = Vec::new();
    varint(&mut out, field << 3);
    varint(&mut out, v as u64);
    out
}
fn message(field: u64, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    varint(&mut out, field << 3 | 2);
    varint(&mut out, body.len() as u64);
    out.extend(body);
    out
}
fn packed(field: u64, values: &[i64]) -> Vec<u8> {
    let mut body = Vec::new();
    values.iter().for_each(|&v| varint(&mut body, v as u64));
    message(field, &body)
}

/// Builds a random ONNX graph from the operators the detector uses.
struct Builder {
    random: Random,
    nodes: Vec<u8>,
    constants: Vec<u8>,
    /// Shape of every value still in image layout.
    values: Vec<(usize, usize, usize)>,
    names: usize,
    outputs: Vec<String>,
}
impl Builder {
    fn constant(&mut self, dims: &[usize], floats: Option<&[f32]>, ints: &[i64]) -> String {
        self.names += 1;
        let name = format!("k{}", self.names);
        let mut body = packed(1, &dims.iter().map(|&d| d as i64).collect::<Vec<_>>());
        body.extend(number(2, if floats.is_some() { 1 } else { 7 }));
        body.extend(message(8, name.as_bytes()));
        if let Some(floats) = floats {
            let raw: Vec<u8> = floats.iter().flat_map(|v| v.to_le_bytes()).collect();
            let field = self.random.pick(&[4, 9]);
            body.extend(message(field, &raw));
        } else {
            body.extend(packed(7, ints));
        }
        self.constants.extend(message(5, &body));
        name
    }
    fn node(&mut self, op: &str, inputs: &[&str], output: &str, attributes: &[(&str, &[i64])]) {
        let mut body = Vec::new();
        for input in inputs {
            body.extend(message(1, input.as_bytes()));
        }
        body.extend(message(2, output.as_bytes()));
        body.extend(message(4, op.as_bytes()));
        for (name, values) in attributes {
            let mut a = message(1, name.as_bytes());
            match values {
                [v] => a.extend(number(3, *v)),
                _ => a.extend(packed(8, values)),
            }
            body.extend(message(5, &a));
        }
        self.nodes.extend(message(1, &body));
    }
    /// Kernel, strides, dilations and pads that fit an image, and the output size.
    #[allow(clippy::type_complexity)]
    fn window(
        &mut self,
        (h, w): (usize, usize),
        same: bool,
        ceil: bool,
    ) -> ([i64; 2], [i64; 2], [i64; 2], [i64; 4], (usize, usize)) {
        loop {
            let (kh, kw) = if same || self.random.below(2) == 0 {
                self.random.pick(&[(1, 1), (3, 3), (3, 3)])
            } else {
                (1 + self.random.below(5), 1 + self.random.below(5))
            };
            let mut one_or_two = || if same { 1 } else { 1 + self.random.below(2) };
            let (sh, sw, dh, dw) = (one_or_two(), one_or_two(), one_or_two(), one_or_two());
            let mut pads = [kh / 2, kw / 2, kh / 2, kw / 2];
            if !same && self.random.below(2) == 0 {
                pads = std::array::from_fn(|i| self.random.below([kh, kw][i % 2] + 1));
            }
            let axis = |size: usize, k: usize, s: usize, d: usize, pad: usize| {
                let steps = (size + pad).checked_sub((k - 1) * d + 1)?;
                Some(if ceil { steps.div_ceil(s) } else { steps / s } + 1)
            };
            let (Some(oh), Some(ow)) = (
                axis(h, kh, sh, dh, pads[0] + pads[2]),
                axis(w, kw, sw, dw, pads[1] + pads[3]),
            ) else {
                continue;
            };
            return (
                [kh as i64, kw as i64],
                [sh as i64, sw as i64],
                [dh as i64, dw as i64],
                pads.map(|p| p as i64),
                (oh, ow),
            );
        }
    }
    fn conv(&mut self, from: usize, same: bool, depthwise: bool) {
        let (h, w, c) = self.values[from];
        let depthwise = depthwise && c > 1;
        let out_c = match same || depthwise {
            true => c,
            false => self.random.pick(&[1, 2, 5, 8, 16, 23, 32, 64, 71]),
        };
        let (k, strides, dilations, pads, (oh, ow)) = self.window((h, w), same, false);
        let group_in = if depthwise { 1 } else { c };
        let dims = [out_c, group_in, k[0] as usize, k[1] as usize];
        let weights = self.random.floats(dims.iter().product());
        let weights = self.constant(&dims, Some(&weights), &[]);
        let bias = self.random.floats(out_c);
        let bias = self.constant(&[out_c], Some(&bias), &[]);
        let biased = self.random.below(4) > 0;
        let input = format!("v{from}");
        let inputs = [&input[..], &weights, &bias];
        let groups = if depthwise { c as i64 } else { 1 };
        self.node(
            "Conv",
            &inputs[..2 + usize::from(biased)],
            &format!("v{}", self.values.len()),
            &[
                ("kernel_shape", &k),
                ("strides", &strides),
                ("dilations", &dilations),
                ("pads", &pads),
                ("group", &[groups]),
            ],
        );
        self.values.push((oh, ow, out_c));
    }
    fn step(&mut self) {
        // Mostly continue from the newest value, sometimes branch.
        let last = self.values.len() - 1;
        let from = match self.random.below(4) {
            0 => self.random.below(last + 1),
            _ => last,
        };
        let (h, w, c) = self.values[from];
        let (input, output) = (format!("v{from}"), format!("v{}", last + 1));
        match self.random.below(10) {
            0..3 => self.conv(from, false, false),
            3..5 => self.conv(from, false, true),
            5 => {
                let depthwise = self.random.below(2) == 0;
                self.conv(from, true, depthwise);
                let sum = format!("v{}", self.values.len());
                let operands = match self.random.below(2) {
                    0 => [&output[..], &input],
                    _ => [&input[..], &output],
                };
                self.node("Add", &operands, &sum, &[]);
                self.values.push((h, w, c));
            }
            6 => {
                let ceil = self.random.below(2);
                let (k, strides, dilations, pads, (oh, ow)) = self.window((h, w), false, ceil == 1);
                self.node(
                    "MaxPool",
                    &[&input],
                    &output,
                    &[
                        ("kernel_shape", &k),
                        ("strides", &strides),
                        ("dilations", &dilations),
                        ("pads", &pads),
                        ("ceil_mode", &[ceil as i64]),
                    ],
                );
                self.values.push((oh, ow, c));
            }
            7 if h * w < 600 => {
                let factor = 1 + self.random.below(3);
                let scales = [1., 1., factor as f32, factor as f32];
                let scales = self.constant(&[4], Some(&scales), &[]);
                self.node("Upsample", &[&input, &scales], &output, &[]);
                self.values.push((h * factor, w * factor, c));
            }
            8 => {
                self.node("Sigmoid", &[&input], &output, &[]);
                self.values.push((h, w, c));
            }
            _ => {
                self.node("Relu", &[&input], &output, &[]);
                self.values.push((h, w, c));
            }
        }
    }
    /// The file, and the input size it was made for.
    fn build(seed: u64) -> (Vec<u8>, (usize, usize, usize), Random) {
        let mut random = Random(seed);
        let size = (
            1 + random.below(24),
            1 + random.below(24),
            random.pick(&[1, 3, 3, 8, 17]),
        );
        let mut b = Self {
            random,
            nodes: Vec::new(),
            constants: Vec::new(),
            values: vec![size],
            names: 0,
            outputs: Vec::new(),
        };
        for _ in 0..1 + b.random.below(8) {
            b.step();
        }
        for i in 1..b.values.len() {
            if i + 1 < b.values.len() && b.random.below(3) > 0 {
                continue;
            }
            let mut name = format!("v{i}");
            if b.random.below(2) == 0 {
                let c = b.values[i].2 as i64;
                let (nhwc, flat) = (format!("t{i}"), format!("r{i}"));
                b.node("Transpose", &[&name], &nhwc, &[("perm", &[0, 2, 3, 1])]);
                let shape = b.constant(&[3], None, &[1, -1, c]);
                b.node("Reshape", &[&nhwc, &shape], &flat, &[]);
                name = flat;
            }
            b.outputs.push(name);
        }
        let mut graph = b.nodes;
        graph.extend(b.constants);
        graph.extend(message(11, &message(1, b"v0")));
        for name in &b.outputs {
            graph.extend(message(12, &message(1, name.as_bytes())));
        }
        (message(7, &graph), size, b.random)
    }
}

/// Good test: caught the eyes kernel trapping when no tap fell inside the image.
#[test]
fn random_networks_give_identical_outputs() {
    if !crate::kernels::available() {
        return;
    }
    let mut compared = 0;
    for seed in 1..=600_u64 {
        let (file, size, mut random) = Builder::build(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let net = formats::load_onnx(&file).unwrap();
        let model = Model::load(&file, Format::Onnx).expect("supported model");
        let input = random.floats(size.0 * size.1 * size.2);
        let expected = interpreted(&net, &input, size).unwrap();
        let actual = network(&model, &input, size).expect("supported network");
        if bits(&actual) != bits(&expected) {
            let shown = format!("{net:?}");
            assert!(!finite(net, &input, size), "seed {seed}: {shown}");
        } else {
            compared += 1;
        }
    }
    assert!(compared > 550, "{compared} compared");
}

/// Whether a damaged model is still cheap to run.
fn runnable(net: &Net) -> bool {
    let window = |w: &net::Window| {
        let pads = match w.padding {
            Padding::Explicit(pads) => pads,
            Padding::Same => [0; 4],
        };
        pads.iter().chain([&w.kh, &w.kw]).all(|&n| n < 40)
    };
    net.ops.iter().all(|op| match &op.kind {
        Kind::Conv(conv) => window(&conv.window),
        Kind::MaxPool(w) => window(w),
        Kind::Upsample(factor) => *factor < 4,
        _ => true,
    })
}

/// A damaged model may be refused, never misread.
///
/// Good test: caught the eyes kernel trapping and the Rust loader panicking on damaged models.
#[test]
fn damaged_networks_are_refused_or_run_the_same() {
    if !crate::kernels::available() {
        return;
    }
    let (mut ran, mut refused) = (0, 0);
    for seed in 1..=1000_u64 {
        let (mut file, size, mut random) = Builder::build(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
        for _ in 0..1 + random.below(3) {
            let at = match random.below(3) {
                // Names, attributes and shapes sit at the start, weights behind them.
                0 => random.below(file.len()),
                _ => random.below(file.len().min(400)),
            };
            file[at] = random.pick(&[0, 1, 127, 128, 255, file[at] ^ 1, file[at] ^ 16]);
        }
        if random.below(5) == 0 {
            file.truncate(random.below(file.len()));
        }
        let net = formats::load_onnx(&file);
        assert_ne!(answer(&file, Format::Onnx), 0, "seed {seed}");
        let Some(model) = Model::load(&file, Format::Onnx) else {
            refused += 1;
            continue;
        };
        let net = net.expect("only the kernel accepts this model");
        if !runnable(&net) {
            continue;
        }
        let input = random.floats(size.0 * size.1 * size.2);
        let expected = interpreted(&net, &input, size);
        let actual = network(&model, &input, size);
        if actual.as_deref().map(bits) != expected.as_deref().map(bits) {
            let shown = format!("{net:?}");
            // A value computed twice is refused, and Rust keeps the later one.
            let mut outputs = vec![net.input];
            outputs.extend(net.ops.iter().map(|op| op.output));
            outputs.sort_unstable();
            let twice = outputs.windows(2).any(|w| w[0] == w[1]);
            assert!(
                actual.is_none() && twice || !finite(net, &input, size),
                "seed {seed}: {shown}"
            );
        }
        ran += 1;
    }
    assert!(ran > 100 && refused > 100, "{ran} ran, {refused} refused");
}

/// A cartoon face the detector accepts.
fn draw_face(rgba: &mut [u8], width: usize, (cx, cy): (f32, f32), size: f32, eyes_open: bool) {
    let height = rgba.len() / 4 / width;
    let inside = |x: f32, y: f32, ox: f32, oy: f32, rx: f32, ry: f32| {
        ((x - ox) / rx).powi(2) + ((y - oy) / ry).powi(2) < 1.
    };
    for y in 0..height {
        for x in 0..width {
            let (u, v) = ((x as f32 - cx) / size, (y as f32 - cy) / size);
            if u.abs() > 1.1 || v.abs() > 1.4 {
                continue;
            }
            let mut ink = None;
            if inside(u, v, 0., -0.15, 0.82, 1.1) {
                ink = Some([52, 36, 28]);
            }
            if inside(u, v, 0., 0., 0.7, 0.95) {
                let shade = 1. - 0.35 * u.abs() - 0.1 * v.abs();
                ink = Some([224., 178., 150.].map(|c: f32| (c * shade) as u8));
            }
            for side in [-1., 1.] {
                if inside(u, v, side * 0.29, -0.36, 0.18, 0.035) {
                    ink = Some([60, 40, 30]);
                }
                if inside(u, v, side * 0.29, -0.17, 0.15, 0.1) {
                    ink = Some([170, 120, 100]);
                }
                let lid = if eyes_open { 0.065 } else { 0.012 };
                if inside(u, v, side * 0.29, -0.17, 0.13, lid) {
                    ink = Some([238, 236, 232]);
                    if !eyes_open || inside(u, v, side * 0.29, -0.17, 0.06, 0.065) {
                        ink = Some([35, 25, 22]);
                    }
                }
                if inside(u, v, side * 0.07, 0.19, 0.04, 0.025) {
                    ink = Some([110, 65, 55]);
                }
            }
            if inside(u, v, 0., 0.05, 0.05, 0.16) {
                ink = Some([240, 196, 170]);
            }
            if inside(u, v, 0., 0.47, 0.26, 0.075) {
                ink = Some([168, 72, 72]);
            }
            if let Some(ink) = ink {
                rgba[(y * width + x) * 4..][..3].copy_from_slice(&ink);
            }
        }
    }
}

fn report_bits(report: &EyeReport) -> Vec<[u32; 10]> {
    let values = |f: &FaceEyes| {
        let [x, y, w, h] = f.bbox;
        [
            x,
            y,
            w,
            h,
            f.detection,
            f.presence,
            f.ear[0],
            f.ear[1],
            f.yaw,
            f.eye_distance,
        ]
        .map(f32::to_bits)
    };
    report.faces.iter().map(values).collect()
}

/// Sizes that shrink, stay, grow, or leave one row of the detector input.
#[test]
fn reports_are_identical() {
    if kernel_models().is_none() {
        return;
    }
    let mut random = Random(0x1234_5678_9abc_def1);
    let (mut faces, mut measured) = (0, 0);
    let sizes = [
        (1, 1),
        (1, 700),
        (900, 2),
        (33, 31),
        (320, 320),
        (640, 427),
        (641, 480),
        (700, 1100),
        (1280, 853),
        (1601, 1067),
        (2560, 1707),
        (1707, 2560),
        (5400, 60),
    ];
    for (round, &(width, height)) in sizes.iter().enumerate() {
        let noise = 1 + random.below(40);
        let base = random.below(160);
        let mut rgba: Vec<u8> = (0..width * height * 4)
            .map(|i| match i % 4 {
                3 => random.below(256) as u8,
                _ => (base + i / 4 % width * 40 / width + random.below(noise)) as u8,
            })
            .collect();
        let edge = width.min(height) as f32;
        for n in 0..3 {
            let size = edge * [0.36, 0.16, 0.09][n];
            let place = (
                width as f32 * [0.35, 0.75, 0.97][n],
                height as f32 * [0.5, 0.3, 0.8][n],
            );
            draw_face(&mut rgba, width, place, size, (n + round) % 2 == 0);
        }
        let image = Image {
            width,
            height,
            rgba: &rgba,
        };
        let expected = interpret(&image).unwrap();
        match analyze_in_kernel(&image) {
            Some(faces) => assert_eq!(
                report_bits(&report(&image, faces)),
                report_bits(&expected),
                "{width}x{height}"
            ),
            // Only a photo beyond the size of any preview goes to the interpreter.
            None => assert!(width > 5000),
        }
        faces += expected.faces.len();
        measured += expected.faces.iter().filter(|f| f.presence > 0.).count();
    }
    assert!(
        faces >= 8 && measured >= 5,
        "{faces} faces, {measured} measured"
    );
}

#[test]
fn reject_plans_are_identical() {
    use crate::model::Flag;

    if !crate::kernels::available() {
        return;
    }
    let mut random = Random(0x0dd0_beef_cafe_f00d);
    let mut proposed = 0;
    for round in 0..500 {
        let count = if round < 20 { round } else { random.below(60) };
        let reports: Vec<EyeReport> = (0..count)
            .map(|_| EyeReport {
                faces: (0..random.below(6))
                    .map(|_| FaceEyes {
                        bbox: [0.; 4],
                        detection: 1.,
                        presence: random.pick(&[0.99, 0.9, 0.5, 0.49, f32::NAN]),
                        ear: std::array::from_fn(|_| {
                            random.pick(&[0.3, 0.25, 0.2, 0.175, 0.1375, 0.115, 0.05, -1.])
                        }),
                        yaw: random.pick(&[0., 0.1, -0.3, 0.55, -0.55, 0.56, f32::NAN]),
                        eye_distance: random.pick(&[60., 40., 20., 19.9]),
                    })
                    .collect(),
                ..Default::default()
            })
            .collect();
        let frames: Vec<Frame> = reports
            .iter()
            .enumerate()
            .map(|(i, report)| Frame {
                id: i as i64 * 7 - 20,
                flag: random.pick(&[Flag::None, Flag::None, Flag::None, Flag::Pick, Flag::Reject]),
                trashed: random.below(12) == 0,
                report: (random.below(12) > 0).then_some(report),
            })
            .collect();
        let bursts = 1 + random.below(12);
        let group_of: HashMap<i64, usize> = frames
            .iter()
            .filter_map(|f| (random.below(10) > 0).then(|| (f.id, random.below(bursts) * 3)))
            .collect();
        for sensitivity in Sensitivity::ALL {
            let options = AutoRejectOptions {
                sensitivity,
                require_better_frame: true,
            };
            let expected = plan_in_rust(&frames, &group_of, options);
            assert_eq!(
                plan_in_kernel(&frames, &group_of, sensitivity).unwrap(),
                expected
            );
            proposed += expected.len();
        }
    }
    assert!(proposed > 166);
}
