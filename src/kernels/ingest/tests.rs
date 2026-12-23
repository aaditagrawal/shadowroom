use super::*;
use crate::{
    indexer::exif_into,
    ingest::{Scan, SourceFile, plan, plan_with_previous, timeline_from_times},
};
use rand::{Rng, SeedableRng, rngs::StdRng};
use std::{io::Cursor, path::Path};

fn random() -> StdRng {
    StdRng::seed_from_u64(7)
}

/// The photo, extras and error of reading `bytes`, comparable including NaN.
fn header(name: &str, bytes: &[u8], raw: bool) -> String {
    let mut photo = Photo::default();
    let extra = exif_into(Path::new(name), &mut Cursor::new(bytes), &mut photo, raw)
        .map_err(|error| format!("{error:#}"));
    format!("{photo:?} {extra:?}")
}

fn same_header(name: &str, bytes: &[u8], raw: bool) {
    let rust = in_rust(|| header(name, bytes, raw));
    assert_eq!(header(name, bytes, raw), rust, "{name} {bytes:02x?}");
}

struct Tiff {
    bytes: Vec<u8>,
    little: bool,
}
impl Tiff {
    fn new(little: bool) -> Self {
        let mut tiff = Self {
            bytes: if little { *b"II" } else { *b"MM" }.to_vec(),
            little,
        };
        tiff.short(42);
        tiff.long(8);
        tiff
    }
    fn short(&mut self, n: u16) {
        self.bytes.extend(if self.little {
            n.to_le_bytes()
        } else {
            n.to_be_bytes()
        });
    }
    fn long(&mut self, n: u32) {
        self.bytes.extend(if self.little {
            n.to_le_bytes()
        } else {
            n.to_be_bytes()
        });
    }
    fn set_long(&mut self, at: usize, n: u32) {
        let end = self.bytes.len();
        self.long(n);
        self.bytes.copy_within(end.., at);
        self.bytes.truncate(end);
    }
    /// A directory of `entries` at the end. Returns where each value and the next offset are.
    fn directory(&mut self, entries: &[(u16, u16, u32)]) -> Vec<usize> {
        self.short(entries.len() as u16);
        let mut places = Vec::new();
        for &(tag, kind, count) in entries {
            self.short(tag);
            self.short(kind);
            self.long(count);
            places.push(self.bytes.len());
            self.long(0);
        }
        places.push(self.bytes.len());
        self.long(0);
        places
    }
    fn value(&mut self, place: usize, value: &[u8]) {
        if value.len() <= 4 {
            self.bytes[place..place + value.len()].copy_from_slice(value);
        } else {
            let at = self.bytes.len() as u32;
            self.set_long(place, at);
            self.bytes.extend(value);
        }
    }
}

const DATES: [&str; 14] = [
    "2024:02:29 23:59:58",
    "2023:02:29 12:00:00",
    "1969:12:31 23:59:59",
    "0000:00:00 00:00:00",
    "0000:01:01 00:00:00",
    "2016:12:31 23:59:60",
    " 2024:1:2 3:4:5 ",
    "2024:01:02  03:04:05",
    "2024-01-02 03:04:05",
    "+2024:01:02 03:04:05",
    "    :  :     :  :  ",
    "2024:01:02 24:00:00",
    "2000:01:01 00:00:00\u{3000}",
    "9999:12:31 23:59:59",
];
const OFFSETS: [&str; 9] = [
    "+05:30", "-08:00", "+-5:30", "Z", "+24:00", "+05:60", "", " +01:00", "-00:+9",
];

