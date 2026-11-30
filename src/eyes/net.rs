//! A deliberately small CPU interpreter for the two bundled vision networks.
//!
//! Only the operators those graphs use exist here. Tensors are a single
//! image in height × width × channel order (TFLite's native NHWC with N = 1);
//! ONNX graphs are converted to the same layout when they are loaded, so one
//! set of kernels serves both. Inner loops run over the contiguous channel
//! axis, which the compiler vectorizes without platform intrinsics.
use anyhow::{Result, bail, ensure};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    None,
    Relu,
    Relu6,
}
impl Act {
    fn apply(self, data: &mut [f32]) {
        match self {
            Self::None => {}
            Self::Relu => data.iter_mut().for_each(|v| *v = v.max(0.)),
            Self::Relu6 => data.iter_mut().for_each(|v| *v = v.clamp(0., 6.)),
        }
    }
}

/// One image, `h × w × c`, channel fastest.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tensor {
    pub h: usize,
    pub w: usize,
    pub c: usize,
    pub data: Vec<f32>,
}
impl Tensor {
    pub fn new(h: usize, w: usize, c: usize, data: Vec<f32>) -> Result<Self> {
        ensure!(
            h * w * c == data.len(),
            "tensor shape does not match its data"
        );
        Ok(Self { h, w, c, data })
    }
    fn zeros(h: usize, w: usize, c: usize) -> Self {
        Self {
            h,
            w,
            c,
            data: vec![0.; h * w * c],
        }
    }
}

/// Spatial padding: fixed (ONNX) or TFLite's input-dependent SAME rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Padding {
    /// top, left, bottom, right
    Explicit([usize; 4]),
    Same,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    pub kh: usize,
    pub kw: usize,
    pub sh: usize,
    pub sw: usize,
    pub dh: usize,
    pub dw: usize,
    pub padding: Padding,
    /// ONNX MaxPool ceil_mode: a partial last window still produces output.
    pub ceil: bool,
}
impl Window {
    /// Output size and the leading (top, left) padding for an input size.
    fn geometry(&self, h: usize, w: usize) -> Result<(usize, usize, usize, usize)> {
        let span_h = (self.kh - 1) * self.dh + 1;
        let span_w = (self.kw - 1) * self.dw + 1;
        let axis = |size: usize, span: usize, stride: usize, before: usize, after: usize| {
            let padded = size + before + after;
            if padded < span {
                bail!("window larger than its padded input");
            }
            let steps = padded - span;
            Ok(if self.ceil {
                steps.div_ceil(stride) + 1
            } else {
                steps / stride + 1
            })
        };
        match self.padding {
            Padding::Explicit([top, left, bottom, right]) => Ok((
                axis(h, span_h, self.sh, top, bottom)?,
                axis(w, span_w, self.sw, left, right)?,
                top,
                left,
            )),
            Padding::Same => {
                let oh = h.div_ceil(self.sh);
                let ow = w.div_ceil(self.sw);
                let total_h = ((oh - 1) * self.sh + span_h).saturating_sub(h);
                let total_w = ((ow - 1) * self.sw + span_w).saturating_sub(w);
                Ok((oh, ow, total_h / 2, total_w / 2))
            }
        }
    }
    /// The input coordinate for an output position and kernel tap, if inside.
    #[inline]
    fn source(
        out: usize,
        stride: usize,
        tap: usize,
        dilation: usize,
        pad: usize,
        size: usize,
    ) -> Option<usize> {
        (out * stride + tap * dilation)
            .checked_sub(pad)
            .filter(|&i| i < size)
    }
}

#[derive(Debug)]
pub(crate) struct Conv {
    pub window: Window,
    pub in_c: usize,
    pub out_c: usize,
    /// Dense: `[kh][kw][in_c][out_c]`. Depthwise: `[kh][kw][c]`.
    pub weights: Vec<f32>,
    pub bias: Vec<f32>,
    pub depthwise: bool,
    pub act: Act,
}

