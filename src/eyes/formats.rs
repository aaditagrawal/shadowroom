//! Minimal, bounds-checked readers for the two bundled model files: an ONNX
//! protobuf (YuNet) and a TFLite flatbuffer (MediaPipe face landmarks). They
//! lower each graph into [`net`](super::net) operators and reject anything
//! outside that small operator set rather than guessing.
use super::net::{Act, Conv, Kind, Net, Op, Padding, Window};
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::collections::HashMap;

// ---------------------------------------------------------------- protobuf

enum Wire<'a> {
    Varint(u64),
    Fixed64,
    Bytes(&'a [u8]),
    Fixed32(u32),
}

struct Fields<'a> {
    buf: &'a [u8],
    pos: usize,
}
impl<'a> Fields<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn varint(&mut self) -> Result<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *self
                .buf
                .get(self.pos)
                .context("truncated protobuf varint")?;
            self.pos += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        bail!("overlong protobuf varint")
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len());
        let end = end.context("truncated protobuf field")?;
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }
}
impl<'a> Iterator for Fields<'a> {
    type Item = Result<(u64, Wire<'a>)>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.buf.len() {
            return None;
        }
        let mut field = || -> Result<(u64, Wire<'a>)> {
            let key = self.varint()?;
            let wire = match key & 7 {
                0 => Wire::Varint(self.varint()?),
                1 => {
                    self.take(8)?;
                    Wire::Fixed64
                }
                2 => {
                    let n = usize::try_from(self.varint()?)?;
                    Wire::Bytes(self.take(n)?)
                }
                5 => Wire::Fixed32(u32::from_le_bytes(self.take(4)?.try_into()?)),
                other => bail!("unsupported protobuf wire type {other}"),
            };
            Ok((key >> 3, wire))
        };
        let result = field();
        if result.is_err() {
            self.pos = self.buf.len();
        }
        Some(result)
    }
}

fn text(bytes: &[u8]) -> Result<String> {
    Ok(std::str::from_utf8(bytes)?.to_owned())
}

/// Repeated int64 values, packed or not.
fn push_ints(wire: Wire, out: &mut Vec<i64>) -> Result<()> {
    match wire {
        Wire::Varint(v) => out.push(v as i64),
        Wire::Bytes(b) => {
            let mut f = Fields::new(b);
            while f.pos < b.len() {
                out.push(f.varint()? as i64);
            }
        }
        _ => bail!("unexpected wire type for an integer list"),
    }
    Ok(())
}

fn push_floats(wire: Wire, out: &mut Vec<f32>) -> Result<()> {
    match wire {
        Wire::Fixed32(v) => out.push(f32::from_bits(v)),
        Wire::Bytes(b) => {
            ensure!(
                b.len() % 4 == 0,
                "packed float list is not a multiple of four bytes"
            );
            out.extend(b.as_chunks::<4>().0.iter().map(|&c| f32::from_le_bytes(c)));
        }
        _ => bail!("unexpected wire type for a float list"),
    }
    Ok(())
}

#[derive(Default)]
struct OnnxTensor {
    dims: Vec<i64>,
    floats: Vec<f32>,
    ints: Vec<i64>,
}
fn onnx_tensor(buf: &[u8]) -> Result<(String, OnnxTensor)> {
    let mut name = String::new();
    let mut t = OnnxTensor::default();
    let mut data_type = 0;
    let mut raw: &[u8] = &[];
    for field in Fields::new(buf) {
        match field? {
            (1, w) => push_ints(w, &mut t.dims)?,
            (2, Wire::Varint(v)) => data_type = v,
            (4, w) => push_floats(w, &mut t.floats)?,
            (7, w) => push_ints(w, &mut t.ints)?,
            (8, Wire::Bytes(b)) => name = text(b)?,
            (9, Wire::Bytes(b)) => raw = b,
            _ => {}
        }
    }
    match data_type {
        1 if t.floats.is_empty() => push_floats(Wire::Bytes(raw), &mut t.floats)?,
        7 if t.ints.is_empty() => {
            ensure!(
                raw.len().is_multiple_of(8),
                "int64 tensor data is misaligned"
            );
            t.ints.extend(
                raw.as_chunks::<8>()
                    .0
                    .iter()
                    .map(|&c| i64::from_le_bytes(c)),
            );
        }
        1 | 7 => {}
        other => bail!("unsupported ONNX tensor type {other} for {name}"),
    }
    Ok((name, t))
}