/// Bytes of `count` values of `kind`, often ones a camera would write.
fn values(random: &mut StdRng, kind: u16, tag: u16) -> (u32, Vec<u8>) {
    if kind == 2 {
        let text: Vec<u8> = match tag {
            0x9003 => DATES[random.random_range(0..DATES.len())].into(),
            0x9011 => OFFSETS[random.random_range(0..OFFSETS.len())].into(),
            0x9291 => ["", "1", "07", "1234", "\u{a0}5", "x"][random.random_range(0..6)].into(),
            _ => match random.random_range(0..7) {
                0 => b"NIKON Z 9 ".to_vec(),
                1 => b"\0hidden".to_vec(),
                2 => b"\xe2\x80\x80\xc2\xa0Lens \xe9\xff\xc2\x85".to_vec(),
                3 => "Ünïcode 50mm\u{2003}\u{3000}".into(),
                4 => b" \t\r\n\x0b\x0c ".to_vec(),
                5 => (0..random.random_range(0..9))
                    .map(|_| random.random())
                    .collect(),
                _ => b"EF-S 18-55mm f/3.5\0second".to_vec(),
            },
        };
        let mut text = text;
        text.extend(vec![0; random.random_range(0..3)]);
        return (text.len() as u32, text);
    }
    let unit = [0, 1, 1, 2, 4, 8, 1, 1, 2, 4, 8, 4, 8, 4][kind as usize % 14];
    let count = [1, 1, 1, 1, 0, 2, 9][random.random_range(0..7)];
    let bytes = (0..count * unit)
        .map(|i| {
            // Small numbers in either byte order.
            if random.random_bool(0.5) || i % 2 == 0 {
                random.random()
            } else {
                0
            }
        })
        .collect();
    (count as u32, bytes)
}

fn random_tiff(random: &mut StdRng) -> Vec<u8> {
    const TIFF: [u16; 8] = [0x10f, 0x110, 0x100, 0x101, 0x112, 0x9003, 254, 262];
    const EXIF: [u16; 13] = [
        0xa002, 0xa003, 0x8827, 0x829a, 0x829d, 0x920a, 0x9003, 0x9291, 0x9011, 0xa434, 0xa431,
        0x100, 0x927c,
    ];
    let usual = |tag: u16| match tag {
        0x10f | 0x110 | 0x9003 | 0x9291 | 0x9011 | 0xa434 | 0xa431 => 2,
        0x829a | 0x829d | 0x920a => 5,
        0x112 | 0x8827 | 262 => 3,
        _ => 4,
    };
    let mut tiff = Tiff::new(random.random());
    let odd = random.random_bool(0.3);
    let mut link = 4;
    for image in 0..[1, 1, 2, 3, 9][random.random_range(0..5)] {
        let pointers: &[(u16, &[u16])] = &[(0x8769, &EXIF), (0x8825, &EXIF), (330, &TIFF)];
        let mut entries = Vec::new();
        let count = random.random_range(0..12);
        for _ in 0..count {
            entries.push(TIFF[random.random_range(0..TIFF.len())]);
        }
        let children: Vec<_> = pointers
            .iter()
            .filter(|_| random.random_bool(0.7))
            .copied()
            .collect();
        for (tag, _) in &children {
            entries.insert(random.random_range(0..=entries.len()), *tag);
        }
        let write = |tiff: &mut Tiff, random: &mut StdRng, tags: &[u16], link: usize| {
            let start = tiff.bytes.len() as u32;
            tiff.set_long(link, start);
            let picked: Vec<_> = tags
                .iter()
                .map(|&tag| {
                    let pointer = matches!(tag, 0x8769 | 0x8825 | 330);
                    let kind = if pointer {
                        4
                    } else if odd && random.random_bool(0.1) {
                        random.random_range(0..15)
                    } else {
                        usual(tag)
                    };
                    let (count, bytes) = if pointer {
                        (1, vec![0; 4])
                    } else {
                        values(random, kind, tag)
                    };
                    (tag, kind, count, bytes)
                })
                .collect();
            let places =
                tiff.directory(&picked.iter().map(|p| (p.0, p.1, p.2)).collect::<Vec<_>>());
            for (pick, &place) in picked.iter().zip(&places) {
                tiff.value(place, &pick.3);
            }
            places
        };
        let places = write(&mut tiff, random, &entries, link);
        for (tag, tags) in children {
            let place = places[entries.iter().position(|&t| t == tag).unwrap()];
            let mut entries: Vec<_> = (0..random.random_range(0..16))
                .map(|_| tags[random.random_range(0..tags.len())])
                .collect();
            if random.random_bool(0.1) {
                entries.push(0x8769);
            }
            write(&mut tiff, random, &entries, place);
        }
        link = *places.last().unwrap();
        if image > 0 && random.random_bool(0.1) {
            tiff.set_long(link, 8);
            break;
        }
    }
    tiff.bytes
}