#[derive(Debug)]
pub(crate) enum Kind {
    Conv(Conv),
    MaxPool(Window),
    Add(Act),
    PRelu(Vec<f32>),
    Relu,
    Sigmoid,
    /// Zero padding: (before, after) for height, width, channel.
    Pad([[usize; 2]; 3]),
    /// Nearest-neighbour upsampling by an integer factor.
    Upsample(usize),
    /// A reshape or layout-preserving transpose: same data, new shape.
    Reshape([Option<usize>; 3]),
}

#[derive(Debug)]
pub(crate) struct Op {
    pub kind: Kind,
    pub inputs: Vec<usize>,
    pub output: usize,
}

/// A loaded graph: operators in execution order over numbered values.
#[derive(Debug)]
pub(crate) struct Net {
    pub ops: Vec<Op>,
    pub values: usize,
    pub input: usize,
    pub outputs: Vec<(String, usize)>,
}
impl Net {
    /// Runs the graph and returns the named outputs in declaration order.
    pub fn run(&self, input: Tensor) -> Result<Vec<(String, Tensor)>> {
        let mut last_use = vec![0usize; self.values];
        for (n, op) in self.ops.iter().enumerate() {
            for &i in &op.inputs {
                last_use[i] = n;
            }
        }
        for (_, i) in &self.outputs {
            last_use[*i] = usize::MAX;
        }
        let mut values: Vec<Option<Tensor>> = (0..self.values).map(|_| None).collect();
        values[self.input] = Some(input);
        for (n, op) in self.ops.iter().enumerate() {
            let get = |k: usize| -> Result<&Tensor> {
                values[op.inputs[k]]
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("graph value used before it was computed"))
            };
            let out = match &op.kind {
                Kind::Conv(conv) => conv2d(conv, get(0)?)?,
                Kind::MaxPool(window) => max_pool(window, get(0)?)?,
                Kind::Add(act) => add(get(0)?, get(1)?, *act)?,
                Kind::PRelu(alpha) => prelu(get(0)?, alpha)?,
                Kind::Relu => map(get(0)?, |v| v.max(0.)),
                Kind::Sigmoid => map(get(0)?, |v| 1. / (1. + (-v).exp())),
                Kind::Pad(pads) => pad(get(0)?, pads),
                Kind::Upsample(factor) => upsample(get(0)?, *factor),
                Kind::Reshape(shape) => reshape(get(0)?, shape)?,
            };
            values[op.output] = Some(out);
            for &i in &op.inputs {
                if last_use[i] == n {
                    values[i] = None;
                }
            }
        }
        self.outputs
            .iter()
            .map(|(name, i)| {
                values[*i]
                    .take()
                    .map(|t| (name.clone(), t))
                    .ok_or_else(|| anyhow::anyhow!("graph output {name} was not computed"))
            })
            .collect()
    }
}

fn map(x: &Tensor, f: impl Fn(f32) -> f32) -> Tensor {
    Tensor {
        h: x.h,
        w: x.w,
        c: x.c,
        data: x.data.iter().map(|&v| f(v)).collect(),
    }
}