#[derive(Default)]
struct Attr {
    i: i64,
    f: f32,
    s: String,
    ints: Vec<i64>,
}
struct OnnxNode {
    op: String,
    inputs: Vec<String>,
    outputs: Vec<String>,
    attrs: HashMap<String, Attr>,
}
impl OnnxNode {
    fn ints(&self, name: &str) -> Option<&[i64]> {
        self.attrs.get(name).map(|a| a.ints.as_slice())
    }
    fn int(&self, name: &str, default: i64) -> i64 {
        self.attrs.get(name).map_or(default, |a| a.i)
    }
}
fn onnx_node(buf: &[u8]) -> Result<OnnxNode> {
    let mut node = OnnxNode {
        op: String::new(),
        inputs: Vec::new(),
        outputs: Vec::new(),
        attrs: HashMap::new(),
    };
    for field in Fields::new(buf) {
        match field? {
            (1, Wire::Bytes(b)) => node.inputs.push(text(b)?),
            (2, Wire::Bytes(b)) => node.outputs.push(text(b)?),
            (4, Wire::Bytes(b)) => node.op = text(b)?,
            (5, Wire::Bytes(b)) => {
                let mut name = String::new();
                let mut attr = Attr::default();
                for field in Fields::new(b) {
                    match field? {
                        (1, Wire::Bytes(b)) => name = text(b)?,
                        (2, Wire::Fixed32(v)) => attr.f = f32::from_bits(v),
                        (3, Wire::Varint(v)) => attr.i = v as i64,
                        (4, Wire::Bytes(b)) => attr.s = text(b)?,
                        (8, w) => push_ints(w, &mut attr.ints)?,
                        _ => {}
                    }
                }
                node.attrs.insert(name, attr);
            }
            _ => {}
        }
    }
    Ok(node)
}

fn usize_of(v: i64) -> Result<usize> {
    usize::try_from(v).map_err(|_| anyhow!("negative ONNX dimension or attribute {v}"))
}

/// Value naming shared by both loaders.
#[derive(Default)]
struct Names(HashMap<String, usize>);
impl Names {
    fn id(&mut self, name: &str) -> usize {
        let next = self.0.len();
        *self.0.entry(name.to_owned()).or_insert(next)
    }
}