fn jpeg(tiff: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xe1];
    bytes.extend((tiff.len() as u16 + 8).to_be_bytes());
    bytes.extend(b"Exif\0\0");
    bytes.extend(tiff);
    bytes.extend([0xff, 0xda, 0, 2, 1, 2, 3, 0xff, 0xd9]);
    bytes
}

#[test]
fn exif_fields_match_the_exif_crate_for_sound_and_damaged_data() {
    if !available() {
        return;
    }
    let mut random = random();
    let mut read = 0;
    for round in 0..40_000 {
        let mut tiff = random_tiff(&mut random);
        match round % 4 {
            0 => tiff.truncate(random.random_range(0..=tiff.len())),
            1 => {
                for _ in 0..random.random_range(1..4) {
                    let at = random.random_range(0..tiff.len());
                    tiff[at] = random.random();
                }
            }
            _ => {}
        }
        same_header("a.NEF", &tiff, true);
        same_header("a.jpg", &jpeg(&tiff), false);
        read += usize::from(apply_exif(&mut Photo::default(), &tiff, true, true).is_some());
    }
    assert!(read > 20_000, "only {read} read without the crate");
}

#[test]
fn exposure_text_matches_rust_floats() {
    if !available() {
        return;
    }
    let mut random = random();
    let check = |top: u32, bottom: u32| {
        let mut tiff = Tiff::new(true);
        let place = tiff.directory(&[(0x8769, 4, 1)])[0];
        tiff.value(place, &26u32.to_le_bytes());
        let place = tiff.directory(&[(0x829a, 5, 1)])[0];
        tiff.value(place, &[top.to_le_bytes(), bottom.to_le_bytes()].concat());
        let mut photo = Photo::default();
        assert!(apply_exif(&mut photo, &tiff.bytes, false, false).is_some());
        let ratio = |a: u32, b: u32| f64::from(a) / f64::from(b);
        let expected = if top >= bottom {
            format!("{} s", ratio(top, bottom))
        } else if top != 0 {
            format!("1/{} s", ratio(bottom, top))
        } else {
            format!("0/{bottom} s")
        };
        assert_eq!(photo.shutter, expected);
        same_header("a.dng", &tiff.bytes, true);
    };
    for top in 0..40 {
        for bottom in 0..40 {
            check(top, bottom);
        }
    }
    for (top, bottom) in [
        (10, 13),
        (1, 8000),
        (u32::MAX, 1),
        (1, u32::MAX),
        (u32::MAX, 7),
    ] {
        check(top, bottom);
    }
    for _ in 0..200_000 {
        let shift = random.random_range(0..32);
        check(
            random.random::<u32>() >> shift,
            random.random::<u32>() >> random.random_range(0..32),
        );
    }
}

#[test]
fn jpeg_structure_matches_rust() {
    if !available() {
        return;
    }
    let mut random = random();
    let tiff = random_tiff(&mut random);
    for _ in 0..20_000 {
        let mut bytes = vec![0xff, 0xd8];
        for _ in 0..random.random_range(0..6) {
            match random.random_range(0..12) {
                0 => bytes.extend(&jpeg(&tiff)[2..]),
                1 => bytes.extend(&jpeg(b"broken")[2..]),
                2 => bytes.extend([0xff, 0xe1, 0, 10, 0xff, 0xd9, 0xff, 0xe1, 0, 0, 0, 0]),
                3 => bytes.extend([0xff, 0, 0xff, 0xff, 0xff]),
                4 => bytes.extend([0xff, random.random_range(0xd0..=0xd9)]),
                5 => bytes.extend([0xff, 0xe0, 0, random.random_range(0..9)]),
                6 => bytes.extend([0xff, 0xda, 0, 2, 0xff, 0]),
                7 => bytes.extend((0..random.random_range(0..70)).map(|_| random.random::<u8>())),
                8 => {
                    let length: u16 = random.random_range(2..9000);
                    bytes.extend([0xff, 0xe2]);
                    bytes.extend(length.to_be_bytes());
                    bytes.resize(bytes.len() + length as usize - 2, 0xff);
                }
                9 => bytes.extend([0xff, 0xff, 0xff, random.random_range(0..3)]),
                10 => bytes.resize(bytes.len() + random.random_range(0..9000), 7),
                _ => bytes.extend(b"\xff\xe1\0\x0aExif\0\0ab"),
            }
        }
        if random.random_bool(0.3) {
            bytes.truncate(random.random_range(2..=bytes.len()));
        }
        same_header("a.jpg", &bytes, false);
        same_header("a.orf", &bytes, true);
    }
}