pub(crate) fn conv2d(conv: &Conv, x: &Tensor) -> Result<Tensor> {
    ensure!(
        x.c == conv.in_c,
        "convolution input has {} channels, expected {}",
        x.c,
        conv.in_c
    );
    let w = &conv.window;
    let (oh, ow, pt, pl) = w.geometry(x.h, x.w)?;
    let oc = conv.out_c;
    let mut out = Tensor::zeros(oh, ow, oc);
    for row in out.data.chunks_exact_mut(oc) {
        row.copy_from_slice(&conv.bias);
    }
    let ic = conv.in_c;
    for oy in 0..oh {
        for ox in 0..ow {
            let o = &mut out.data[(oy * ow + ox) * oc..][..oc];
            for ky in 0..w.kh {
                let Some(iy) = Window::source(oy, w.sh, ky, w.dh, pt, x.h) else {
                    continue;
                };
                for kx in 0..w.kw {
                    let Some(ix) = Window::source(ox, w.sw, kx, w.dw, pl, x.w) else {
                        continue;
                    };
                    let input = &x.data[(iy * x.w + ix) * ic..][..ic];
                    let tap = ky * w.kw + kx;
                    if conv.depthwise {
                        let weights = &conv.weights[tap * oc..][..oc];
                        for ((o, &v), &k) in o.iter_mut().zip(input).zip(weights) {
                            *o += v * k;
                        }
                    } else {
                        let weights = &conv.weights[tap * ic * oc..][..ic * oc];
                        for (&v, k) in input.iter().zip(weights.chunks_exact(oc)) {
                            for (o, &k) in o.iter_mut().zip(k) {
                                *o += v * k;
                            }
                        }
                    }
                }
            }
        }
    }
    conv.act.apply(&mut out.data);
    Ok(out)
}

fn max_pool(w: &Window, x: &Tensor) -> Result<Tensor> {
    let (oh, ow, pt, pl) = w.geometry(x.h, x.w)?;
    let c = x.c;
    let mut out = Tensor {
        data: vec![f32::NEG_INFINITY; oh * ow * c],
        h: oh,
        w: ow,
        c,
    };
    for oy in 0..oh {
        for ox in 0..ow {
            let o = &mut out.data[(oy * ow + ox) * c..][..c];
            for ky in 0..w.kh {
                let Some(iy) = Window::source(oy, w.sh, ky, w.dh, pt, x.h) else {
                    continue;
                };
                for kx in 0..w.kw {
                    let Some(ix) = Window::source(ox, w.sw, kx, w.dw, pl, x.w) else {
                        continue;
                    };
                    let input = &x.data[(iy * x.w + ix) * c..][..c];
                    for (o, &v) in o.iter_mut().zip(input) {
                        *o = o.max(v);
                    }
                }
            }
        }
    }
    Ok(out)
}

fn add(a: &Tensor, b: &Tensor, act: Act) -> Result<Tensor> {
    ensure!(
        (a.h, a.w, a.c) == (b.h, b.w, b.c),
        "add operands differ in shape: {}×{}×{} and {}×{}×{}",
        a.h,
        a.w,
        a.c,
        b.h,
        b.w,
        b.c
    );
    let mut out = a.clone();
    for (o, &v) in out.data.iter_mut().zip(&b.data) {
        *o += v;
    }
    act.apply(&mut out.data);
    Ok(out)
}

fn prelu(x: &Tensor, alpha: &[f32]) -> Result<Tensor> {
    ensure!(
        alpha.len() == x.c,
        "PReLU slope count does not match channels"
    );
    let mut out = x.clone();
    for row in out.data.chunks_exact_mut(x.c) {
        for (v, &a) in row.iter_mut().zip(alpha) {
            if *v < 0. {
                *v *= a;
            }
        }
    }
    Ok(out)
}

fn pad(x: &Tensor, p: &[[usize; 2]; 3]) -> Tensor {
    let (h, w, c) = (
        x.h + p[0][0] + p[0][1],
        x.w + p[1][0] + p[1][1],
        x.c + p[2][0] + p[2][1],
    );
    let mut out = Tensor::zeros(h, w, c);
    for y in 0..x.h {
        for xx in 0..x.w {
            let src = &x.data[(y * x.w + xx) * x.c..][..x.c];
            let at = ((y + p[0][0]) * w + xx + p[1][0]) * c + p[2][0];
            out.data[at..at + x.c].copy_from_slice(src);
        }
    }
    out
}

fn upsample(x: &Tensor, f: usize) -> Tensor {
    let (h, w, c) = (x.h * f, x.w * f, x.c);
    let mut out = Tensor::zeros(h, w, c);
    for y in 0..h {
        for xx in 0..w {
            let src = &x.data[((y / f) * x.w + xx / f) * c..][..c];
            out.data[(y * w + xx) * c..][..c].copy_from_slice(src);
        }
    }
    out
}

