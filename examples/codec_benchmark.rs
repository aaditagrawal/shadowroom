//! Timings for decoding TIFF, HEIF, JPEG XL and sensor RAW to display pixels.
//!
//! `codec_benchmark [ROUNDS] [NAME_FILTER] [FILE...]` prints one JSON object with the median
//! and 10th percentile of each case, the peak resident memory a decode added, and a hash of
//! the pixels, so two builds can be compared for speed, memory and identical output. TIFF
//! fixtures are synthetic; the other formats need files. Storage, resizing, previews and the
//! GPU are excluded. Run each side in its own process, e.g. with `SHADOWROOM_BLOOD=0`.
use anyhow::{Context, Result};
use image::DynamicImage;
use lcms2::{CIExyY, CIExyYTRIPLE, Profile, ToneCurve};
use serde_json::{Map, Value, json};
use shadowroom::{heif, jxl, raw_render, tiff_media};
use std::{io::Cursor, path::Path, time::Instant};
use tiff::{
    encoder::{Compression, DeflateLevel, TiffEncoder, TiffValue, colortype},
    tags::Tag,
};

const WIDTH: u32 = 6000;
const HEIGHT: u32 = 4000;

/// Smooth tone, fine texture and clipped ends, one 0..=1 value a channel.
fn sample(x: u32, y: u32, channel: u32) -> f32 {
    let noise = (x.wrapping_mul(0x9e37_79b1) ^ y.wrapping_mul(0x85eb_ca77)) >> 24;
    let base = (x + channel * 700) as f32 / WIDTH as f32 + y as f32 / HEIGHT as f32 * 0.2;
    (base * 0.9 + noise as f32 / 4096.0 - 0.02).clamp(0.0, 1.0)
}

fn samples<T>(channels: u32, value: impl Fn(f32) -> T) -> Vec<T> {
    let mut out = Vec::with_capacity((WIDTH * HEIGHT * channels) as usize);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            out.extend((0..channels).map(|c| value(sample(x, y, c))));
        }
    }
    out
}

fn tiff<C: colortype::ColorType>(
    data: &[C::Inner],
    compression: Compression,
    tags: &[(Tag, u16)],
    icc: Option<&[u8]>,
) -> Vec<u8>
where
    [C::Inner]: TiffValue,
{
    let mut file = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut file)
        .unwrap()
        .with_compression(compression);
    if !matches!(compression, Compression::Uncompressed) {
        encoder = encoder.with_predictor(tiff::tags::Predictor::Horizontal);
    }
    let mut image = encoder.new_image::<C>(WIDTH, HEIGHT).unwrap();
    image.rows_per_strip(64).unwrap();
    for (tag, value) in tags {
        image.encoder().write_tag(*tag, *value).unwrap();
    }
    if let Some(icc) = icc {
        image.encoder().write_tag(Tag::Unknown(34675), icc).unwrap();
    }
    image.write_data(data).unwrap();
    file.into_inner()
}

/// The primaries and gamma of Adobe RGB (1998), as photo editors embed them.
fn wide_profile() -> Vec<u8> {
    let point = |x, y| CIExyY { x, y, Y: 1.0 };
    let curve = ToneCurve::new(563.0 / 256.0);
    Profile::new_rgb(
        &point(0.3127, 0.3290),
        &CIExyYTRIPLE {
            Red: point(0.64, 0.33),
            Green: point(0.21, 0.71),
            Blue: point(0.15, 0.06),
        },
        &[&curve, &curve, &curve],
    )
    .unwrap()
    .icc()
    .unwrap()
}

fn cpu_ms() -> f64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a valid, writable timespec for the duration of the call.
    unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) };
    time.tv_sec as f64 * 1e3 + time.tv_nsec as f64 / 1e6
}

/// Resident and peak resident memory in MiB. Zero outside Linux.
fn memory() -> (f64, f64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name)?.trim().split(' ').next())
            .map_or(0.0, |kib| kib.parse::<f64>().unwrap_or(0.0) / 1024.0)
    };
    (field("VmRSS:"), field("VmHWM:"))
}

fn decode(bytes: &[u8], path: &Path) -> Result<DynamicImage> {
    Ok(if tiff_media::is_tiff(path) {
        tiff_media::decode(bytes, None, usize::MAX)?.image
    } else if heif::is_heif(path) {
        heif::decode(bytes, None, usize::MAX)?.image
    } else if jxl::is_jxl(path) {
        jxl::decode(bytes, u32::MAX, usize::MAX)?.image
    } else {
        raw_render::decode(bytes, usize::MAX)?.image
    })
}