#[test]
fn tiff_prefix_reads_the_same_bytes_as_rust() {
    if !available() {
        return;
    }
    let mut random = random();
    let exif = |bytes: &[u8]| {
        crate::indexer::read_exif_from(Path::new("a.nef"), &mut Cursor::new(bytes))
            .unwrap()
            .map(|exif| exif.buf().to_vec())
    };
    for _ in 0..6000 {
        // Move the directories apart, so that their values lie on different pages.
        let mut tiff = random_tiff(&mut random);
        let little = tiff[0] == b'I';
        // `resize` would add the filling one byte at a time without optimization.
        let mut filled = vec![1; random.random_range(tiff.len()..400_000)];
        filled[..tiff.len()].copy_from_slice(&tiff);
        tiff = filled;
        for _ in 0..random.random_range(0..4) {
            let at = random.random_range(1..60) * 2;
            let to: u32 = random.random_range(0..300_000);
            let to = if little {
                to.to_le_bytes()
            } else {
                to.to_be_bytes()
            };
            if at + 4 <= tiff.len() {
                tiff[at..at + 4].copy_from_slice(&to);
            }
        }
        assert_eq!(exif(&tiff), in_rust(|| exif(&tiff)));
        same_header("a.nef", &tiff, true);
    }
}

fn source(path: impl Into<std::path::PathBuf>) -> SourceFile {
    SourceFile {
        path: path.into(),
        size: 7,
        mtime_ns: 0,
    }
}

/// A scan whose names collide often, in every way the plan distinguishes.
fn random_scan(rng: &mut StdRng, count: usize) -> Scan {
    use std::os::unix::ffi::OsStrExt;
    let stems: [&[u8]; 24] = [
        b"A",
        b"a",
        b"A-1",
        b"a-2",
        b"A_1",
        b"IMG_0001",
        b"img_0001",
        b"a.raw",
        b"con",
        b"LPT1",
        b"..x",
        b"-",
        b"a b",
        "\u{e4}".as_bytes(),
        "\u{c4}".as_bytes(),
        "\u{4e2d}\u{3000}x".as_bytes(),
        b"\xff\xfe",
        b"a\xc3",
        b".hidden",
        "K\u{212a}".as_bytes(),
        "\u{1e9e}".as_bytes(),
        b"_-.",
        b"a.alternate-1",
        b"a:b*c",
    ];
    let ends = [
        "",
        ".JPG",
        ".jpg",
        ".ARW",
        ".arw",
        ".raw.xmp",
        ".xmp",
        ".XMP",
        ".",
        ".j-1",
        ".\u{c9}xt",
    ];
    let name = |rng: &mut StdRng, stem: &[u8]| {
        let mut name = stem.to_vec();
        name.extend(ends[rng.random_range(0..ends.len())].as_bytes());
        std::path::Path::new("/card/DCIM").join(std::ffi::OsStr::from_bytes(&name))
    };
    let mut time = rng.random_range(-100_000_000_000i64..2_000_000_000_000);
    let groups = (0..count)
        .map(|id| {
            let stem = stems[rng.random_range(0..stems.len())];
            let main = if rng.random_bool(0.1) {
                stem.repeat(rng.random_range(1..90))
            } else {
                stem.to_vec()
            };
            time += [0, 0, 300, 1500, 90_000_000, -40_000_000][rng.random_range(0..6)];
            let text = |rng: &mut StdRng| {
                ["", "NIKON Z 9", "X/\u{c9} :1", "con", " \u{a0}"][rng.random_range(0..5)]
                    .to_string()
            };
            IngestGroup {
                id,
                primary: source(name(rng, &main)),
                companion: rng.random_bool(0.4).then(|| source(name(rng, &main))),
                sidecars: (0..rng.random_range(0..4))
                    .filter(|n| n % 2 == 0)
                    .map(|_| source(name(rng, &main)))
                    .collect(),
                kind: if rng.random_bool(0.2) {
                    "video"
                } else {
                    "photo"
                }
                .into(),
                capture_ms: time,
                capture_kind: String::new(),
                photo: Photo {
                    camera: text(rng),
                    lens: text(rng),
                    iso: rng.random_bool(0.5).then(|| rng.random_range(0..5000)),
                    captured_offset: rng.random_bool(0.5).then(|| "+05:30".into()),
                    ..Default::default()
                },
                make: text(rng),
                serial: text(rng),
                volume: String::new(),
                relative_path: Default::default(),
                content_hash: None,
                seen: None,
                selected: rng.random_bool(0.9),
                warning: None,
            }
        })
        .collect();
    Scan {
        groups,
        ..Default::default()
    }
}