fn reshape(x: &Tensor, shape: &[Option<usize>; 3]) -> Result<Tensor> {
    let known: usize = shape.iter().flatten().product();
    let unknown = shape.iter().filter(|d| d.is_none()).count();
    ensure!(unknown <= 1 && known > 0, "invalid reshape target");
    let total = x.data.len();
    ensure!(
        total.is_multiple_of(known),
        "reshape does not divide the tensor"
    );
    let fill = total / known;
    let dims: Vec<usize> = shape.iter().map(|d| d.unwrap_or(fill)).collect();
    ensure!(
        dims.iter().product::<usize>() == total,
        "reshape changes the element count"
    );
    Tensor::new(dims[0], dims[1], dims[2], x.data.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(k: usize, s: usize, padding: Padding) -> Window {
        Window {
            kh: k,
            kw: k,
            sh: s,
            sw: s,
            dh: 1,
            dw: 1,
            padding,
            ceil: false,
        }
    }

    #[test]
    fn dense_and_depthwise_convolutions_match_a_direct_sum() {
        // 3×3 input, 2 channels; one 2×2 dense filter to 1 channel, valid padding.
        let x = Tensor::new(3, 3, 2, (0..18).map(|v| v as f32).collect()).unwrap();
        let mut weights = vec![0.; 2 * 2 * 2];
        // [kh][kw][ic][oc]: tap (0,0) ic0 = 1, tap (1,1) ic1 = 2
        weights[0] = 1.;
        weights[(3 * 2) + 1] = 2.;
        let conv = Conv {
            window: window(2, 1, Padding::Explicit([0; 4])),
            in_c: 2,
            out_c: 1,
            weights,
            bias: vec![0.5],
            depthwise: false,
            act: Act::None,
        };
        let out = conv2d(&conv, &x).unwrap();
        assert_eq!((out.h, out.w, out.c), (2, 2, 1));
        // out(0,0) = x(0,0,0)*1 + x(1,1,1)*2 + 0.5 = 0 + 9*2 + 0.5
        assert_eq!(out.data[0], 18.5);
        let depthwise = Conv {
            window: window(3, 2, Padding::Same),
            in_c: 2,
            out_c: 2,
            weights: vec![1.; 9 * 2],
            bias: vec![0., 0.],
            depthwise: true,
            act: Act::Relu,
        };
        let out = conv2d(&depthwise, &x).unwrap();
        assert_eq!((out.h, out.w), (2, 2));
        // SAME 3×3 stride 2 on 3×3: total pad 2, top/left 1. Centre-of-(0,0)
        // window sums x(0..2, 0..2) per channel.
        let sum0: f32 = [0., 2., 6., 8.].iter().sum();
        assert_eq!(out.data[0], sum0);
    }

    #[test]
    fn pooling_padding_upsampling_and_reshape_keep_layout() {
        let x = Tensor::new(2, 2, 1, vec![1., 4., 3., 2.]).unwrap();
        let pooled = max_pool(&window(2, 2, Padding::Explicit([0; 4])), &x).unwrap();
        assert_eq!(pooled.data, vec![4.]);
        let up = upsample(&x, 2);
        assert_eq!(up.data[..4], [1., 1., 4., 4.]);
        let padded = pad(&x, &[[0, 0], [0, 0], [1, 1]]);
        assert_eq!(padded.c, 3);
        assert_eq!(padded.data[..3], [0., 1., 0.]);
        let flat = reshape(&x, &[Some(1), None, Some(2)]).unwrap();
        assert_eq!((flat.h, flat.w, flat.c), (1, 2, 2));
        assert_eq!(flat.data, x.data);
        let p = prelu(&Tensor::new(1, 1, 2, vec![-2., 3.]).unwrap(), &[0.5, 0.5]).unwrap();
        assert_eq!(p.data, vec![-1., 3.]);
    }
}