fn measure(rounds: usize, bytes: &[u8], path: &Path) -> Result<Value> {
    let (mut wall, mut cpu) = (Vec::new(), Vec::new());
    let mut digest = String::new();
    let mut peak = 0f64;
    for _ in 0..rounds {
        // Resets the peak to the current size, where the kernel allows it.
        let _ = std::fs::write("/proc/self/clear_refs", "5");
        let before = memory().0;
        let (start, start_cpu) = (Instant::now(), cpu_ms());
        let image = decode(bytes, path)?;
        wall.push(start.elapsed().as_secs_f64() * 1e3);
        cpu.push(cpu_ms() - start_cpu);
        peak = peak.max(memory().1 - before);
        let hash = blake3::hash(image.as_bytes()).to_hex()[..16].to_owned();
        assert!(
            digest.is_empty() || digest == hash,
            "output changed between rounds"
        );
        digest = hash;
    }
    wall.sort_by(f64::total_cmp);
    cpu.sort_by(f64::total_cmp);
    let at = |values: &[f64], share: f64| values[((values.len() - 1) as f64 * share) as usize];
    Ok(json!({
        "p50_ms": at(&wall, 0.5), "p10_ms": at(&wall, 0.1), "cpu_p50_ms": at(&cpu, 0.5),
        "peak_mib": peak.round(), "digest": digest,
    }))
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let rounds = args.next().map_or(5, |n| n.parse().expect("ROUNDS"));
    let filter = args.next().unwrap_or_default();
    let mut cases = Map::new();
    let byte = |v: f32| (v * 255.0).round() as u8;
    let word = |v: f32| (v * 65535.0).round() as u16;
    let plain = Compression::Uncompressed;
    let icc = wide_profile();
    let turned = [(Tag::Orientation, 6)];
    // Built one at a time: all of them together would need gigabytes.
    let fixtures: [(&str, Box<dyn Fn() -> Vec<u8>>); 12] = [
        ("tiff_gray8", {
            Box::new(|| tiff::<colortype::Gray8>(&samples(1, byte), plain, &[], None))
        }),
        ("tiff_rgb8", {
            Box::new(|| tiff::<colortype::RGB8>(&samples(3, byte), plain, &[], None))
        }),
        ("tiff_rgb8_rotated", {
            Box::new(|| tiff::<colortype::RGB8>(&samples(3, byte), plain, &turned, None))
        }),
        ("tiff_rgb16", {
            Box::new(|| tiff::<colortype::RGB16>(&samples(3, word), plain, &[], None))
        }),
        ("tiff_rgb16_rotated", {
            Box::new(|| tiff::<colortype::RGB16>(&samples(3, word), plain, &turned, None))
        }),
        ("tiff_rgba16", {
            Box::new(|| tiff::<colortype::RGBA16>(&samples(4, word), plain, &[], None))
        }),
        ("tiff_rgba16_associated", {
            Box::new(|| {
                let tags = [(Tag::ExtraSamples, 1)];
                tiff::<colortype::RGBA16>(&samples(4, word), plain, &tags, None)
            })
        }),
        ("tiff_rgb32f", {
            Box::new(|| tiff::<colortype::RGB32Float>(&samples(3, |v| v), plain, &[], None))
        }),
        ("tiff_rgb8_icc", {
            Box::new(|| tiff::<colortype::RGB8>(&samples(3, byte), plain, &[], Some(&icc)))
        }),
        ("tiff_rgb16_icc", {
            Box::new(|| tiff::<colortype::RGB16>(&samples(3, word), plain, &[], Some(&icc)))
        }),
        ("tiff_rgb16_lzw", {
            Box::new(|| tiff::<colortype::RGB16>(&samples(3, word), Compression::Lzw, &[], None))
        }),
        ("tiff_rgb8_deflate", {
            Box::new(|| {
                let deflate = Compression::Deflate(DeflateLevel::Fast);
                tiff::<colortype::RGB8>(&samples(3, byte), deflate, &[], None)
            })
        }),
    ];
    for (name, fixture) in fixtures {
        if name.contains(&filter) {
            let value = measure(rounds, &fixture(), Path::new("fixture.tif"))?;
            cases.insert(name.into(), value);
        }
    }
    for file in args {
        let path = Path::new(&file);
        let bytes = std::fs::read(path).with_context(|| file.clone())?;
        let value = measure(rounds, &bytes, path).with_context(|| file.clone())?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        cases.insert(name.into_owned(), value);
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"rounds": rounds, "cases": cases}))?
    );
    Ok(())
}
