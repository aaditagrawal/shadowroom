//! Display-only inspection aids: focus peaking and the clipping overlay.
//! Decisions and source pixels remain untouched; both paint a display copy.

/// Peaking ink. Red is the default: it stays visible on sky, water and
/// foliage, where cyan vanished.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PeakingColor {
    #[default]
    Red,
    Cyan,
    Yellow,
    White,
}

impl PeakingColor {
    pub const ALL: [Self; 4] = [Self::Red, Self::Cyan, Self::Yellow, Self::White];

    /// Settings value: "red", "cyan", "yellow" or "white".
    pub fn key(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Cyan => "cyan",
            Self::Yellow => "yellow",
            Self::White => "white",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Red => "Red",
            Self::Cyan => "Cyan",
            Self::Yellow => "Yellow",
            Self::White => "White",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|color| color.key() == key)
    }

    /// The painted pixel, as BGR.
    fn bgr(self) -> [u8; 3] {
        match self {
            Self::Red => [64, 64, 255],
            Self::Cyan => [255, 240, 64],
            Self::Yellow => [32, 230, 255],
            Self::White => [255, 255, 255],
        }
    }
}

/// How strong a local edge must be to count as in focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PeakingSensitivity {
    Low,
    #[default]
    Medium,
    High,
}

impl PeakingSensitivity {
    pub const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];

    /// Settings value: "low", "medium" or "high".
    pub fn key(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.key() == key)
    }

    /// Sobel response (on 8-bit luma) a pixel must reach. Higher sensitivity
    /// marks softer edges too.
    fn threshold(self) -> i16 {
        match self {
            Self::Low => 300,
            Self::Medium => 240,
            Self::High => 180,
        }
    }
}

/// Colour and sensitivity of the peaking overlay (Preferences → Culling).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PeakingStyle {
    pub color: PeakingColor,
    pub sensitivity: PeakingSensitivity,
}

impl PeakingStyle {
    /// The colour as a little-endian BGR word with a zero top byte.
    fn ink(self) -> u32 {
        let [b, g, r] = self.color.bgr();
        u32::from_le_bytes([b, g, r, 0])
    }
}

/// Highlight strong, local luminance edges in a BGRA display copy of RGBA
/// pixels, in the default style.
pub fn highlight(rgba: &[u8], bgra: &mut [u8], width: u32, height: u32) {
    highlight_with(rgba, bgra, width, height, PeakingStyle::default());
}

/// How one pixel clips, by the single rule the overlay and the histogram's
/// readout share. Saturated mid-tones routinely have one channel at 0 in
/// 8-bit sRGB (yellow-green grass, a fuchsia dress), so a shadow counts only
/// when every channel is near black; a highlight is a full white-out when
/// every channel is near white, and colour clipping when only one or two are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clip {
    None,
    /// Every channel at or below [`SHADOW_MAX`].
    Shadow,
    /// One or two channels at or above [`HIGHLIGHT_MIN`]: a blown colour.
    Channel,
    /// Every channel at or above [`HIGHLIGHT_MIN`]: detail is gone.
    Blown,
}

/// A channel at or below this is crushed (with the other two).
pub const SHADOW_MAX: u8 = 2;
/// A channel at or above this is clipped.
pub const HIGHLIGHT_MIN: u8 = 254;

/// The overlay's inks, as sRGB. The readout's swatches and the histogram's
/// end markers use the same colours. Highlights are magenta stripes, never
/// solid red: red is the default peaking ink and the reject colour.
pub const HIGHLIGHT_INK: [u8; 3] = [255, 51, 204];
/// Crushed shadows: solid blue.
pub const SHADOW_INK: [u8; 3] = [0, 72, 255];

/// Classifies one opaque RGB pixel.
pub fn classify(rgb: [u8; 3]) -> Clip {
    let high = rgb.iter().filter(|&&c| c >= HIGHLIGHT_MIN).count();
    if high == 3 {
        Clip::Blown
    } else if high > 0 {
        Clip::Channel
    } else if rgb.iter().all(|&c| c <= SHADOW_MAX) {
        Clip::Shadow
    } else {
        Clip::None
    }
}

/// Clipped samples of one preview, counted by [`classify`]. Pixels below half
/// opacity are skipped, as the overlay skips them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ClipCounts {
    pub samples: u64,
    pub shadows: u64,
    pub channel: u64,
    pub blown: u64,
}