fn random_options(rng: &mut StdRng) -> IngestOptions {
    let folders = [
        "",
        "{date}{_job}",
        "{YYYY}/{YYYY}-{MM}-{DD}{_job}",
        "{YY}{MMM}/{camera}/{make}",
        "x//{lens}/ {ext} /y",
        "./a",
        "{job}/{import:YYYYMMDD}",
        "{import:YYYYYY}",
        "{import:D M/YY}",
        "{serial}{iso}",
        "\u{c4}{hh}",
        "{date",
        "a}b",
        "/x",
        "..",
        "{seq_day:2}/{letter}",
        "{import:}",
        "{unknown}",
        "{original_ext}{seq_stored}",
    ];
    let files = [
        "{original}",
        "{original}",
        "{original}",
        "{date}_{time}_{seq_day:3}",
        "{letter}",
        "{hh}{mm}{ss}{subsec}{letter}",
        "a",
        "{seq_session:4}{original}",
        "{seq_stored:18}",
        "{seq_day:19}",
        "{seq_day:}",
        "{seq_other}",
        "a/b",
        "{ext}",
        "{job}",
        "{iso}",
        "{original}-{seq_session}",
        "{lens}{original}",
        "\u{3a3}{original}",
        "{import:YYYY}{original}",
        ".",
        "",
    ];
    IngestOptions {
        library_root: "/library".into(),
        backup_roots: Vec::new(),
        folder_template: folders[rng.random_range(0..folders.len())].into(),
        file_template: files[rng.random_range(0..files.len())].into(),
        job_code: ["", "  ", "Wedding", "a/b \u{e9}", "nul"][rng.random_range(0..5)].into(),
        day_start_hour: [0, 4, 23][rng.random_range(0..3)],
        group_by_shoot_day: rng.random_bool(0.5),
        restart_day_sequence: rng.random_bool(0.2),
        collision: "suffix".into(),
        include_videos: rng.random_bool(0.8),
        video_folder: ["", "Videos/\u{c9}", "/clips"][rng.random_range(0..3)].into(),
        selection: "all".into(),
        min_rating: 1,
        selected_ids: None,
        imported_at_ms: rng.random_range(0..2_000_000_000_000),
    }
}