/// Loads an NCHW ONNX graph as an HWC [`Net`].
///
/// A `Transpose` to NHWC becomes a no-op (the data is already HWC) and only
/// then may a `Reshape` flatten it; that is exactly how YuNet's heads end.
pub(crate) fn load_onnx(bytes: &[u8]) -> Result<Net> {
    let mut graph: Option<&[u8]> = None;
    for field in Fields::new(bytes) {
        if let (7, Wire::Bytes(b)) = field? {
            graph = Some(b);
        }
    }
    let graph = graph.context("ONNX model has no graph")?;
    let mut nodes = Vec::new();
    let mut constants = HashMap::new();
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    for field in Fields::new(graph) {
        match field? {
            (1, Wire::Bytes(b)) => nodes.push(onnx_node(b)?),
            (5, Wire::Bytes(b)) => {
                let (name, t) = onnx_tensor(b)?;
                constants.insert(name, t);
            }
            (11 | 12, _) => {}
            _ => {}
        }
    }
    // Graph inputs/outputs are ValueInfoProtos: only their names matter.
    for field in Fields::new(graph) {
        let (number, wire) = field?;
        if let (11 | 12, Wire::Bytes(b)) = (number, wire) {
            for field in Fields::new(b) {
                if let (1, Wire::Bytes(n)) = field? {
                    let name = text(n)?;
                    if number == 11 {
                        if !constants.contains_key(&name) {
                            inputs.push(name);
                        }
                    } else {
                        outputs.push(name);
                    }
                }
            }
        }
    }
    ensure!(inputs.len() == 1, "expected one ONNX image input");
    let mut names = Names::default();
    let input = names.id(&inputs[0]);
    // Values produced by an NHWC transpose: only these may be reshaped.
    let mut flat = std::collections::HashSet::new();
    let mut ops = Vec::new();
    let constant = |name: &str| {
        constants
            .get(name)
            .with_context(|| format!("ONNX constant {name} is missing"))
    };
    for node in &nodes {
        let first = node.inputs.first().context("ONNX node without input")?;
        let output = node.outputs.first().context("ONNX node without output")?;
        ensure!(
            node.inputs.len() > 1 || !matches!(node.op.as_str(), "Add" | "Conv" | "Reshape"),
            "ONNX {} needs a second input",
            node.op
        );
        let x = names.id(first);
        let kind = match node.op.as_str() {
            "Conv" => {
                let w = constant(&node.inputs[1])?;
                ensure!(w.dims.len() == 4, "ONNX convolution weights must be 4-D");
                let [oc, icg, kh, kw] = [0, 1, 2, 3].map(|i| usize_of(w.dims[i]));
                let (oc, icg, kh, kw) = (oc?, icg?, kh?, kw?);
                let groups = usize_of(node.int("group", 1))?;
                let in_c = icg * groups;
                let depthwise = groups > 1;
                ensure!(
                    !depthwise || (groups == oc && icg == 1),
                    "only dense and depthwise ONNX convolutions are supported"
                );
                let bias = match node.inputs.get(2) {
                    Some(b) if !b.is_empty() => constant(b)?.floats.clone(),
                    _ => vec![0.; oc],
                };
                ensure!(
                    bias.len() == oc && w.floats.len() == oc * icg * kh * kw,
                    "ONNX convolution size mismatch"
                );
                let mut weights = vec![0.; w.floats.len()];
                for o in 0..oc {
                    for i in 0..icg {
                        for y in 0..kh {
                            for x in 0..kw {
                                let v = w.floats[((o * icg + i) * kh + y) * kw + x];
                                let at = if depthwise {
                                    (y * kw + x) * oc + o
                                } else {
                                    ((y * kw + x) * in_c + i) * oc + o
                                };
                                weights[at] = v;
                            }
                        }
                    }
                }
                Kind::Conv(Conv {
                    window: onnx_window(node, kh, kw)?,
                    in_c,
                    out_c: oc,
                    weights,
                    bias,
                    depthwise,
                    act: Act::None,
                })
            }
            "MaxPool" => {
                let k = node
                    .ints("kernel_shape")
                    .context("MaxPool without kernel")?;
                ensure!(k.len() == 2, "MaxPool must be 2-D");
                let mut window = onnx_window(node, usize_of(k[0])?, usize_of(k[1])?)?;
                window.ceil = node.int("ceil_mode", 0) != 0;
                Kind::MaxPool(window)
            }
            "Relu" => Kind::Relu,
            "Sigmoid" => Kind::Sigmoid,
            "Add" => Kind::Add(Act::None),
            "Resize" | "Upsample" => {
                let mode = node.attrs.get("mode").map_or("nearest", |a| a.s.as_str());
                ensure!(mode == "nearest", "only nearest ONNX resize is supported");
                let scales = node
                    .inputs
                    .iter()
                    .skip(1)
                    .filter(|n| !n.is_empty())
                    .filter_map(|n| constants.get(n))
                    .find(|t| t.floats.len() == 4)
                    .context("ONNX resize needs constant scales")?;
                let f = scales.floats[2];
                ensure!(
                    f == scales.floats[3]
                        && f >= 1.
                        && f.fract() == 0.
                        && scales.floats[..2] == [1., 1.],
                    "only integer spatial ONNX upsampling is supported"
                );
                Kind::Upsample(f as usize)
            }
            "Transpose" => {
                ensure!(
                    node.ints("perm") == Some(&[0, 2, 3, 1]),
                    "only NCHW→NHWC ONNX transposes are supported"
                );
                // The data is already HWC: alias the output to the input.
                flat.insert(output.clone());
                names.0.insert(output.clone(), x);
                continue;
            }
            "Reshape" => {
                ensure!(
                    flat.contains(first),
                    "ONNX reshape of an NCHW tensor is not supported"
                );
                let shape = &constant(&node.inputs[1])?.ints;
                ensure!(
                    shape.len() == 3 && shape[0] == 1,
                    "unsupported ONNX reshape target"
                );
                flat.insert(output.clone());
                let dim = |v: i64| (v > 0).then_some(v as usize);
                Kind::Reshape([Some(1), dim(shape[1]), dim(shape[2])])
            }
            other => bail!("unsupported ONNX operator {other}"),
        };
        let output = names.id(output);
        ops.push(Op {
            kind,
            inputs: if node.op == "Add" {
                vec![x, names.id(&node.inputs[1])]
            } else {
                vec![x]
            },
            output,
        });
    }
    let outputs = outputs
        .into_iter()
        .map(|name| {
            let id = *names
                .0
                .get(&name)
                .context("ONNX output is never produced")?;
            Ok((name, id))
        })
        .collect::<Result<Vec<_>>>()?;
    fuse_activations(&mut ops, &outputs);
    Ok(Net {
        values: names.0.values().max().map_or(0, |m| m + 1),
        ops,
        input,
        outputs,
    })
}

