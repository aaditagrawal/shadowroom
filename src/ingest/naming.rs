//! Pure template expansion. Dates are camera wall time, never the host timezone.
use super::{IngestGroup, IngestOptions, SequenceState};
use anyhow::{Result, bail, ensure};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Timelike, Utc};
use std::{
    cell::OnceCell,
    fmt::Write,
    path::{Component, Path, PathBuf},
};

pub const PRESETS: &[(&str, &str, &str)] = &[
    ("Original names", "", "{original}"),
    (
        "Date folders",
        "{YYYY}/{YYYY}-{MM}-{DD}{_job}",
        "{original}",
    ),
    ("Date+job", "{date}{_job}", "{original}"),
    (
        "Date_time_sequence",
        "{date}{_job}",
        "{date}_{time}_{seq_day:3}",
    ),
];

/// Template reference shown beside the naming fields: (group, token, meaning).
/// `every_reference_token_expands` keeps this list in step with `Context::token`.
pub const TOKENS: &[(&str, &str, &str)] = &[
    ("Date", "{YYYY}", "Year, 2026"),
    ("Date", "{YY}", "Two-digit year, 26"),
    ("Date", "{MM}", "Month, 01–12"),
    ("Date", "{MMM}", "Month name, Oct"),
    ("Date", "{DD}", "Day of month, 01–31"),
    (
        "Date",
        "{date}",
        "Capture date, or the shoot day in folders if selected",
    ),
    ("Time", "{hh}", "Hour, 00–23"),
    ("Time", "{mm}", "Minute"),
    ("Time", "{ss}", "Second"),
    ("Time", "{time}", "Capture time, 143005"),
    ("Time", "{subsec}", "Milliseconds, 042"),
    ("File", "{original}", "Original filename without extension"),
    (
        "File",
        "{ext}",
        "Lowercase extension; useful in folders (the filename extension is added automatically)",
    ),
    ("File", "{camera}", "Camera model"),
    ("File", "{make}", "Camera make"),
    ("File", "{serial}", "Camera serial number"),
    ("File", "{lens}", "Lens model"),
    ("File", "{iso}", "ISO"),
    ("Job", "{job}", "Job code"),
    (
        "Job",
        "{_job}",
        "Underscore + job code, or nothing when the job code is empty",
    ),
    (
        "Count",
        "{seq_day:3}",
        "Counter per capture day; the number sets zero padding (001)",
    ),
    (
        "Count",
        "{seq_session:4}",
        "Counter for this import run (0001)",
    ),
    (
        "Count",
        "{seq_stored:5}",
        "Counter across every import (00001)",
    ),
    (
        "Count",
        "{letter}",
        "a, b, … aa for photos captured in the same second",
    ),
    (
        "Count",
        "{import:YYYYMMDD}",
        "Import date (UTC); YYYY, YY, MM and DD are replaced",
    ),
];

pub fn wall_time(group: &IngestGroup) -> NaiveDateTime {
    let time =
        DateTime::from_timestamp_millis(group.capture_ms).unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
    let offset = group
        .photo
        .captured_offset
        .as_deref()
        .and_then(crate::model::parse_capture_offset)
        .map_or(0, |o| i64::from(o.local_minus_utc()));
    time.naive_utc() + Duration::seconds(offset)
}
pub fn day_key(group: &IngestGroup, hour: u8) -> String {
    shoot_date(wall_time(group), hour).to_string()
}
/// A capture before the boundary belongs to the preceding day.
/// Only the date changes. A 00:15 exposure still reads 00:15.
pub(super) fn shoot_date(time: NaiveDateTime, hour: u8) -> NaiveDate {
    let date = time.date();
    if time.hour() < u32::from(hour) {
        date.pred_opt().unwrap_or(date)
    } else {
        date
    }
}
pub fn letter(mut index: u64) -> String {
    let mut bytes = Vec::new();
    loop {
        bytes.push(b'a' + (index % 26) as u8);
        if index < 26 {
            break;
        }
        index = index / 26 - 1;
    }
    bytes.reverse();
    String::from_utf8(bytes).expect("ascii letters")
}
/// Conservative cross-platform component policy, UTF-8 boundary safe.
pub fn sanitize(text: &str) -> String {
    let mut result = String::with_capacity(text.len().min(180));
    let mut separator = false;
    for ch in text.chars() {
        if ch.is_control()
            || "<>:\"/\\|?*".contains(ch)
            || ch.is_whitespace()
            || ch == '_'
            || ch == '-'
        {
            if !separator && !result.is_empty() {
                result.push(if ch == '_' { '_' } else { '-' });
            }
            separator = true;
        } else {
            result.push(ch);
            separator = false;
        }
    }
    let trimmed = result.trim_matches(['-', '_', '.', ' ']);
    if trimmed.len() != result.len() {
        result = trimmed.to_owned();
    }
    if result.len() > 180 {
        result.truncate(result.floor_char_boundary(180));
        result.truncate(result.trim_end_matches(['-', '_', '.', ' ']).len());
    }
    let base = result.split('.').next().unwrap_or("");
    if matches!(base.len(), 3 | 4)
        && [
            "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
            "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        ]
        .iter()
        .any(|reserved| base.eq_ignore_ascii_case(reserved))
    {
        result.insert(0, '_');
    }
    result
}

pub struct Context<'a> {
    pub group: &'a IngestGroup,
    pub options: &'a IngestOptions,
    pub sequences: &'a SequenceState,
    pub session: u64,
    pub letter: u64,
}