#[test]
fn plans_match_rust_for_colliding_names_and_every_template() {
    if !available() {
        return;
    }
    let mut rng = StdRng::seed_from_u64(31);
    let show = |plan: anyhow::Result<crate::ingest::IngestPlan>| match plan {
        Ok(plan) => format!("{plan:?}"),
        Err(error) => format!("{error:#}"),
    };
    let mut named = 0;
    for round in 0..3000 {
        let count = if round % 100 == 0 {
            400
        } else {
            rng.random_range(0..40)
        };
        let scan = random_scan(&mut rng, count);
        let mut sequences = SequenceState::default();
        if rng.random_bool(0.5) {
            sequences.stored = rng.random_range(0..100_000);
            for group in scan.groups.iter().step_by(5) {
                sequences
                    .days
                    .insert(naming::day_key(group, 0), rng.random_range(0..2000));
            }
        }
        let mut previous = None;
        // Each edit starts from the plan before it, like the import window.
        let mut options = random_options(&mut rng);
        for _ in 0..4 {
            let expected = in_rust(|| plan(&scan, options.clone(), sequences.clone()));
            let route = options.video_route().unwrap();
            let chosen = scan.groups.iter().filter(|group| {
                (options.include_videos || group.kind != "video")
                    && options
                        .selected_ids
                        .as_ref()
                        .map_or(group.selected, |ids| ids.contains(&group.id))
            });
            let mut counters = sequences.clone();
            if options.restart_day_sequence {
                counters.days.clear();
            }
            let names = plan_names(chosen, &options, &route, &counters);
            let expected = expected.map(|plan| (plan.groups.is_empty(), plan));
            named += usize::from(names.is_some());
            let refused = ["\u{3a3}", "YYYYYY"].iter().any(|text| {
                options.file_template.contains(text) || options.folder_template.contains(text)
            });
            // A bad template only matters once there is a group to name.
            if !matches!(expected, Ok((true, _))) {
                assert_eq!(names.is_some(), expected.is_ok() && !refused, "{options:?}");
            }
            let expected = show(expected.map(|(_, plan)| plan));
            let result =
                plan_with_previous(&scan, options.clone(), sequences.clone(), previous.take());
            assert_eq!(show(result), expected, "{options:?}");
            previous = plan_with_previous(&scan, options.clone(), sequences.clone(), None).ok();
            match rng.random_range(0..4) {
                0 => options.job_code.push('x'),
                1 => options.file_template = random_options(&mut rng).file_template,
                2 => options = random_options(&mut rng),
                _ => {
                    options.selected_ids =
                        Some((0..count).filter(|_| rng.random_bool(0.8)).collect())
                }
            }
        }
    }
    assert!(named > 3000, "{named} plans");
}

