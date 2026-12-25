//! Triangle resizing for previews. Sizes are (width, height), and callers have
//! already returned images whose size does not change.

/// Opaque byte pixels of one, three or four channels.
pub fn resize_triangle_u8(
    pixels: &[u8],
    source: (u32, u32),
    channels: usize,
    target: (u32, u32),
) -> Vec<u8> {
    match channels {
        1 => triangle_u8::<1>(pixels, source.0, source.1, target.0, target.1),
        3 => triangle_u8::<3>(pixels, source.0, source.1, target.0, target.1),
        4 => triangle_u8::<4>(pixels, source.0, source.1, target.0, target.1),
        _ => unreachable!("{channels} opaque channels"),
    }
}

macro_rules! resize_alpha {
    ($name:ident, $sample:ty) => {
        /// Pixels of two or four channels whose last one is straight alpha.
        pub fn $name(
            pixels: &[$sample],
            source: (u32, u32),
            channels: usize,
            target: (u32, u32),
        ) -> Vec<$sample> {
            match channels {
                2 => alpha::<_, 2>(pixels, source.0, source.1, target.0, target.1),
                4 => alpha::<_, 4>(pixels, source.0, source.1, target.0, target.1),
                _ => unreachable!("{channels} channels with alpha"),
            }
        }
    };
}
resize_alpha!(resize_alpha_u8, u8);
resize_alpha!(resize_alpha_u16, u16);
resize_alpha!(resize_alpha_f32, f32);

// Same separable Triangle weights, vertical-first accumulation, and final
// rounding as image::imageops::resize. Process contiguous rows so the compiler
// can vectorize the vertical pass; only one float row is live, rather than an
// entire width * output_height RGBA32F intermediate. Other pixel depths keep
// image's implementation and its established conversion behavior.
fn triangle_weights(source: u32, target: u32, position: u32) -> (usize, Vec<f32>) {
    let ratio = source as f32 / target as f32;
    let support = ratio.max(1.0);
    let center = (position as f32 + 0.5) * ratio;
    let first = ((center - support).floor() as i64).clamp(0, i64::from(source) - 1) as usize;
    let end =
        ((center + support).ceil() as i64).clamp(first as i64 + 1, i64::from(source)) as usize;
    let center = center - 0.5;
    let mut weights: Vec<f32> = (first..end)
        .map(|i| {
            let distance = ((i as f32 - center) / support).abs();
            if distance < 1.0 { 1.0 - distance } else { 0.0 }
        })
        .collect();
    let sum: f32 = weights.iter().sum();
    for weight in &mut weights {
        *weight /= sum;
    }
    (first, weights)
}

// The triangle's support can include a zero-weight pixel at either
// boundary. Opaque byte samples are finite, so these taps never contribute.
fn byte_triangle_weights(source: u32, target: u32, position: u32) -> (usize, Vec<f32>) {
    let (mut first, mut weights) = triangle_weights(source, target, position);
    if weights.first() == Some(&0.) {
        weights.remove(0);
        first += 1;
    }
    if weights.last() == Some(&0.) {
        weights.pop();
    }
    (first, weights)
}

/// Exact saturating round-to-nearest for a nonnegative channel. Multiplying
/// by two preserves every half-integer boundary. The cast truncates, then
/// an odd result rounds up, including an exact tie.
pub fn round_byte(value: f32) -> u8 {
    let doubled = ((value * 2.) as u16).min(2 * u16::from(u8::MAX));
    ((doubled + 1) >> 1) as u8
}

