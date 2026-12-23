//! Paired timings for the pixel work behind previews and inspection overlays.
//!
//! `pixel_benchmark [ROUNDS] [JPEG...]` prints one JSON object with the median
//! and 10th/90th percentile of each case, plus a hash of every output, so two
//! builds can be compared for both speed and identical pixels. Fixtures are
//! synthetic and memory-resident unless JPEG paths are given. It excludes
//! storage, GPU upload and presentation.
use serde_json::{Map, Value, json};
use shadowroom::{
    media::{PreviewKind, decode_preview_from_bytes, difference_hash, histogram},
    peaking::{PeakingStyle, clipping, highlight_with, stripe_period},
};
use std::{hint::black_box, path::Path, time::Instant};

fn cpu_ms() -> f64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a valid, writable timespec for the duration of the call.
    unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) };
    time.tv_sec as f64 * 1e3 + time.tv_nsec as f64 / 1e6
}

fn measure(rounds: usize, mut run: impl FnMut() -> String) -> Value {
    let digest = run();
    let (mut wall, mut cpu) = (Vec::new(), Vec::new());
    for _ in 0..rounds {
        let (start, start_cpu) = (Instant::now(), cpu_ms());
        let round = run();
        wall.push(start.elapsed().as_secs_f64() * 1e3);
        cpu.push(cpu_ms() - start_cpu);
        assert_eq!(round, digest, "output changed between rounds");
    }
    wall.sort_by(f64::total_cmp);
    cpu.sort_by(f64::total_cmp);
    let at = |values: &[f64], share: f64| values[((values.len() - 1) as f64 * share) as usize];
    json!({
        "p50_ms": at(&wall, 0.5), "p10_ms": at(&wall, 0.1), "p90_ms": at(&wall, 0.9),
        "cpu_p50_ms": at(&cpu, 0.5), "digest": digest,
    })
}

fn main() {
    let mut args = std::env::args().skip(1);
    let rounds = args.next().map_or(15, |n| n.parse().expect("ROUNDS"));
    let files: Vec<String> = args.collect();
    let mut cases = Map::new();

    // 24 MP with smooth tone, fine texture and clipped ends.
    let (width, height) = (6000u32, 4000u32);
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    for (i, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % width, i as u32 / width);
        let noise = (x.wrapping_mul(0x9e37_79b1) ^ y.wrapping_mul(0x85eb_ca77)) >> 27;
        let base = (x * 255 / width) as i32 + noise as i32 - 16;
        let edge = if (x / 40 + y / 40) % 7 == 0 { 90 } else { 0 };
        *pixel = [
            (base + edge).clamp(0, 255) as u8,
            (base + (y * 60 / height) as i32).clamp(0, 255) as u8,
            (base - edge).clamp(0, 255) as u8,
            255,
        ];
    }
    let mut display = rgba.clone();
    cases.insert(
        "peaking_24mp".into(),
        measure(rounds, || {
            highlight_with(
                black_box(&rgba),
                &mut display,
                width,
                height,
                PeakingStyle::default(),
            );
            String::new()
        }),
    );
    let peaked = blake3::hash(&display).to_hex()[..16].to_owned();
    cases["peaking_24mp"]["digest"] = json!(peaked);
    display.copy_from_slice(&rgba);
    cases.insert(
        "clipping_24mp".into(),
        measure(rounds, || {
            clipping(
                black_box(&rgba),
                &mut display,
                width,
                stripe_period(black_box(0.4)),
            );
            String::new()
        }),
    );
    cases["clipping_24mp"]["digest"] = json!(blake3::hash(&display).to_hex()[..16].to_owned());

    let image = image::DynamicImage::ImageRgba8(
        image::RgbaImage::from_raw(width, height, rgba).expect("fixture dimensions"),
    );
    cases.insert(
        "dhash_24mp".into(),
        measure(rounds, || {
            format!("{:016x}", difference_hash(black_box(&image)))
        }),
    );
    cases.insert(
        "histogram_24mp".into(),
        measure(rounds, || {
            let h = serde_json::to_vec(&histogram(black_box(&image))).unwrap();
            blake3::hash(&h).to_hex()[..16].to_owned()
        }),
    );

    let mut jpegs = vec![("synthetic_24mp".to_owned(), {
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
            .encode_image(&image.to_rgb8())
            .unwrap();
        bytes
    })];
    for file in &files {
        let name = Path::new(file).file_stem().unwrap().to_string_lossy();
        jpegs.push((name.into_owned(), std::fs::read(file).expect("JPEG")));
    }
    drop(image);
    for (name, bytes) in &jpegs {
        for (kind, label) in [
            (PreviewKind::Thumbnail, "thumbnail"),
            (PreviewKind::Fit, "fit"),
            (PreviewKind::Full, "full"),
        ] {
            let mut last = None;
            let mut value = measure(rounds, || {
                last =
                    Some(decode_preview_from_bytes(bytes, Path::new("bench.jpg"), kind).unwrap());
                String::new()
            });
            let preview = last.unwrap();
            let mut hash = blake3::Hasher::new();
            hash.update(&preview.rgba);
            hash.update(&preview.dhash.to_le_bytes());
            hash.update(&serde_json::to_vec(&preview.histogram).unwrap());
            value["digest"] = json!(hash.finalize().to_hex()[..16].to_owned());
            cases.insert(format!("{name}_{label}"), value);
        }
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"rounds": rounds, "cases": cases})).unwrap()
    );
}