#[test]
fn sessions_match_rust_across_days_gaps_and_order() {
    if !available() {
        return;
    }
    let mut rng = StdRng::seed_from_u64(37);
    let far = chrono::NaiveDate::from_ymd_opt(12_000, 1, 1)
        .unwrap()
        .and_hms_opt(1, 2, 3)
        .unwrap();
    for round in 0..4000 {
        let mut time = rng.random_range(-200_000_000_000i64..2_000_000_000_000);
        let count = if round % 50 == 0 {
            5000
        } else {
            rng.random_range(0..60)
        };
        let mut captures: Vec<_> = (0..count)
            .map(|id| {
                time += [
                    0,
                    1,
                    59_999,
                    60_000,
                    60_001,
                    3_600_000,
                    5_000_000,
                    -60_001,
                    -90_000_000,
                    86_400_000,
                ][rng.random_range(0..10)];
                (
                    id * 3 % 101,
                    chrono::DateTime::from_timestamp_millis(time)
                        .unwrap()
                        .naive_utc(),
                )
            })
            .collect();
        if round % 97 == 1 && !captures.is_empty() {
            captures[0].1 += chrono::Duration::nanoseconds(1);
        } else if round % 97 == 2 && !captures.is_empty() {
            captures[0].1 = far;
        }
        let (gap, hour) = (
            [0, 1, 60, 1440, u32::MAX][round % 5],
            [0, 1, 4, 23, 24][round % 7 % 5],
        );
        let sessions = || timeline_from_times(captures.iter().copied(), gap, hour);
        assert_eq!(
            format!("{:?}", sessions()),
            format!("{:?}", in_rust(sessions)),
            "{captures:?} {gap} {hour}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn mount_tables_match_rust_with_escapes_and_broken_lines() {
    use crate::{indexer::block_mounts, ingest::mount_points};
    if !available() {
        return;
    }
    let mut rng = StdRng::seed_from_u64(41);
    let words = [
        "36",
        "35",
        "8:17",
        "0:52",
        "/",
        "/run/media/me/My\\040Card",
        "/dev/sdb1",
        "/dev/",
        "/dev",
        "tmpfs",
        "rw,nosuid",
        "shared:3",
        "-",
        "- -",
        "exfat",
        "\\",
        "\\134",
        "\\134040",
        "\\04",
        "\\0401",
        "a\\011b\\012",
        "\\303\\251",
        "\\303",
        "\u{e9}",
        "\u{a0}",
        "\u{3000}",
        "\u{2028}x",
        "\r",
        "",
        "/dev/mapper/luks-\\040",
    ];
    let line =
        "36 35 8:17 / /run/media/me/NIKON\\040Z rw,nosuid shared:7 master:1 - exfat /dev/sdb1 rw\n";
    assert_eq!(
        block_mounts(line),
        [["36", "8:17", "/dev/sdb1", "/run/media/me/NIKON Z"]]
    );
    for round in 0..20_000 {
        let mut table = String::new();
        for _ in 0..rng.random_range(0..6) {
            if rng.random_bool(0.3) {
                table.push_str(line);
            }
            for _ in 0..rng.random_range(0..14) {
                table.push_str(words[rng.random_range(0..words.len())]);
                table.push_str([" ", " ", " ", "  ", "\t", ""][rng.random_range(0..6)]);
            }
            table.push_str(["\n", "\r\n", "\n\n", ""][rng.random_range(0..4)]);
        }
        if round == 0 {
            table = line.repeat(5000) + &"a b\n".repeat(5000);
        }
        assert_eq!(
            block_mounts(&table),
            in_rust(|| block_mounts(&table)),
            "{table:?}"
        );
        assert_eq!(
            mount_points(&table),
            in_rust(|| mount_points(&table)),
            "{table:?}"
        );
    }
}

#[test]
fn folder_order_and_pairs_match_rust() {
    if !available() {
        return;
    }
    let mut rng = StdRng::seed_from_u64(47);
    let stems = [
        "DSC_0001",
        "dsc_0001",
        "DSC_0002",
        "DSC_00021",
        "a.b",
        "a",
        "A",
        "\u{c9}t\u{e9}",
        "\u{e9}T\u{c9}",
        "\u{1e9e}",
        "\u{df}",
        ".x",
        "\u{3a3}",
        "\u{130}",
        "K",
        "\u{212a}",
    ];
    let ends = [
        ".NEF", ".nef", ".JPG", ".jpeg", ".HEIC", ".hif", ".PNG", "", ".ARW",
    ];
    for round in 0..6000 {
        let count = if round % 200 == 0 {
            3000
        } else {
            rng.random_range(0..30)
        };
        let mut names = std::collections::BTreeSet::new();
        for _ in 0..count {
            let mut name = if count > 30 {
                format!("DSC_{:04}", rng.random_range(0..2000))
            } else {
                stems[rng.random_range(0..stems.len())].to_owned()
            };
            name.push_str(ends[rng.random_range(0..ends.len())]);
            names.insert(name);
        }
        let mut files: Vec<_> = names
            .into_iter()
            .map(|name| Path::new("/card/100").join(name))
            .collect();
        for i in (1..files.len()).rev() {
            files.swap(i, rng.random_range(0..=i));
        }
        let files: Vec<_> = files
            .iter()
            .map(|path| {
                let kind = match crate::indexer::still_format(path) {
                    Some("RAW") => Pairing::Raw,
                    Some("JPEG") => Pairing::Jpeg,
                    Some("HEIF") => Pairing::Heif,
                    _ => Pairing::Other,
                };
                (path.as_path(), kind)
            })
            .collect();
        let folder = || crate::indexer::folder_order(&files);
        assert_eq!(folder(), in_rust(folder));
    }
}