impl IngestOptions {
    /// Only the ordered counters and same-second letters depend on other checks.
    pub(super) fn selection_affects_names(&self) -> bool {
        [&self.folder_template, &self.file_template]
            .into_iter()
            .any(|template| template.contains("{seq_") || template.contains("{letter}"))
    }

    /// The dispatcher rereads decisions and counters before checking this.
    /// The caller compares explicit checkboxes separately.
    /// Account for every option here so new settings require an explicit choice.
    pub(super) fn same_inputs_except_checks(
        &self,
        next: &Self,
        route: &crate::videos::VideoRoute,
    ) -> bool {
        let Self {
            // Roots, free space and existing-file collisions are checked
            // separately. A new library root can change the video route.
            library_root: _,
            backup_roots: _,
            collision: _,
            folder_template,
            file_template,
            job_code,
            day_start_hour,
            group_by_shoot_day,
            restart_day_sequence,
            include_videos,
            video_folder,
            selection,
            min_rating,
            selected_ids: _,
            imported_at_ms,
        } = self;
        // The parser below passes the exact text between braces to token().
        // Only these tokens read the job code or the time of import.
        let contains = |text: &str| folder_template.contains(text) || file_template.contains(text);
        folder_template == &next.folder_template
            && file_template == &next.file_template
            && (job_code == &next.job_code || (!contains("{job}") && !contains("{_job}")))
            && (*imported_at_ms == next.imported_at_ms || !contains("{import:"))
            && *day_start_hour == next.day_start_hour
            && *group_by_shoot_day == next.group_by_shoot_day
            && *restart_day_sequence == next.restart_day_sequence
            && *include_videos == next.include_videos
            && selection == &next.selection
            && *min_rating == next.min_rating
            && video_folder == &next.video_folder
            // Home expansion can change outside the settings snapshot.
            && !video_folder.trim().starts_with('~')
            && self.video_route().as_ref().ok() == Some(route)
    }
}

// A plan expands two templates for the same capture. Filenames retain the
// calendar date even when the photo belongs in the previous day's folder.
#[derive(Default)]
struct Capture {
    wall: OnceCell<NaiveDateTime>,
    day: OnceCell<String>,
}
impl Capture {
    fn time(&self, ctx: &Context<'_>) -> NaiveDateTime {
        *self.wall.get_or_init(|| wall_time(ctx.group))
    }
    fn date(&self, ctx: &Context<'_>, folder: bool) -> NaiveDate {
        if folder && ctx.options.group_by_shoot_day {
            self.shoot_date(ctx)
        } else {
            self.time(ctx).date()
        }
    }
    fn shoot_date(&self, ctx: &Context<'_>) -> NaiveDate {
        shoot_date(self.time(ctx), ctx.options.day_start_hour)
    }
    fn day(&self, ctx: &Context<'_>) -> &str {
        self.day.get_or_init(|| self.shoot_date(ctx).to_string())
    }
}