fn onnx_window(node: &OnnxNode, kh: usize, kw: usize) -> Result<Window> {
    if let Some(a) = node.attrs.get("auto_pad") {
        ensure!(
            a.s.is_empty() || a.s == "NOTSET",
            "ONNX auto_pad is not supported"
        );
    }
    let pick = |name: &str, default: [i64; 2]| -> Result<[usize; 2]> {
        let v = node
            .ints(name)
            .filter(|v| !v.is_empty())
            .unwrap_or(&default);
        ensure!(v.len() == 2, "ONNX {name} must be 2-D");
        Ok([usize_of(v[0])?, usize_of(v[1])?])
    };
    let [sh, sw] = pick("strides", [1, 1])?;
    let [dh, dw] = pick("dilations", [1, 1])?;
    let pads = node
        .ints("pads")
        .filter(|v| !v.is_empty())
        .unwrap_or(&[0, 0, 0, 0]);
    ensure!(pads.len() == 4, "ONNX pads must be 2-D");
    // ONNX: [top, left, bottom, right]
    let pads = [
        usize_of(pads[0])?,
        usize_of(pads[1])?,
        usize_of(pads[2])?,
        usize_of(pads[3])?,
    ];
    Ok(Window {
        kh,
        kw,
        sh,
        sw,
        dh,
        dw,
        padding: Padding::Explicit(pads),
        ceil: false,
    })
}

/// Folds a ReLU into the convolution or addition that is its only producer, unless something
/// else reads the value in between.
fn fuse_activations(ops: &mut Vec<Op>, outputs: &[(String, usize)]) {
    let mut uses: HashMap<usize, usize> = HashMap::new();
    for op in ops.iter() {
        for &i in &op.inputs {
            *uses.entry(i).or_default() += 1;
        }
    }
    for (_, i) in outputs {
        *uses.entry(*i).or_default() += 1;
    }
    let mut i = 1;
    while i < ops.len() {
        let fusable = matches!(ops[i].kind, Kind::Relu)
            && ops[i].inputs[0] == ops[i - 1].output
            && uses.get(&ops[i - 1].output) == Some(&1)
            && matches!(
                ops[i - 1].kind,
                Kind::Conv(Conv { act: Act::None, .. }) | Kind::Add(Act::None)
            );
        if fusable {
            let output = ops[i].output;
            match &mut ops[i - 1].kind {
                Kind::Conv(conv) => conv.act = Act::Relu,
                Kind::Add(act) => *act = Act::Relu,
                _ => unreachable!(),
            }
            ops[i - 1].output = output;
            ops.remove(i);
        } else {
            i += 1;
        }
    }
}

// --------------------------------------------------------------- flatbuffer