impl ClipCounts {
    pub fn add(&mut self, rgba: [u8; 4]) {
        if rgba[3] < 128 {
            return;
        }
        self.samples += 1;
        match classify([rgba[0], rgba[1], rgba[2]]) {
            Clip::Shadow => self.shadows += 1,
            Clip::Channel => self.channel += 1,
            Clip::Blown => self.blown += 1,
            Clip::None => {}
        }
    }
    /// Counts every pixel of an RGBA buffer.
    pub fn of(rgba: &[u8]) -> Self {
        let mut counts = Self::default();
        let (pixels, _) = rgba.as_chunks::<4>();
        for pixel in pixels {
            counts.add(*pixel);
        }
        counts
    }
    fn share(&self, count: u64) -> f64 {
        if self.samples == 0 {
            0.
        } else {
            count as f64 / self.samples as f64
        }
    }
    pub fn shadow_share(&self) -> f64 {
        self.share(self.shadows)
    }
    /// Full white-out plus colour clipping: every pixel the overlay stripes.
    pub fn highlight_share(&self) -> f64 {
        self.share(self.blown + self.channel)
    }
    pub fn blown_share(&self) -> f64 {
        self.share(self.blown)
    }
    pub fn channel_share(&self) -> f64 {
        self.share(self.channel)
    }
}

/// Stripe period on screen: thin stripes (a quarter) stay 2 display px and
/// wide ones (a half) 4 px, so blown and colour-clipped highlights read apart
/// at Fit, not only at 100% (R5-review-06).
const STRIPE_DISPLAY: f32 = 8.;

/// Stripe period, in image pixels, for a copy shown at `display_scale`
/// display pixels per image pixel (Fit is usually well below 1).
pub fn stripe_period(display_scale: f32) -> u32 {
    let scale = if display_scale.is_finite() && display_scale > 0. {
        display_scale
    } else {
        1.
    };
    ((STRIPE_DISPLAY / scale).round() as u32).clamp(4, 512)
}

/// A usable stripe period, then the shadow and highlight inks as BGR words.
fn clipping_inks(period: u32) -> (u32, u32, u32) {
    let word = |[r, g, b]: [u8; 3]| u32::from_le_bytes([b, g, r, 0]);
    (period.max(4), word(SHADOW_INK), word(HIGHLIGHT_INK))
}

/// The BGRA copy of RGBA pixels the screen shows, with focus peaking and then
/// clipping stripes of the given period painted in when asked for. The same as
/// a plain copy passed to [`highlight_with`] and [`clipping`], without reading
/// the whole image again for each.
pub fn display_copy(
    rgba: &[u8],
    width: u32,
    height: u32,
    peaking: Option<PeakingStyle>,
    stripes: Option<u32>,
) -> Vec<u8> {
    let marks = peaking.map(|style| (style.ink(), style.sensitivity.threshold()));
    if let Some(bgra) =
        crate::kernels::pixels::display(rgba, (width, height), marks, stripes.map(clipping_inks))
    {
        return bgra;
    }
    // Swapping red and blue as packed words lets LLVM vectorize this
    // single pass. Green and alpha retain their original byte positions.
    let mut bgra = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&pixel| {
            let value = u32::from_le_bytes(pixel);
            ((value & 0xff00_ff00) | (value.rotate_left(16) & 0x00ff_00ff)).to_le_bytes()
        })
        .collect::<Vec<_>>()
        .into_flattened();
    if let Some(style) = peaking {
        highlight_with(rgba, &mut bgra, width, height, style);
    }
    if let Some(period) = stripes {
        clipping(rgba, &mut bgra, width, period);
    }
    bgra
}

/// The smaller BGRA copy of an RGBA preview that `desktop::display_bgra`
/// describes, when the kernels can make it.
pub fn shrunk_display_copy(rgba: &[u8], size: (u32, u32), target: (u32, u32)) -> Option<Vec<u8>> {
    crate::kernels::pixels::shrink_display(rgba, size, target)
}