impl Context<'_> {
    fn token(&self, token: &str, folder: bool, capture: &Capture, out: &mut String) -> Result<()> {
        let date_format = match token {
            "YYYY" => Some("%Y"),
            "YY" => Some("%y"),
            "MM" => Some("%m"),
            "MMM" => Some("%b"),
            "DD" => Some("%d"),
            "date" if folder && self.options.group_by_shoot_day => {
                out.push_str(capture.day(self));
                return Ok(());
            }
            "date" => {
                write!(out, "{}", capture.time(self).date())?;
                return Ok(());
            }
            _ => None,
        };
        if let Some(format) = date_format {
            capture.date(self, folder).format(format).write_to(out)?;
            return Ok(());
        }
        let format = match token {
            "hh" => Some("%H"),
            "mm" => Some("%M"),
            "ss" => Some("%S"),
            "subsec" => Some("%3f"),
            "time" => Some("%H%M%S"),
            _ => None,
        };
        if let Some(format) = format {
            capture.time(self).format(format).write_to(out)?;
            return Ok(());
        }
        if let Some(format) = token.strip_prefix("import:") {
            ensure!(!format.is_empty(), "Import date format is empty");
            let converted = format
                .replace("YYYY", "%Y")
                .replace("YY", "%y")
                .replace("MM", "%m")
                .replace("DD", "%d");
            ensure!(
                !converted.contains(['{', '}']) && !format.contains('%'),
                "Invalid import date format"
            );
            let time = DateTime::from_timestamp_millis(self.options.imported_at_ms)
                .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
            time.format(&converted).write_to(out)?;
            return Ok(());
        }
        if token.starts_with("seq_") {
            let (name, width) = token
                .split_once(':')
                .map_or((token, None), |(name, width)| (name, Some(width)));
            let value = match name {
                "seq_session" => self.session,
                "seq_stored" => self.sequences.stored,
                "seq_day" => self
                    .sequences
                    .days
                    .get(capture.day(self))
                    .copied()
                    .unwrap_or(0),
                _ => bail!("Unknown naming token {{{token}}}"),
            } + 1;
            if let Some(width) = width {
                let width: usize = width.parse()?;
                ensure!((1..=18).contains(&width), "Sequence width must be 1–18");
                write!(out, "{value:0width$}")?;
            } else {
                write!(out, "{value}")?;
            }
            return Ok(());
        }
        let path = &self.group.primary.path;
        // Token values cannot inject a path separator into a folder template.
        let value = match token {
            "original" => sanitize(&path.file_stem().unwrap_or_default().to_string_lossy()),
            "original_ext" => sanitize(&path.extension().unwrap_or_default().to_string_lossy()),
            "ext" => sanitize(
                &path
                    .extension()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_ascii_lowercase(),
            ),
            "camera" => sanitize(&self.group.photo.camera),
            "make" => sanitize(&self.group.make),
            "serial" => sanitize(&self.group.serial),
            "lens" => sanitize(&self.group.photo.lens),
            "iso" => self
                .group
                .photo
                .iso
                .map_or(String::new(), |iso| iso.to_string()),
            "job" => sanitize(&self.options.job_code),
            "_job" => {
                if self.options.job_code.trim().is_empty() {
                    String::new()
                } else {
                    format!("_{}", sanitize(&self.options.job_code))
                }
            }
            "letter" => sanitize(&letter(self.letter)),
            _ => bail!("Unknown naming token {{{token}}}"),
        };
        out.push_str(&value);
        Ok(())
    }
    pub fn expand(&self, template: &str, folder: bool) -> Result<PathBuf> {
        self.expand_with(template, folder, &Capture::default())
    }
    pub(super) fn expand_names(&self) -> Result<(PathBuf, PathBuf, String)> {
        let mut capture = Capture::default();
        let folder = self.expand_with(&self.options.folder_template, true, &capture)?;
        let stem = self.expand_with(&self.options.file_template, false, &capture)?;
        let day = capture
            .day
            .take()
            .unwrap_or_else(|| capture.shoot_date(self).to_string());
        Ok((folder, stem, day))
    }
    fn expand_with(&self, template: &str, folder: bool, capture: &Capture) -> Result<PathBuf> {
        ensure!(template.len() <= 4096, "Template is too long");
        ensure!(
            !template.starts_with(['/', '\\']) && !template.contains('\\'),
            "Template must be relative; use / between folders"
        );
        let mut result = String::with_capacity(template.len());
        let mut remaining = template;
        while let Some(open) = remaining.find('{') {
            ensure!(!remaining[..open].contains('}'), "Unmatched naming brace");
            result.push_str(&remaining[..open]);
            let close = remaining[open + 1..]
                .find('}')
                .ok_or_else(|| anyhow::anyhow!("Unclosed naming token"))?
                + open
                + 1;
            self.token(&remaining[open + 1..close], folder, capture, &mut result)?;
            remaining = &remaining[close + 1..];
        }
        ensure!(!remaining.contains(['{', '}']), "Unmatched naming brace");
        result.push_str(remaining);
        ensure!(
            folder || !result.contains('/'),
            "Filename template cannot contain folders"
        );
        let mut path = PathBuf::new();
        for part in result.split('/') {
            ensure!(
                part != "." && part != "..",
                "Template cannot traverse directories"
            );
            let part = sanitize(part);
            if !part.is_empty() {
                path.push(part);
            }
        }
        ensure!(
            folder || !path.as_os_str().is_empty(),
            "Filename template expands to an empty name"
        );
        ensure!(
            path.components().all(|c| matches!(c, Component::Normal(_))),
            "Invalid destination name"
        );
        Ok(path)
    }
}