#[derive(Clone, Copy)]
struct Table<'a> {
    buf: &'a [u8],
    pos: usize,
}
fn read<const N: usize>(buf: &[u8], at: usize) -> Result<[u8; N]> {
    buf.get(at..at.checked_add(N).context("flatbuffer offset overflow")?)
        .and_then(|b| b.try_into().ok())
        .context("flatbuffer read out of bounds")
}
fn u32_at(buf: &[u8], at: usize) -> Result<usize> {
    Ok(u32::from_le_bytes(read(buf, at)?) as usize)
}
impl<'a> Table<'a> {
    fn root(buf: &'a [u8]) -> Result<Self> {
        Ok(Self {
            buf,
            pos: u32_at(buf, 0)?,
        })
    }
    fn field(&self, id: usize) -> Result<Option<usize>> {
        let soffset = i32::from_le_bytes(read(self.buf, self.pos)?);
        let vtable = usize::try_from(self.pos as i64 - i64::from(soffset))
            .context("flatbuffer vtable out of bounds")?;
        let vt_len = u16::from_le_bytes(read(self.buf, vtable)?) as usize;
        let slot = 4 + 2 * id;
        if slot + 2 > vt_len {
            return Ok(None);
        }
        let offset = u16::from_le_bytes(read(self.buf, vtable + slot)?) as usize;
        Ok((offset != 0).then_some(self.pos + offset))
    }
    fn scalar<const N: usize>(&self, id: usize) -> Result<Option<[u8; N]>> {
        self.field(id)?
            .map(|at| read::<N>(self.buf, at))
            .transpose()
    }
    fn u8(&self, id: usize, default: u8) -> Result<u8> {
        Ok(self.scalar::<1>(id)?.map_or(default, |b| b[0]))
    }
    fn i32(&self, id: usize, default: i32) -> Result<i32> {
        Ok(self.scalar::<4>(id)?.map_or(default, i32::from_le_bytes))
    }
    fn indirect(&self, at: usize) -> Result<usize> {
        Ok(at + u32_at(self.buf, at)?)
    }
    fn table(&self, id: usize) -> Result<Option<Table<'a>>> {
        self.field(id)?
            .map(|at| {
                Ok(Table {
                    buf: self.buf,
                    pos: self.indirect(at)?,
                })
            })
            .transpose()
    }
    /// (start, length) of a vector field.
    fn vector(&self, id: usize) -> Result<(usize, usize)> {
        let Some(at) = self.field(id)? else {
            return Ok((0, 0));
        };
        let v = self.indirect(at)?;
        Ok((v + 4, u32_at(self.buf, v)?))
    }
    fn tables(&self, id: usize) -> Result<Vec<Table<'a>>> {
        let (start, len) = self.vector(id)?;
        (0..len)
            .map(|i| {
                let at = start + 4 * i;
                Ok(Table {
                    buf: self.buf,
                    pos: self.indirect(at)?,
                })
            })
            .collect()
    }
    fn ints(&self, id: usize) -> Result<Vec<i32>> {
        let (start, len) = self.vector(id)?;
        (0..len)
            .map(|i| Ok(i32::from_le_bytes(read(self.buf, start + 4 * i)?)))
            .collect()
    }
    fn bytes(&self, id: usize) -> Result<&'a [u8]> {
        let (start, len) = self.vector(id)?;
        self.buf
            .get(start..start + len)
            .context("flatbuffer vector out of bounds")
    }
    fn string(&self, id: usize) -> Result<String> {
        Ok(String::from_utf8_lossy(self.bytes(id)?).into_owned())
    }
}

fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1. } else { 1. };
    let exp = i32::from((bits >> 10) & 0x1f);
    let frac = f32::from(bits & 0x3ff);
    sign * match exp {
        0 => frac * 2f32.powi(-24),
        31 if frac == 0. => f32::INFINITY,
        31 => f32::NAN,
        e => (1. + frac / 1024.) * 2f32.powi(e - 15),
    }
}

struct TfTensor {
    shape: Vec<usize>,
    name: String,
    data: Option<Vec<f32>>,
    ints: Option<Vec<i32>>,
}

fn tflite_act(code: u8) -> Result<Act> {
    Ok(match code {
        0 => Act::None,
        1 => Act::Relu,
        3 => Act::Relu6,
        other => bail!("unsupported TFLite fused activation {other}"),
    })
}