/// Paint clipped pixels in a BGRA display copy of RGBA pixels, by [`classify`]:
/// crushed shadows solid blue; highlights as 45° magenta stripes, wide where
/// every channel is blown and thin where only one or two are, so the two read
/// apart and neither matches peaking or reject red. `period` comes from
/// [`stripe_period`] for the scale the copy is shown at. Transparent pixels
/// are left alone.
pub fn clipping(rgba: &[u8], bgra: &mut [u8], width: u32, period: u32) {
    assert_eq!(bgra.len(), rgba.len());
    let width = width.max(1) as usize;
    let (period, shadow, highlight) = clipping_inks(period);
    if crate::kernels::pixels::clipping(rgba, bgra, width as u32, period, shadow, highlight) {
        return;
    }
    let period = period as usize;
    let thin = (period / 4).max(1);
    let wide = period / 2;
    let [hr, hg, hb] = HIGHLIGHT_INK;
    let [sr, sg, sb] = SHADOW_INK;
    let (sources, _) = rgba.as_chunks::<4>();
    let (displays, _) = bgra.as_chunks_mut::<4>();
    for (i, (source, display)) in sources.iter().zip(displays.iter_mut()).enumerate() {
        if source[3] < 128 {
            continue;
        }
        let stripe = || (i % width + i / width) % period;
        match classify([source[0], source[1], source[2]]) {
            Clip::None => {}
            Clip::Shadow => display[..3].copy_from_slice(&[sb, sg, sr]),
            Clip::Blown if stripe() < wide => display[..3].copy_from_slice(&[hb, hg, hr]),
            Clip::Channel if stripe() < thin => display[..3].copy_from_slice(&[hb, hg, hr]),
            Clip::Blown | Clip::Channel => {}
        }
    }
}

// Three rows let each pixel contribute to all its neighbors after one luma
// conversion. Bound the working space even for extremely wide panoramas.
const PEAKING_STRIP: usize = 8192;

fn luma_row(pixels: &[[u8; 4]], row: &mut [i16]) {
    for (&[r, g, b, a], value) in pixels.iter().zip(row) {
        // The weights sum to 256, so even white fits in u16 before shifting.
        let luma = (54 * u16::from(r) + 183 * u16::from(g) + 19 * u16::from(b)) >> 8;
        *value = if a < 128 { -1 } else { luma as i16 };
    }
}