/// Suffix is shared by every media/sidecar member, including extension-style XMP.
pub fn member_suffix(source: &Path, group: &IngestGroup) -> String {
    let filename = source.file_name().unwrap_or_default().to_string_lossy();
    let stem = group
        .primary
        .path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    filename
        .get(stem.len()..)
        .filter(|suffix| suffix.starts_with('.'))
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                ".{}",
                source.extension().unwrap_or_default().to_string_lossy()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::{Scan, SourceFile, plan};
    #[test]
    fn portable_component_policy_and_excel_style_letters() {
        assert_eq!(sanitize("  a::b / c__d.. "), "a-b-c_d");
        assert_eq!(sanitize("nul.txt"), "_nul.txt");
        let prefix = "é".repeat(89);
        assert_eq!(sanitize(&format!("{prefix}界")), prefix);
        assert_eq!(sanitize(&format!("{prefix}--.x")), prefix);
        assert_eq!(letter(26), "aa");
        assert_eq!(letter(18277), "zzz");
    }

    fn group(primary: &str, companion: Option<&str>, sidecars: &[&str]) -> IngestGroup {
        let file = |name: &str| SourceFile {
            path: name.into(),
            size: 7,
            mtime_ns: 0,
        };
        IngestGroup {
            id: 0,
            primary: file(primary),
            companion: companion.map(file),
            sidecars: sidecars.iter().map(|name| file(name)).collect(),
            kind: "photo".into(),
            capture_ms: 0,
            capture_kind: String::new(),
            photo: Default::default(),
            make: String::new(),
            serial: String::new(),
            volume: String::new(),
            relative_path: primary.into(),
            content_hash: None,
            seen: None,
            selected: true,
            warning: None,
        }
    }

    fn options() -> IngestOptions {
        IngestOptions {
            library_root: std::env::temp_dir().join("library"),
            folder_template: String::new(),
            file_template: "{original}".into(),
            ..Default::default()
        }
    }

    #[test]
    fn shared_suffix_uses_the_first_gap_for_each_member_set() {
        let pair = || {
            group(
                "Shot.ARW",
                Some("Shot.JPG"),
                &["Shot.xmp", "Shot.ARW.xmp", "Shot.XMP"],
            )
        };
        let scan = Scan {
            groups: vec![
                pair(),
                group("SHOT-1.jpg", None, &[]),
                group("shot-3.cr3", None, &["shot-3.xmp"]),
                pair(),
                group("shot.ArW", None, &[]),
                pair(),
                group("Shot.jpg", None, &[]),
                group("shot.arw", None, &[]),
                group("Shot-1.Arw", None, &[]),
            ],
            ..Default::default()
        };
        let result = plan(&scan, options(), SequenceState::default()).unwrap();
        assert_eq!((result.photos, result.files, result.bytes), (9, 22, 154));
        let names = |i: usize| {
            result.groups[i]
                .files
                .iter()
                .map(|f| f.relative.to_str().unwrap())
                .collect::<Vec<_>>()
        };
        // The JPEG alone blocks 1, and the plain XMP alone blocks 3.
        assert_eq!(
            names(3),
            [
                "Shot-2.ARW",
                "Shot-2.JPG",
                "Shot-2.xmp",
                "Shot-2.ARW.xmp",
                "Shot.alternate-1-2.XMP"
            ]
        );
        assert_eq!(names(4), ["shot-1.ArW"]);
        assert_eq!(
            names(5),
            [
                "Shot-4.ARW",
                "Shot-4.JPG",
                "Shot-4.xmp",
                "Shot-4.ARW.xmp",
                "Shot.alternate-1-4.XMP"
            ]
        );
        assert_eq!(names(6), ["Shot-3.jpg"]);
        assert_eq!(names(7), ["shot-3.arw"]);
        assert_eq!(names(8), ["Shot-1-1.Arw"]);
    }

    #[test]
    fn equal_unsuffixed_paths_can_have_different_numbered_names() {
        let scan = Scan {
            groups: vec![
                group("pic.RAW.xmp", None, &[]),
                group("pic.RAW.xmp", None, &[]),
                // Only the sidecar conflicts. Its number goes before ".RAW".
                group("pic.RAW", None, &["pic.RAW.xmp"]),
                group("PIC.raw.XMP", None, &[]),
                group("pic.RAW", None, &[]),
                // Inserting the hyphen makes the capital sigma word-final.
                group("ΟΣ.JPG", None, &[]),
                group("οσ.jpg", None, &[]),
                group("ΟΣ.JPG", None, &[]),
            ],
            ..Default::default()
        };
        let result = plan(&scan, options(), SequenceState::default()).unwrap();
        let names: Vec<_> = result
            .groups
            .iter()
            .flat_map(|g| &g.files)
            .map(|f| f.relative.to_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "pic.RAW.xmp",
                "pic.RAW-1.xmp",
                "pic-1.RAW",
                "pic-1.RAW.xmp",
                "PIC.raw-2.XMP",
                "pic.RAW",
                "ΟΣ.JPG",
                "οσ-1.jpg",
                "ΟΣ-1.JPG"
            ]
        );
    }

    #[test]
    fn templates_share_day_counters_but_show_unshifted_wall_time() {
        let mut scan = Scan {
            groups: vec![group("IMG.JPG", None, &[]); 4],
            ..Default::default()
        };
        let boundary = DateTime::parse_from_rfc3339("2026-04-01T03:00:00.050+05:30")
            .unwrap()
            .timestamp_millis();
        for (i, g) in scan.groups.iter_mut().enumerate() {
            g.id = i;
            g.capture_ms = if i == 0 { boundary - 100 } else { boundary };
            g.photo.captured_offset = Some(if i == 2 { "-04:00" } else { "+05:30" }.into());
        }
        let options = IngestOptions {
            day_start_hour: 3,
            folder_template: "{date}/{seq_day:3}".into(),
            file_template: "{time}_{subsec}_{seq_day}_{seq_session:2}_{seq_stored:3}_{letter}_{original_ext}_{ext}".into(),
            ..options()
        };
        let state = SequenceState {
            stored: 41,
            days: [("2026-03-31".into(), 7), ("2026-04-01".into(), 2)].into(),
        };
        let result = plan(&scan, options, state).unwrap();
        let expected = [
            (
                "2026-03-31",
                "2026-04-01/008/025959_950_8_01_042_a_JPG_jpg.JPG",
            ),
            (
                "2026-04-01",
                "2026-04-01/003/030000_050_3_02_043_a_JPG_jpg.JPG",
            ),
            (
                "2026-03-31",
                "2026-03-31/009/173000_050_9_03_044_b_JPG_jpg.JPG",
            ),
            (
                "2026-04-01",
                "2026-04-01/004/030000_050_4_04_045_c_JPG_jpg.JPG",
            ),
        ];
        assert_eq!(result.groups.len(), expected.len());
        for (i, (day, path)) in expected.iter().enumerate() {
            let g = &result.groups[i];
            assert_eq!((g.group.id, g.session, g.day.as_str()), (i, i as u64, *day));
            assert_eq!(g.files[0].relative, Path::new(path));
        }
    }
}