/// Loads a float or float16-weight TFLite graph (subgraph 0) as a [`Net`].
pub(crate) fn load_tflite(bytes: &[u8]) -> Result<Net> {
    let model = Table::root(bytes)?;
    let codes = model
        .tables(1)?
        .iter()
        .map(|c| Ok(c.i32(3, 0)?.max(i32::from(c.u8(0, 0)?))))
        .collect::<Result<Vec<_>>>()?;
    let buffers = model.tables(4)?;
    let graph = *model
        .tables(2)?
        .first()
        .context("TFLite model has no subgraph")?;
    let mut tensors = graph
        .tables(0)?
        .iter()
        .map(|t| {
            let shape = t.ints(0)?.into_iter().map(|d| d.max(0) as usize).collect();
            let kind = t.u8(1, 0)?;
            let buffer = t.i32(2, 0)? as usize;
            let raw = match buffers.get(buffer) {
                Some(b) if buffer != 0 => b.bytes(0)?,
                _ => &[],
            };
            let (data, ints) = match (kind, raw.is_empty()) {
                (_, true) => (None, None),
                (0, false) => (
                    Some(
                        raw.as_chunks::<4>()
                            .0
                            .iter()
                            .map(|&c| f32::from_le_bytes(c))
                            .collect(),
                    ),
                    None,
                ),
                (1, false) => (
                    Some(
                        raw.as_chunks::<2>()
                            .0
                            .iter()
                            .map(|&c| half(u16::from_le_bytes(c)))
                            .collect(),
                    ),
                    None,
                ),
                (2, false) => (
                    None,
                    Some(
                        raw.as_chunks::<4>()
                            .0
                            .iter()
                            .map(|&c| i32::from_le_bytes(c))
                            .collect(),
                    ),
                ),
                (other, false) => bail!("unsupported TFLite tensor type {other}"),
            };
            Ok(TfTensor {
                shape,
                name: t.string(3)?,
                data,
                ints,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let inputs = graph.ints(1)?;
    ensure!(inputs.len() == 1, "expected one TFLite image input");
    let input = inputs[0] as usize;
    let mut ops = Vec::new();
    let mut alias: HashMap<usize, usize> = HashMap::new();
    let resolve = |alias: &HashMap<usize, usize>, i: usize| *alias.get(&i).unwrap_or(&i);
    for op in graph.tables(3)? {
        let code = *codes
            .get(op.i32(0, 0)? as usize)
            .context("TFLite operator code out of range")?;
        let ins: Vec<usize> = op.ints(1)?.into_iter().map(|i| i as usize).collect();
        let outs: Vec<usize> = op.ints(2)?.into_iter().map(|i| i as usize).collect();
        let output = *outs.first().context("TFLite operator without output")?;
        let options = op.table(4)?;
        let opt = |id: usize, default: i32| -> Result<i32> {
            options.map_or(Ok(default), |o| o.i32(id, default))
        };
        let opt_u8 = |id: usize| -> Result<u8> { options.map_or(Ok(0), |o| o.u8(id, 0)) };
        let constant = |tensors: &[TfTensor], i: usize| -> Result<Vec<f32>> {
            tensors
                .get(i)
                .and_then(|t| t.data.clone())
                .with_context(|| format!("TFLite tensor {i} is not a constant"))
        };
        let tensor = |i: usize| tensors.get(i).context("TFLite tensor index out of range");
        let kind = match code {
            // DEQUANTIZE of float16 weights: fold into a float constant now.
            6 => {
                let data = constant(&tensors, ins[0])?;
                tensors[output].data = Some(data);
                continue;
            }
            3 | 4 => {
                let filter = tensor(ins[1])?;
                ensure!(filter.shape.len() == 4, "TFLite filter must be 4-D");
                let w = constant(&tensors, ins[1])?;
                let padding = if opt_u8(0)? == 0 {
                    Padding::Same
                } else {
                    Padding::Explicit([0; 4])
                };
                let (sw, sh) = (opt(1, 1)? as usize, opt(2, 1)? as usize);
                let depthwise = code == 4;
                let (act, dw, dh) = if depthwise {
                    ensure!(opt(3, 1)? == 1, "TFLite depth multiplier must be 1");
                    (
                        tflite_act(opt_u8(4)?)?,
                        opt(5, 1)? as usize,
                        opt(6, 1)? as usize,
                    )
                } else {
                    (
                        tflite_act(opt_u8(3)?)?,
                        opt(4, 1)? as usize,
                        opt(5, 1)? as usize,
                    )
                };
                let [a, kh, kw, b] = [
                    filter.shape[0],
                    filter.shape[1],
                    filter.shape[2],
                    filter.shape[3],
                ];
                let (in_c, out_c) = if depthwise { (b, b) } else { (b, a) };
                let bias = match ins.get(2) {
                    Some(&b) if b != usize::MAX && (b as i32) >= 0 => constant(&tensors, b)?,
                    _ => vec![0.; out_c],
                };
                ensure!(
                    bias.len() == out_c && w.len() == a * kh * kw * b,
                    "TFLite convolution size mismatch"
                );
                let weights = if depthwise {
                    w // [1][kh][kw][c] is already the depthwise layout
                } else {
                    // [oc][kh][kw][ic] → [kh][kw][ic][oc]
                    let mut out = vec![0.; w.len()];
                    for o in 0..out_c {
                        for t in 0..kh * kw {
                            for i in 0..in_c {
                                out[(t * in_c + i) * out_c + o] = w[(o * kh * kw + t) * in_c + i];
                            }
                        }
                    }
                    out
                };
                Kind::Conv(Conv {
                    window: Window {
                        kh,
                        kw,
                        sh,
                        sw,
                        dh,
                        dw,
                        padding,
                        ceil: false,
                    },
                    in_c,
                    out_c,
                    weights,
                    bias,
                    depthwise,
                    act,
                })
            }
            17 => {
                let padding = if opt_u8(0)? == 0 {
                    Padding::Same
                } else {
                    Padding::Explicit([0; 4])
                };
                ensure!(opt_u8(5)? == 0, "fused activation after TFLite pooling");
                Kind::MaxPool(Window {
                    sw: opt(1, 1)? as usize,
                    sh: opt(2, 1)? as usize,
                    kw: opt(3, 1)? as usize,
                    kh: opt(4, 1)? as usize,
                    dh: 1,
                    dw: 1,
                    padding,
                    ceil: false,
                })
            }
            0 => Kind::Add(tflite_act(opt_u8(0)?)?),
            54 => {
                let alpha = constant(&tensors, ins[1])?;
                Kind::PRelu(alpha)
            }
            19 => Kind::Relu,
            14 => Kind::Sigmoid,
            34 => {
                let p = tensor(ins[1])?
                    .ints
                    .clone()
                    .context("TFLite pad sizes must be constant")?;
                ensure!(
                    p.len() == 8 && p[0] == 0 && p[1] == 0,
                    "unsupported TFLite padding"
                );
                let p: Vec<usize> = p.into_iter().map(|v| v.max(0) as usize).collect();
                Kind::Pad([[p[2], p[3]], [p[4], p[5]], [p[6], p[7]]])
            }
            22 => {
                let shape = &tensor(output)?.shape;
                ensure!(
                    !shape.is_empty() && shape.len() <= 4,
                    "unsupported TFLite reshape"
                );
                let mut dims = [Some(1); 3];
                let tail = &shape[shape.len().saturating_sub(3)..];
                for (d, &s) in dims[3 - tail.len()..].iter_mut().zip(tail) {
                    *d = Some(s);
                }
                if shape.len() == 4 {
                    ensure!(shape[0] == 1, "TFLite batch must be 1");
                }
                Kind::Reshape(dims)
            }
            other => bail!(
                "unsupported TFLite operator {other} ({})",
                tensors[output].name
            ),
        };
        let inputs = match kind {
            Kind::Add(_) => vec![resolve(&alias, ins[0]), resolve(&alias, ins[1])],
            _ => vec![resolve(&alias, ins[0])],
        };
        if let (Kind::Reshape(_), Some(_)) = (&kind, tensors[ins[0]].data.as_ref()) {
            bail!("TFLite reshape of a constant is not supported");
        }
        alias.remove(&output);
        ops.push(Op {
            kind,
            inputs,
            output,
        });
    }
    let outputs = graph
        .ints(2)?
        .into_iter()
        .map(|i| {
            let i = i as usize;
            Ok((
                tensors
                    .get(i)
                    .context("TFLite output out of range")?
                    .name
                    .clone(),
                resolve(&alias, i),
            ))
        })
        .collect::<Result<_>>()?;
    Ok(Net {
        values: tensors.len(),
        ops,
        input,
        outputs,
    })
}

/// Input shape (h, w, c) of a TFLite model's image tensor.
pub(crate) fn tflite_input_shape(bytes: &[u8]) -> Result<[usize; 3]> {
    let model = Table::root(bytes)?;
    let graph = *model
        .tables(2)?
        .first()
        .context("TFLite model has no subgraph")?;
    let input = *graph
        .ints(1)?
        .first()
        .context("TFLite model has no input")? as usize;
    let tensor = *graph
        .tables(0)?
        .get(input)
        .context("TFLite input out of range")?;
    let shape = tensor.ints(0)?;
    ensure!(
        shape.len() == 4 && shape[0] == 1,
        "TFLite input must be NHWC"
    );
    Ok([shape[1] as usize, shape[2] as usize, shape[3] as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats_decode_normals_subnormals_and_signs() {
        assert_eq!(half(0x3c00), 1.);
        assert_eq!(half(0xc000), -2.);
        assert_eq!(half(0x0001), 2f32.powi(-24));
        assert_eq!(half(0x7bff), 65504.);
    }

    #[test]
    fn truncated_or_garbage_model_bytes_fail_without_panicking() {
        for bytes in [&b""[..], &[0xff; 3], &[8, 0, 0, 0, 0xff, 0xff, 0xff, 0x7f]] {
            assert!(load_tflite(bytes).is_err());
            assert!(load_onnx(bytes).is_err());
        }
    }
}