/// Highlight strong, local luminance edges in a BGRA display copy of RGBA pixels.
/// A Sobel response favors fine, abrupt detail over gradual tonal transitions.
/// Transparent neighborhoods never contribute an edge.
pub fn highlight_with(rgba: &[u8], bgra: &mut [u8], width: u32, height: u32, style: PeakingStyle) {
    let (w, h) = (width as usize, height as usize);
    assert_eq!(rgba.len(), w * h * 4);
    assert_eq!(bgra.len(), rgba.len());
    if w < 3 || h < 3 {
        return;
    }
    let ink = style.ink();
    let threshold = style.sensitivity.threshold();
    if crate::kernels::pixels::peaking(rgba, bgra, (width, height), ink, threshold) {
        return;
    }
    let (source, _) = rgba.as_chunks::<4>();
    let (display, _) = bgra.as_chunks_mut::<4>();
    let mut scratch = [[0_i16; PEAKING_STRIP + 2]; 3];
    for start in (0..w - 2).step_by(PEAKING_STRIP) {
        // Read one extra column on each side. Only the interiors are painted.
        let end = (start + PEAKING_STRIP + 2).min(w);
        let len = end - start;
        let mut band = scratch.each_mut().map(|row| &mut row[..len]);
        let mut rows = source.chunks_exact(w).map(|row| &row[start..end]);
        luma_row(rows.next().unwrap(), band[0]);
        luma_row(rows.next().unwrap(), band[1]);
        for (row, out) in rows.zip(display.chunks_exact_mut(w).skip(1)) {
            let [top, middle, bottom] = &mut band;
            luma_row(row, bottom);
            let out = &mut out[start..end];
            for x in 1..len - 1 {
                let [tl, tc, tr] = [top[x - 1], top[x], top[x + 1]];
                let [ml, mc, mr] = [middle[x - 1], middle[x], middle[x + 1]];
                let [bl, bc, br] = [bottom[x - 1], bottom[x], bottom[x + 1]];
                let dx = tr + 2 * mr + br - tl - 2 * ml - bl;
                let dy = bl + 2 * bc + br - tl - 2 * tc - tr;
                // Any -1 sets the sign bit, including a hidden center pixel.
                let opaque = (tl | tc | tr | ml | mc | mr | bl | bc | br) >= 0;
                let mark = opaque & (dx.abs().max(dy.abs()) >= threshold);
                // Selecting packed pixels lets LLVM vectorize the row while
                // preserving the display copy's alpha on every painted pixel.
                let pixel = u32::from_le_bytes(out[x]);
                out[x] = if mark {
                    (pixel & 0xff00_0000) | ink
                } else {
                    pixel
                }
                .to_le_bytes();
            }
            band.rotate_left(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaking_matches_scalar_sobel_across_strip_boundaries_for_every_style() {
        use rand::{RngCore, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(73);
        for w in [3, 17, PEAKING_STRIP + 3, 2 * PEAKING_STRIP + 21] {
            let h = 7;
            let mut src = vec![0; w * h * 4];
            rng.fill_bytes(&mut src);
            for (i, pixel) in src.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                pixel[3] = if i % 23 == 17 { 127 } else { 128 };
            }
            // Independent convolution, including the center's alpha.
            let mut scores = vec![0; w * h];
            for y in 1..h - 1 {
                for x in 1..w - 1 {
                    let (mut dx, mut dy) = (0_i32, 0_i32);
                    let mut opaque = true;
                    for j in 0..3 {
                        for i in 0..3 {
                            let p = &src[4 * ((y + j - 1) * w + x + i - 1)..];
                            opaque &= p[3] >= 128;
                            let v = (54 * p[0] as i32 + 183 * p[1] as i32 + 19 * p[2] as i32) / 256;
                            dx += v * [-1, 0, 1][i] * [1, 2, 1][j];
                            dy += v * [-1, 0, 1][j] * [1, 2, 1][i];
                        }
                    }
                    if opaque {
                        scores[y * w + x] = dx.abs().max(dy.abs());
                    }
                }
            }
            let mut plain = vec![0; src.len()];
            rng.fill_bytes(&mut plain);
            for color in PeakingColor::ALL {
                for sensitivity in PeakingSensitivity::ALL {
                    let style = PeakingStyle { color, sensitivity };
                    let mut out = plain.clone();
                    highlight_with(&src, &mut out, w as u32, h as u32, style);
                    for (i, &pixel) in out.as_chunks::<4>().0.iter().enumerate() {
                        let mut expected = plain.as_chunks::<4>().0[i];
                        if scores[i] >= i32::from(sensitivity.threshold()) {
                            expected[..3].copy_from_slice(&color.bgr());
                        }
                        assert_eq!(pixel, expected, "{style:?} at pixel {i}, width {w}");
                    }
                }
            }
        }
    }

    #[test]
    fn sharp_edges_peak_but_flat_and_gradual_detail_do_not() {
        for sharp in [false, true] {
            let mut source = Vec::new();
            for _ in 0..8 {
                for x in 0..32 {
                    let value = if sharp {
                        if x < 16 { 0 } else { 255 }
                    } else {
                        x * 4
                    };
                    source.extend_from_slice(&[value, value, value, 255]);
                }
            }
            let original = source.clone();
            let mut display = source.clone();
            highlight(&source, &mut display, 32, 8);
            assert_eq!(source, original);
            assert_eq!(display != source, sharp);
            assert!(display.chunks_exact(4).all(|p| p[3] == 255));
        }
    }

    #[test]
    fn transparent_hidden_detail_is_not_highlighted() {
        let mut source = vec![0; 8 * 8 * 4];
        for (i, pixel) in source.chunks_exact_mut(4).enumerate() {
            pixel[..3].fill(if i % 2 == 0 { 0 } else { 255 });
        }
        let mut display = source.clone();
        highlight(&source, &mut display, 8, 8);
        assert_eq!(display, source);
    }

    #[test]
    fn opacity_edges_do_not_create_false_focus_detail() {
        for transparent_alpha in [0, 100, 180] {
            let mut source = vec![255; 8 * 8 * 4];
            for row in source.chunks_exact_mut(8 * 4) {
                for pixel in row.chunks_exact_mut(4).take(4) {
                    pixel[3] = transparent_alpha;
                }
            }
            let mut display = source.clone();
            highlight(&source, &mut display, 8, 8);
            assert_eq!(
                display, source,
                "alpha-only boundary at {transparent_alpha}"
            );
        }
    }

    #[test]
    fn tiny_images_are_unchanged() {
        for (width, height) in [(0, 0), (1, 1), (2, 8), (8, 2)] {
            let source = vec![255; width as usize * height as usize * 4];
            let mut display = source.clone();
            highlight(&source, &mut display, width, height);
            assert_eq!(display, source);
        }
    }

    #[test]
    fn colour_and_sensitivity_change_the_overlay() {
        // A soft step (Sobel response 220): only High sensitivity marks it.
        let mut source = Vec::new();
        for _ in 0..8 {
            for x in 0..32u8 {
                let value = if x < 16 { 100 } else { 155 };
                source.extend_from_slice(&[value, value, value, 255]);
            }
        }
        let count = |sensitivity| {
            let mut display = source.clone();
            let style = PeakingStyle {
                color: PeakingColor::Red,
                sensitivity,
            };
            highlight_with(&source, &mut display, 32, 8, style);
            display
                .chunks_exact(4)
                .filter(|p| p[..3] == [64, 64, 255])
                .count()
        };
        assert_eq!(count(PeakingSensitivity::Low), 0);
        assert_eq!(count(PeakingSensitivity::Medium), 0);
        assert!(count(PeakingSensitivity::High) > 0);
        for color in PeakingColor::ALL {
            assert_eq!(PeakingColor::from_key(color.key()), Some(color));
        }
        for level in PeakingSensitivity::ALL {
            assert_eq!(PeakingSensitivity::from_key(level.key()), Some(level));
        }
        assert_eq!(PeakingStyle::default().color, PeakingColor::Red);
    }

    #[test]
    fn clipping_rule_ignores_saturated_mid_tones() {
        // Yellow-green grass, a fuchsia dress: one channel at 0 is a gamut
        // edge, not a crushed shadow.
        assert_eq!(classify([150, 200, 0]), Clip::None);
        assert_eq!(classify([230, 0, 140]), Clip::None);
        assert_eq!(classify([0, 0, 0]), Clip::Shadow);
        assert_eq!(classify([2, 1, 2]), Clip::Shadow);
        assert_eq!(classify([3, 0, 0]), Clip::None);
        assert_eq!(classify([255, 255, 255]), Clip::Blown);
        assert_eq!(classify([254, 255, 254]), Clip::Blown);
        assert_eq!(classify([255, 120, 40]), Clip::Channel);
        assert_eq!(classify([255, 255, 80]), Clip::Channel);
    }

    #[test]
    fn overlay_and_readout_agree_on_a_mixed_fixture() {
        // 24 x 24: rows of black, white, a red dress, grass and a mid grey.
        let (w, h) = (24u32, 24u32);
        let mut source = Vec::new();
        for y in 0..h {
            for _ in 0..w {
                let rgb = match y % 6 {
                    0 => [0, 0, 0],
                    1 => [255, 255, 255],
                    2 => [255, 60, 40],
                    3 => [150, 200, 0],
                    4 => [128, 128, 128],
                    _ => [1, 2, 0],
                };
                source.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        let mut display = source.clone();
        for pixel in display.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        let before = display.clone();
        clipping(&source, &mut display, w, stripe_period(1.));
        let counts = ClipCounts::of(&source);
        assert_eq!(counts.samples, u64::from(w * h));
        // Every pixel the overlay may paint is one the readout counts, by row.
        for (i, (pixel, plain)) in display
            .as_chunks::<4>()
            .0
            .iter()
            .zip(before.as_chunks::<4>().0)
            .enumerate()
        {
            let row = i / w as usize;
            let painted = pixel != plain;
            match row % 6 {
                0 | 5 => assert_eq!(&pixel[..3], &[255, 72, 0], "shadow rows are solid blue"),
                1 | 2 => {}
                _ => assert!(!painted, "grass and grey stay untouched (row {row})"),
            }
        }
        assert_eq!(counts.shadows, 2 * 4 * u64::from(w));
        assert_eq!(counts.blown, 4 * u64::from(w));
        assert_eq!(counts.channel, 4 * u64::from(w));
        // Blown rows carry wider stripes than colour-clipped ones.
        let stripes = |row: usize| {
            display[row * w as usize * 4..(row + 1) * w as usize * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[..3] == [204, 51, 255])
                .count()
        };
        assert!(stripes(1) > stripes(2) && stripes(2) > 0);
        // Highlights never paint the default peaking ink or a solid field.
        assert_ne!(HIGHLIGHT_INK, [255, 64, 64]);
        assert!(stripes(1) < w as usize);
    }

    #[test]
    fn stripes_keep_their_display_width_at_any_scale() {
        // Fit at a quarter, 100% and an 18% portrait Fit: thin >= 2 and wide
        // >= 4 display px, so the two highlight states stay apart.
        for scale in [0.25, 1., 0.18, 2.] {
            let period = stripe_period(scale) as f32;
            assert!((period / 4.).floor() * scale >= 1.5, "{scale}");
            assert!((period / 2.) * scale >= 3.5, "{scale}");
        }
        assert_eq!(stripe_period(f32::NAN), stripe_period(1.));
    }

    #[test]
    fn transparent_pixels_are_neither_painted_nor_counted() {
        let source = [255, 255, 255, 0, 0, 0, 0, 100];
        let mut display = source;
        clipping(&source, &mut display, 2, stripe_period(1.));
        assert_eq!(display, source);
        assert_eq!(ClipCounts::of(&source), ClipCounts::default());
    }
}