fn triangle_u8<const CHANNELS: usize>(
    pixels: &[u8],
    source_width: u32,
    source_height: u32,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let source_stride = source_width as usize * CHANNELS;
    let stride = width as usize * CHANNELS;
    let horizontal: Vec<_> = (0..width)
        .map(|x| byte_triangle_weights(source_width, width, x))
        .collect();
    let mut row = vec![0f32; source_stride];
    let mut output = vec![0u8; stride * height as usize];
    for (y, target) in output.chunks_exact_mut(stride).enumerate() {
        row.fill(0.0);
        let (first, weights) = byte_triangle_weights(source_height, height, y as u32);
        for (i, weight) in weights.into_iter().enumerate() {
            let start = (first + i) * source_stride;
            for (sum, value) in row.iter_mut().zip(&pixels[start..start + source_stride]) {
                *sum += f32::from(*value) * weight;
            }
        }
        for (pixel, (first, weights)) in target.chunks_exact_mut(CHANNELS).zip(&horizontal) {
            let mut sums = [0f32; CHANNELS];
            for (i, weight) in weights.iter().enumerate() {
                let start = (first + i) * CHANNELS;
                for channel in 0..CHANNELS {
                    sums[channel] += row[start + channel] * weight;
                }
            }
            for channel in 0..CHANNELS {
                pixel[channel] = round_byte(sums[channel]);
            }
        }
    }
    output
}

trait AlphaSample: Copy + PartialEq {
    const MAX: f32;
    fn float(self) -> f32;
    fn quantize(value: f32) -> Self;
}
impl AlphaSample for u8 {
    const MAX: f32 = 255.;
    fn float(self) -> f32 {
        f32::from(self)
    }
    fn quantize(value: f32) -> Self {
        value.clamp(0., 255.).round() as u8
    }
}
impl AlphaSample for u16 {
    const MAX: f32 = 65535.;
    fn float(self) -> f32 {
        f32::from(self)
    }
    fn quantize(value: f32) -> Self {
        value.clamp(0., 65535.).round() as u16
    }
}
impl AlphaSample for f32 {
    const MAX: f32 = 1.;
    fn float(self) -> f32 {
        self
    }
    fn quantize(value: f32) -> Self {
        value.clamp(0., 1.)
    }
}

// Filter associated color and coverage together (Porter/Duff), then return
// straight alpha. A row of float scratch preserves the existing memory bound;
// no full-resolution float/premultiplied image is allocated.
fn alpha<T: AlphaSample, const CHANNELS: usize>(
    pixels: &[T],
    source_width: u32,
    source_height: u32,
    width: u32,
    height: u32,
) -> Vec<T> {
    let stride = width as usize * CHANNELS;
    let source_stride = source_width as usize * CHANNELS;
    let horizontal: Vec<_> = (0..width)
        .map(|x| triangle_weights(source_width, width, x))
        .collect();
    let mut row = vec![0f32; source_stride];
    let mut output = vec![T::quantize(0.); stride * height as usize];
    for (y, target) in output.chunks_exact_mut(stride).enumerate() {
        row.fill(0.);
        let (first, weights) = triangle_weights(source_height, height, y as u32);
        for (i, weight) in weights.into_iter().enumerate() {
            let start = (first + i) * source_stride;
            for (sum, pixel) in row
                .chunks_exact_mut(CHANNELS)
                .zip(pixels[start..start + source_stride].chunks_exact(CHANNELS))
            {
                let alpha = pixel[CHANNELS - 1].float() / T::MAX;
                if alpha > 0. {
                    for c in 0..CHANNELS - 1 {
                        sum[c] += pixel[c].float() * alpha * weight;
                    }
                    sum[CHANNELS - 1] += pixel[CHANNELS - 1].float() * weight;
                }
            }
        }
        for (pixel, (first, weights)) in target.chunks_exact_mut(CHANNELS).zip(&horizontal) {
            let mut sums = [0f32; CHANNELS];
            for (i, weight) in weights.iter().enumerate() {
                for c in 0..CHANNELS {
                    sums[c] += row[(first + i) * CHANNELS + c] * weight;
                }
            }
            let alpha = sums[CHANNELS - 1];
            pixel[CHANNELS - 1] = T::quantize(alpha);
            if pixel[CHANNELS - 1] != T::quantize(0.) && alpha > 0. {
                for c in 0..CHANNELS - 1 {
                    pixel[c] = T::quantize(sums[c] * T::MAX / alpha);
                }
            }
        }
    }
    output
}
