//! User-facing wording that several surfaces share: counts, decision
//! summaries and plain-language error text. Everything here is a pure
//! function so the copy is unit-tested in one place.
use super::NoticeKind;
use super::kernels;
use shadowroom::duplicates::{DuplicateScanState, ScanPhase};
use shadowroom::ingest::{Phase, Progress};
use shadowroom::model::{ColorLabel, Flag};

/// A count with its noun: "1 photo", "0 photos", "50,112 photos".
pub(super) fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { many })
}

/// A failed Add network host check in plain language, and the field most
/// likely at fault (0 the SSH alias, 1 the remote command). Protocol words
/// ("hello", "transport", "stdout") never reach the user.
pub(super) fn host_connect_error(alias: &str, error: &str) -> (String, usize) {
    // The network layer's own advice (which names protocol parts) is not
    // matched against: only the cause before it.
    let cause = error.split(". Check the SSH alias").next().unwrap_or(error);
    let lower = cause.to_ascii_lowercase();
    let any = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    if any(&["device identity changed"]) {
        return (
            format!(
                "{alias} answered as a different device than before. If the host was replaced, remove it and add it again."
            ),
            0,
        );
    }
    if any(&[
        "could not resolve hostname",
        "name or service not known",
        "no route to host",
        "connection refused",
        "connection timed out",
        "network is unreachable",
    ]) {
        return (
            format!(
                "Could not reach {alias} over SSH. Check the alias (or use user@host) and that the host is on."
            ),
            0,
        );
    }
    if any(&["permission denied", "host key verification failed"]) {
        return (
            format!(
                "SSH refused the login to {alias}. Check that `ssh {alias}` works in a terminal (keys, known hosts)."
            ),
            0,
        );
    }
    if any(&["version", "protocol mismatch", "unsupported"]) {
        return (
            format!(
                "{alias} runs another version of shadowroom-remote. Install the same version as this app on the host."
            ),
            1,
        );
    }
    // The agent answered, but not as shadowroom-remote does.
    if any(&[
        "unexpected hello",
        "command not found",
        "no such file",
        "status 127",
    ]) {
        return (
            "SSH connected, but shadowroom-remote did not answer. Is it installed and on PATH on the host, and does your login shell print anything?".into(),
            1,
        );
    }
    // SSH's own reason goes to its terminal output, not to the app: say
    // what to check, starting with the alias.
    (
        format!(
            "Could not start shadowroom-remote on {alias}. Check that `ssh {alias}` works in a terminal and that shadowroom-remote is installed and on PATH there."
        ),
        0,
    )
}

/// While a quit waits for the running import: what closes when, and that
/// the queued cards stay queued until then.
pub(super) fn closing_import(queued: usize) -> String {
    if queued == 0 {
        "Finishing import before closing…".into()
    } else {
        format!(
            "Closing after this card · {} will not start",
            plural(queued, "queued card", "queued cards")
        )
    }
}

/// A count with comma thousands separators: "7", "2,113", "50,112".
pub(super) fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A grouping gap in words: "0.5 s", "2 s", "60 min".
pub(super) fn duration(ms: u64) -> String {
    kernels::text_duration(ms).unwrap_or_else(|| duration_text(ms))
}

fn duration_text(ms: u64) -> String {
    if ms < 60_000 {
        let seconds = ms as f64 / 1000.;
        if ms.is_multiple_of(1000) {
            format!("{seconds:.0} s")
        } else {
            format!("{seconds:.1} s")
        }
    } else {
        format!("{} min", (ms + 30_000) / 60_000)
    }
}

/// Rating-threshold wording for the filter menu and smart collection.
pub(super) fn rating_threshold(rating: u8) -> String {
    match rating {
        0 => "All ratings".into(),
        5 => "5 stars".into(),
        r => format!("{} and up", plural(usize::from(r), "star", "stars")),
    }
}

/// The decision a photo now carries, for confirmations: "Pick · ★★★ · Red".
/// A decision with nothing set reads "Cleared".
pub(super) fn decision_summary(flag: Flag, rating: u8, label: ColorLabel) -> String {
    let mut parts = Vec::with_capacity(3);
    match flag {
        Flag::Pick => parts.push("Pick".to_owned()),
        Flag::Reject => parts.push("Reject".to_owned()),
        Flag::None => {}
    }
    if rating > 0 {
        parts.push(super::stars(rating).to_owned());
    }
    if label != ColorLabel::None {
        parts.push(label.as_str().to_owned());
    }
    if parts.is_empty() {
        "Cleared".into()
    } else {
        parts.join(" · ")
    }
}

/// What a batch decision does, as a verb phrase and its object:
/// ("Reject", "Rejected", " · ★★"), used by the question and the outcome.
fn batch_parts(
    rating: Option<u8>,
    flag: Option<Flag>,
    label: Option<ColorLabel>,
) -> (&'static str, &'static str, String) {
    match (rating, flag, label) {
        (Some(0), Some(Flag::None), None) => ("Reset", "Reset", String::new()),
        (None, Some(Flag::Pick), None) => ("Pick", "Picked", String::new()),
        (None, Some(Flag::Reject), None) => ("Reject", "Rejected", String::new()),
        (None, Some(Flag::None), None) => {
            ("Clear the flag of", "Cleared the flag of", String::new())
        }
        (Some(0), None, None) => (
            "Clear the rating of",
            "Cleared the rating of",
            String::new(),
        ),
        (Some(r), None, None) => ("Rate", "Rated", format!(" {}", super::stars(r))),
        (None, None, Some(ColorLabel::None)) => {
            ("Clear the label of", "Cleared the label of", String::new())
        }
        (None, None, Some(l)) => ("Label", "Labelled", format!(" {}", l.as_str())),
        _ => ("Change", "Changed", String::new()),
    }
}

/// "Reject 1,200 photos?" before a held batch decision is applied.
pub(super) fn batch_question(
    rating: Option<u8>,
    flag: Option<Flag>,
    label: Option<ColorLabel>,
    n: usize,
) -> String {
    let (verb, _, object) = batch_parts(rating, flag, label);
    format!("{verb} {}{object}?", plural(n, "photo", "photos"))
}

/// "Rejected 1,200 photos" after a large batch decision.
pub(super) fn batch_done(
    rating: Option<u8>,
    flag: Option<Flag>,
    label: Option<ColorLabel>,
    n: usize,
) -> String {
    let (_, done, object) = batch_parts(rating, flag, label);
    format!("{done} {}{object}", plural(n, "photo", "photos"))
}

/// Which photos an action touched: the file name for one, a count otherwise.
pub(super) fn subject(count: usize, filename: Option<&str>) -> String {
    match (count, filename) {
        (1, Some(name)) => name.to_owned(),
        _ => plural(count, "photo", "photos"),
    }
}

/// Decimal sizes with one decimal below 10 units: "512 B", "2.4 MB", "48 GB".
pub(super) fn fmt_bytes(bytes: u64) -> String {
    kernels::text_bytes(bytes).unwrap_or_else(|| bytes_text(bytes))
}

fn bytes_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000. && unit + 1 < UNITS.len() {
        value /= 1000.;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value < 10. {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// The Import button: "Import 612 photos · 48 GB", videos only when present.
pub(super) fn import_label(photos: usize, videos: usize, bytes: u64) -> String {
    let mut label = if photos == 0 && videos > 0 {
        format!("Import {}", plural(videos, "video", "videos"))
    } else {
        format!("Import {}", plural(photos, "photo", "photos"))
    };
    if videos > 0 && photos > 0 {
        label.push_str(&format!(" · {}", plural(videos, "video", "videos")));
    }
    label.push_str(&format!(" · {}", fmt_bytes(bytes)));
    label
}

/// Photos and videos together: "4 photos, 1 video", "1 video", "0 photos".
/// Every import result (outcome, status, queue notice, desktop notification,
/// History) counts through this, so one job never reads two ways.
pub(super) fn media_count(photos: usize, videos: usize) -> String {
    joined_media_count(photos, videos, ", ")
}

/// Counts embedded in a sentence, including day and session tooltips.
pub(super) fn media_phrase(photos: usize, videos: usize) -> String {
    joined_media_count(photos, videos, " and ")
}

pub(super) fn selection_export_title(photos: usize, videos: usize) -> String {
    format!("Export selection · {}", media_phrase(photos, videos))
}

fn joined_media_count(photos: usize, videos: usize, separator: &str) -> String {
    match (photos, videos) {
        (0, 0) => plural(0, "photo", "photos"),
        (0, videos) => plural(videos, "video", "videos"),
        (photos, 0) => plural(photos, "photo", "photos"),
        (photos, videos) => format!(
            "{}{separator}{}",
            plural(photos, "photo", "photos"),
            plural(videos, "video", "videos")
        ),
    }
}

/// What a job imported (copied and verified), split into photos and videos.
pub(super) fn imported_count(progress: &Progress) -> String {
    let videos = progress.completed_videos.min(progress.completed);
    media_count(progress.completed - videos, videos)
}

/// How far a job got: "4 of 5 imported and verified (3 photos, 1 video)";
/// the split (and `verified`) are left out when nothing was imported
/// ("0 of 5 imported"). Totals carry no noun: a job mixes photos and videos.
pub(super) fn imported_of(progress: &Progress, verified: Option<&str>) -> String {
    let mut text = format!(
        "{} of {} imported",
        count(progress.completed),
        count(progress.total)
    );
    if progress.completed > 0 {
        if let Some(verified) = verified {
            text.push_str(&format!(" and {verified}"));
        }
        text.push_str(&format!(" ({})", imported_count(progress)));
    }
    text
}

/// A card the user skipped while it was out ("Skip CARD_A · start
/// CARD_B"): what is safe and how to finish it later.
pub(super) fn import_skipped(progress: &Progress) -> String {
    format!(
        "Skipped · {} · insert it again to import the rest",
        imported_of(progress, None)
    )
}

/// The one-line result of a finished import job, as the panel, the status
/// bar and the desktop notification all say it.
pub(super) fn import_result(progress: &Progress) -> String {
    let destinations = progress.destinations.len().max(1);
    let verified = if destinations > 1 {
        format!("verified on {destinations} destinations")
    } else {
        "verified".to_owned()
    };
    let skipped = if progress.skipped > 0 {
        format!(" · {} already in library", count(progress.skipped))
    } else {
        String::new()
    };
    match progress.phase {
        Phase::Completed => format!(
            "Imported {} · {verified}{skipped}",
            imported_count(progress)
        ),
        Phase::Cancelled => format!(
            "Cancelled · {}{skipped}",
            imported_of(progress, Some(&verified))
        ),
        _ => format!(
            "Import stopped · {}{skipped} · {}",
            imported_of(progress, Some(&verified)),
            if progress.failed > 0 {
                format!("{} failed", count(progress.failed))
            } else {
                "it could not finish".to_owned()
            }
        ),
    }
}

/// "8.4 of 48 GB": both amounts in the unit of the total.
pub(super) fn bytes_of(done: u64, total: u64) -> String {
    let whole = fmt_bytes(total);
    let Some((_, unit)) = whole.rsplit_once(' ') else {
        return whole;
    };
    let scale = match unit {
        "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return format!("{} of {whole}", fmt_bytes(done)),
    };
    let value = done.min(total) as f64 / scale;
    if value < 10. {
        format!("{value:.1} of {whole}")
    } else {
        format!("{value:.0} of {whole}")
    }
}

/// Time left in words: "about 4 min left", "about 1 h 20 min left".
pub(super) fn time_left(seconds: Option<u64>) -> String {
    match seconds {
        None => "estimating…".into(),
        Some(s) if s < 60 => "less than a minute left".into(),
        Some(s) if s < 3600 => format!("about {} min left", s.div_ceil(60)),
        Some(s) => {
            let minutes = s.div_ceil(60);
            format!("about {} h {} min left", minutes / 60, minutes % 60)
        }
    }
}

/// Sentence-case name of an import job phase.
pub(super) fn import_phase(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "Ready",
        Phase::Queued => "Starting",
        Phase::Copying => "Copying",
        Phase::Verifying => "Verifying",
        Phase::Paused => "Paused",
        Phase::Finalizing => "Finalizing",
        Phase::Indexing => "Indexing",
        Phase::Completed => "Imported",
        Phase::Failed => "Import stopped",
        Phase::Cancelled => "Cancelled",
    }
}

/// The running job in one line: "Copying 37 of 612 · 8.4 of 48 GB ·
/// 142 MB/s · about 4 min left". Paused jobs drop the rate and time left.
/// The job's card or folder by name ("EOS_DIGITAL"), else "The card".
pub(super) fn source_name(progress: &Progress) -> String {
    progress
        .source
        .as_deref()
        .and_then(|path| path.file_name())
        .map_or_else(
            || "The card".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        )
}

pub(super) fn import_progress(progress: &Progress) -> String {
    let done = (progress.completed + progress.skipped + progress.failed).min(progress.total);
    if progress.source_missing {
        // Verified groups are safe; the rest waits for the same card.
        return format!(
            "{} was removed · {} of {} verified · reinsert the card to continue",
            source_name(progress),
            count(progress.completed + progress.skipped),
            count(progress.total)
        );
    }
    let mut line = format!(
        "{} {done} of {}",
        import_phase(progress.phase),
        progress.total
    );
    if progress.total_bytes > 0 {
        line.push_str(&format!(
            " · {}",
            bytes_of(progress.transferred, progress.total_bytes)
        ));
    }
    if progress.phase.is_transferring() {
        if progress.mb_per_second >= 0.05 {
            line.push_str(&format!(" · {:.0} MB/s", progress.mb_per_second.max(1.)));
        }
        line.push_str(&format!(" · {}", time_left(progress.eta_seconds)));
    }
    line
}

/// Groups already in the library and groups that failed, when there are any.
pub(super) fn import_exceptions(progress: &Progress) -> (Option<String>, Option<String>) {
    (
        (progress.skipped > 0).then(|| format!("{} already in library", count(progress.skipped))),
        (progress.failed > 0).then(|| format!("{} failed", progress.failed)),
    )
}

/// The bar's fraction: bytes when known, so one large video never stalls it.
pub(super) fn import_fraction(progress: &Progress) -> f32 {
    if progress.total_bytes > 0 {
        (progress.transferred as f64 / progress.total_bytes as f64).clamp(0., 1.) as f32
    } else {
        let done = progress.completed + progress.skipped + progress.failed;
        (done as f32 / progress.total.max(1) as f32).clamp(0., 1.)
    }
}

/// A path shortened in the middle at component boundaries, keeping the root
/// and the last components: "/home/…/Pictures/Library".
pub(super) fn middle_path(path: &str, max: usize) -> String {
    kernels::text_middle_path(path, max).unwrap_or_else(|| shortened_path(path, max))
}

fn shortened_path(path: &str, max: usize) -> String {
    if path.chars().count() <= max {
        return path.to_owned();
    }
    let separator = if path.contains('\\') && !path.contains('/') {
        '\\'
    } else {
        '/'
    };
    let parts: Vec<&str> = path.split(separator).collect();
    if parts.len() < 3 {
        return path.to_owned();
    }
    // Keep the head component ("" for an absolute path, plus its first name).
    let head_len = if parts[0].is_empty() { 2 } else { 1 };
    let head = parts[..head_len.min(parts.len() - 1)].join(&separator.to_string());
    let mut tail: Vec<&str> = Vec::new();
    for part in parts[head_len.min(parts.len() - 1)..].iter().rev() {
        let candidate =
            tail.iter().map(|p| p.chars().count() + 1).sum::<usize>() + part.chars().count() + 1;
        if !tail.is_empty() && head.chars().count() + 2 + candidate > max {
            break;
        }
        tail.insert(0, part);
    }
    if tail.len() + head_len >= parts.len() {
        return path.to_owned();
    }
    format!(
        "{head}{separator}…{separator}{}",
        tail.join(&separator.to_string())
    )
}

/// One label for the duplicate scan in the toolbar, the pane and the palette.
pub(super) const SCAN_DUPLICATES: &str = "Scan for Duplicates";

/// Command names shared by the sidebar, empty state, image menu, palette and
/// Getting Started, so one action never has two names (R4-catalog-06).
/// Cull in place: index a folder where it is; nothing is copied.
pub(super) const OPEN_FOLDER: &str = "Open Folder…";
/// Choose a folder to copy and verify, even with a mounted card.
pub(super) const IMPORT_FROM_FOLDER: &str = "Import from Folder…";
/// Copy and verify a card (or a folder) into the library.
pub(super) const IMPORT_FROM_CARD: &str = "Import from Card…";
/// R: clear stars and pick/reject, keep the colour label. The decision bar
/// shortens it to "Reset" and names it in full in its tooltip.
pub(super) const RESET_DECISION: &str = "Reset Rating and Flag";
/// Open the photo in the single-photo Review view.
pub(super) const OPEN_IN_REVIEW: &str = "Open in Review";
/// Delete: asks before moving to the configured Trash.
pub(super) const MOVE_TO_TRASH: &str = "Move to Trash…";
/// Shift+Delete: asks before deleting from disk.
pub(super) const DELETE_PERMANENTLY: &str = "Delete Permanently…";
/// The batch rename dialog for photos already in the catalog (Shift+F2).
pub(super) const RENAME_PHOTOS: &str = "Rename Photos…";
/// Leave a selected subset in Review and show the whole folder again.
pub(super) const SHOW_FULL_FOLDER: &str = "Show Full Folder";
/// Copy the picks in the current view to a folder.
pub(super) const EXPORT_PICKS: &str = "Export Picks in This View…";
pub(super) const EXPORT_PHOTO: &str = "Export Photo…";
pub(super) const EXPORT_SELECTION: &str = "Export Selection…";
/// Write XMP sidecars for the current view's decisions.
pub(super) const EXPORT_XMP: &str = "Export XMP Sidecars…";
/// The SSH host dialog: its title, and with an ellipsis the palette command.
pub(super) const ADD_HOST: &str = "Add Network Host";
pub(super) const ADD_HOST_ELLIPSIS: &str = "Add Network Host…";
/// Choose a Zed theme file: the picker's title, and with an ellipsis the
/// palette command and the Preferences button.
pub(super) const IMPORT_ZED_THEME: &str = "Import Zed Theme";
pub(super) const IMPORT_ZED_THEME_ELLIPSIS: &str = "Import Zed Theme…";
/// The Getting Started checkbox, in the guide's footer and in Preferences.
pub(super) const SHOW_AT_STARTUP: &str = "Show at startup";

/// Count every matching photo, including the one kept in each set.
pub(super) fn duplicate_summary(scope: &str, total: usize, sets: usize, photos: usize) -> String {
    if sets == 0 {
        return format!(
            "{scope} · No exact duplicates · checked {}",
            plural(total, "photo", "photos")
        );
    }
    format!(
        "{scope} · {} in {} · {}",
        plural(photos, "photo", "photos"),
        plural(sets, "duplicate set", "duplicate sets"),
        plural(photos.saturating_sub(sets), "extra copy", "extra copies")
    )
}

/// The Duplicates view with nothing to show, by scan state: what happened,
/// what was checked, and the button that moves on (None while scanning).
/// `scope` is a bare noun: "the whole library" or a folder name.
pub(super) fn duplicates_empty(
    scan: Option<&DuplicateScanState>,
    scope: &str,
) -> (String, String, Option<&'static str>) {
    let Some(scan) = scan else {
        return (
            "Review duplicate photos".into(),
            format!(
                "Scan {scope} for exact file matches. Nothing is moved or removed automatically."
            ),
            Some(SCAN_DUPLICATES),
        );
    };
    match scan.phase {
        ScanPhase::Queued | ScanPhase::Running => (
            "Checking for duplicates…".into(),
            format!(
                "Checked {} of {} candidates in {scope}.",
                count(scan.processed),
                count(scan.candidates)
            ),
            None,
        ),
        ScanPhase::Completed => (
            "No exact duplicates".into(),
            format!(
                "Checked {} in {scope}. Nothing is moved or removed automatically.",
                plural(scan.total, "photo", "photos")
            ),
            Some("Scan again"),
        ),
        ScanPhase::Stale => (
            "Duplicate results are out of date".into(),
            "Photos changed since the last scan. Scan again to verify exact matches.".into(),
            Some("Scan again"),
        ),
        ScanPhase::Cancelled => (
            "Duplicate scan cancelled".into(),
            format!("No results were kept. Scan {scope} again when you are ready."),
            Some("Scan again"),
        ),
        ScanPhase::Failed => (
            "Duplicate scan failed".into(),
            scan.errors
                .first()
                .cloned()
                .unwrap_or_else(|| "The scan stopped before it finished.".into()),
            Some("Retry"),
        ),
    }
}

/// The error toast's text, split into a plain headline, an explanation and
/// (when the headline dropped anything) the original message for Details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ToastCopy {
    pub title: String,
    pub detail: Option<String>,
    pub raw: Option<String>,
}

/// Plain explanations for storage failures that otherwise surface as raw
/// SQLite or OS text ("database is locked: Error code 5: …").
fn plain_cause(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    let has = |needle: &str| lower.contains(needle);
    Some(if has("database is locked") || has("database is busy") {
        "The catalog is busy (database locked)."
    } else if has("readonly database") || has("read-only file system") {
        "The catalog is read-only."
    } else if has("database or disk is full") || has("no space left on device") {
        "The disk is full."
    } else if has("malformed") && has("database") {
        "The catalog file is damaged."
    } else if has("disk i/o error") || has("input/output error") {
        "The disk reported a read or write error."
    } else if has("permission denied") {
        "Permission was denied."
    } else if has("no such file or directory") {
        "A file or folder is missing."
    } else {
        return None;
    })
}

/// "Error code 5" and similar engine codes never belong in a headline.
fn is_code(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    lower
        .strip_prefix("error code ")
        .is_some_and(|code| !code.is_empty() && code.chars().all(|c| c.is_ascii_digit()))
}

/// Splits `context: context: cause` chains, dropping engine codes.
fn segments(text: &str) -> Vec<&str> {
    text.split(": ")
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_code(s))
        .collect()
}

/// Areas that prefix their failures ("Import: …"); their headline says what failed.
fn area_title(area: &str) -> Option<String> {
    const AREAS: [&str; 6] = [
        "Import",
        "Export",
        "File picker",
        "Theme import",
        "Duplicate scan",
        "Deletion",
    ];
    AREAS.contains(&area).then(|| format!("{area} failed"))
}

/// Plain-language toast copy: no doubled prefixes or raw engine codes in the
/// headline. `unsaved` counts the photos whose decisions are not durable.
pub(super) fn toast_copy(kind: NoticeKind, text: &str, unsaved: usize) -> ToastCopy {
    let text = text.trim();
    let cause = plain_cause(text);
    let parts = segments(text);
    let lossy = cause.is_some() || parts.join(": ") != text;
    let last = parts.last().copied().unwrap_or(text);
    let (title, detail) = match kind {
        NoticeKind::UnsavedDecisions => (
            if unsaved == 0 {
                "Couldn't save decisions".to_owned()
            } else {
                format!("Couldn't save {}", plural(unsaved, "decision", "decisions"))
            },
            format!(
                "{} Your changes are kept in this window.",
                cause.map_or_else(|| sentence(last), str::to_owned)
            ),
        ),
        NoticeKind::UnsavedPreferences => (
            "Couldn't save preferences".to_owned(),
            format!(
                "{} Shadowroom keeps retrying.",
                cause.map_or_else(|| sentence(last), str::to_owned)
            ),
        ),
        NoticeKind::General => {
            if let Some((title, rest)) = parts
                .split_first()
                .filter(|(_, rest)| !rest.is_empty())
                .and_then(|(first, rest)| area_title(first).map(|title| (title, rest)))
            {
                let detail = cause.map_or_else(|| sentence(&rest.join(": ")), str::to_owned);
                return ToastCopy {
                    title,
                    detail: Some(detail),
                    raw: lossy.then(|| text.to_owned()),
                };
            }
            // "Headline. Explanation." keeps its first sentence as the title.
            match text.split_once(". ") {
                Some((first, rest)) if cause.is_none() && !rest.trim().is_empty() => {
                    (first.to_owned(), rest.trim().to_owned())
                }
                _ => {
                    return ToastCopy {
                        title: if cause.is_some() {
                            parts.first().copied().unwrap_or(text).to_owned()
                        } else {
                            text.to_owned()
                        },
                        detail: cause.map(str::to_owned),
                        raw: cause.is_some().then(|| text.to_owned()),
                    };
                }
            }
        }
    };
    ToastCopy {
        title,
        detail: Some(detail),
        raw: lossy.then(|| text.to_owned()),
    }
}

/// Capitalises a fragment and ends it with a full stop.
fn sentence(fragment: &str) -> String {
    let fragment = fragment.trim();
    let mut chars = fragment.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out: String = first.to_uppercase().chain(chars).collect();
    if !out.ends_with(['.', '!', '?', '…']) {
        out.push('.');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_text_reads_like_the_formatter() {
        let mut random = super::super::random_numbers(5);
        for i in 0..200_000u64 {
            assert_eq!(duration(i), duration_text(i));
            // Close to powers of ten and halves, where rounding turns.
            let power = 10u64.pow(random(19) as u32);
            for bytes in [
                (random(1 << 30) as u64) << random(34),
                power
                    .wrapping_mul(1 + random(9) as u64)
                    .wrapping_add(random(9) as u64)
                    .wrapping_sub(4),
                (power / 20).wrapping_mul(random(400) as u64),
            ] {
                assert_eq!(fmt_bytes(bytes), bytes_text(bytes), "{bytes}");
            }
        }
        assert_eq!(fmt_bytes(u64::MAX), bytes_text(u64::MAX));
        let parts = [
            "/",
            "/",
            "\\",
            "a",
            "Pictures",
            "é",
            "2026-11-27 Wedding",
            "…",
            ".",
            "",
        ];
        for _ in 0..50_000 {
            let count = random(12);
            let path: String = (0..count).map(|_| parts[random(parts.len())]).collect();
            let max = random(40);
            assert_eq!(
                middle_path(&path, max),
                shortened_path(&path, max),
                "{path:?} {max}"
            );
        }
    }

    #[test]
    fn plurals_agree_with_their_count() {
        assert_eq!(plural(1, "photo", "photos"), "1 photo");
        assert_eq!(plural(0, "photo", "photos"), "0 photos");
        assert_eq!(
            plural(2, "duplicate set", "duplicate sets"),
            "2 duplicate sets"
        );
        assert_eq!(plural(1, "file", "files"), "1 file");
    }

    #[test]
    fn batch_decisions_ask_and_report_with_counts() {
        assert_eq!(
            batch_question(None, Some(Flag::Reject), None, 1_200),
            "Reject 1,200 photos?"
        );
        assert_eq!(
            batch_done(None, Some(Flag::Reject), None, 1_200),
            "Rejected 1,200 photos"
        );
        assert_eq!(batch_done(Some(3), None, None, 60), "Rated 60 photos ★★★");
        assert_eq!(
            batch_done(None, None, Some(ColorLabel::Red), 2),
            "Labelled 2 photos Red"
        );
        assert_eq!(
            batch_question(Some(0), Some(Flag::None), None, 51),
            "Reset 51 photos?"
        );
    }

    #[test]
    fn grouping_gaps_read_in_units() {
        assert_eq!(duration(500), "0.5 s");
        assert_eq!(duration(2_000), "2 s");
        assert_eq!(duration(3_600_000), "60 min");
    }

    #[test]
    fn large_counts_are_grouped() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1_000), "1,000");
        assert_eq!(count(50_112), "50,112");
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(plural(50_112, "photo", "photos"), "50,112 photos");
    }

    #[test]
    fn rating_thresholds_never_say_one_stars() {
        assert_eq!(rating_threshold(0), "All ratings");
        assert_eq!(rating_threshold(1), "1 star and up");
        assert_eq!(rating_threshold(3), "3 stars and up");
        assert_eq!(rating_threshold(5), "5 stars");
    }

    #[test]
    fn decision_summaries_name_flag_stars_and_label() {
        assert_eq!(
            decision_summary(Flag::Pick, 5, ColorLabel::None),
            "Pick · ★★★★★"
        );
        assert_eq!(
            decision_summary(Flag::Reject, 0, ColorLabel::Red),
            "Reject · Red"
        );
        assert_eq!(decision_summary(Flag::None, 2, ColorLabel::None), "★★");
        assert_eq!(decision_summary(Flag::None, 0, ColorLabel::None), "Cleared");
        assert_eq!(subject(1, Some("02-lakeside.jpg")), "02-lakeside.jpg");
        assert_eq!(subject(3, Some("02-lakeside.jpg")), "3 photos");
        assert_eq!(subject(1, None), "1 photo");
    }

    #[test]
    fn sizes_and_import_labels_read_naturally() {
        assert_eq!(fmt_bytes(0), "0 B");
        assert_eq!(fmt_bytes(999), "999 B");
        assert_eq!(fmt_bytes(2_400_000), "2.4 MB");
        assert_eq!(fmt_bytes(48_200_000_000), "48 GB");
        assert_eq!(fmt_bytes(1_000), "1.0 KB");
        assert_eq!(import_label(1, 0, 2_400_000), "Import 1 photo · 2.4 MB");
        assert_eq!(
            import_label(612, 3, 48_200_000_000),
            "Import 612 photos · 3 videos · 48 GB"
        );
        assert_eq!(import_label(0, 1, 1_500_000_000), "Import 1 video · 1.5 GB");
    }

    #[test]
    fn import_results_count_photos_and_videos_the_same_way_everywhere() {
        assert_eq!(selection_export_title(1, 0), "Export selection · 1 photo");
        assert_eq!(selection_export_title(0, 1), "Export selection · 1 video");
        assert_eq!(
            selection_export_title(2, 1),
            "Export selection · 2 photos and 1 video"
        );
        assert_eq!(media_phrase(243, 1), "243 photos and 1 video");
        assert_eq!(media_phrase(1, 2), "1 photo and 2 videos");
        assert_eq!(media_phrase(0, 1), "1 video");
        assert_eq!(media_phrase(1, 0), "1 photo");
        assert_eq!(media_count(4, 1), "4 photos, 1 video");
        assert_eq!(media_count(1, 0), "1 photo");
        assert_eq!(media_count(0, 2), "2 videos");
        assert_eq!(media_count(0, 0), "0 photos");
        let mut progress = Progress {
            phase: Phase::Completed,
            completed: 5,
            completed_videos: 1,
            total: 5,
            ..Default::default()
        };
        assert_eq!(imported_count(&progress), "4 photos, 1 video");
        assert_eq!(
            import_result(&progress),
            "Imported 4 photos, 1 video · verified"
        );
        progress.skipped = 2;
        progress.destinations = vec!["a".into(), "b".into()];
        assert_eq!(
            import_result(&progress),
            "Imported 4 photos, 1 video · verified on 2 destinations · 2 already in library"
        );
        let stopped = Progress {
            phase: Phase::Failed,
            completed: 3,
            completed_videos: 0,
            failed: 1,
            total: 5,
            ..Default::default()
        };
        assert_eq!(
            import_result(&stopped),
            "Import stopped · 3 of 5 imported and verified (3 photos) · 1 failed"
        );
        let cancelled = Progress {
            phase: Phase::Cancelled,
            completed: 1,
            completed_videos: 1,
            total: 4,
            ..Default::default()
        };
        assert_eq!(
            import_result(&cancelled),
            "Cancelled · 1 of 4 imported and verified (1 video)"
        );
        // R5-io-03: 4 JPEG + 1 MOV never read "of 5 photos" or "photos of".
        let mixed = Progress {
            phase: Phase::Cancelled,
            completed: 4,
            completed_videos: 1,
            total: 5,
            ..Default::default()
        };
        assert_eq!(
            import_result(&mixed),
            "Cancelled · 4 of 5 imported and verified (3 photos, 1 video)"
        );
        let skipped = Progress {
            phase: Phase::Cancelled,
            total: 5,
            ..Default::default()
        };
        assert_eq!(
            import_skipped(&skipped),
            "Skipped · 0 of 5 imported · insert it again to import the rest"
        );
        for text in [
            import_result(&progress),
            import_result(&cancelled),
            import_result(&mixed),
            import_result(&stopped),
            import_skipped(&skipped),
        ] {
            assert!(
                !text.contains("5 photos") && !text.contains("photos of"),
                "{text}"
            );
        }
    }

    #[test]
    fn host_errors_are_plain_and_point_at_the_likely_field() {
        let cases = [
            (
                "Connection/hello failed: Remote transport closed before hello. Check the SSH alias, remote command, agent version, and stdout banners.",
                0,
            ),
            ("Connection/hello failed: Unexpected hello response", 1),
            (
                "ssh: Could not resolve hostname nohost.invalid: Name or service not known",
                0,
            ),
            ("studio: Permission denied (publickey).", 0),
            ("Remote agent protocol version 3 is unsupported", 1),
        ];
        for (error, field) in cases {
            let (text, at) = host_connect_error("studio", error);
            assert_eq!(at, field, "{error}");
            for word in ["hello", "transport", "stdout"] {
                assert!(!text.to_ascii_lowercase().contains(word), "{text}");
            }
        }
    }

    #[test]
    fn closing_with_queued_cards_says_they_wait_and_how_to_stay() {
        assert_eq!(closing_import(0), "Finishing import before closing…");
        assert_eq!(
            closing_import(2),
            "Closing after this card · 2 queued cards will not start"
        );
    }

    #[test]
    fn a_pulled_card_reads_as_safe_progress_and_a_way_to_continue() {
        let progress = Progress {
            phase: Phase::Paused,
            completed: 118,
            skipped: 2,
            total: 612,
            source: Some(std::path::PathBuf::from("/run/media/me/EOS_DIGITAL")),
            source_missing: true,
            ..Default::default()
        };
        assert_eq!(
            import_progress(&progress),
            "EOS_DIGITAL was removed · 120 of 612 verified · reinsert the card to continue"
        );
        assert_eq!(source_name(&Progress::default()), "The card");
    }

    #[test]
    fn import_progress_reads_as_one_sentence() {
        let mut progress = Progress {
            phase: Phase::Copying,
            completed: 36,
            failed: 1,
            total: 612,
            transferred: 8_400_000_000,
            total_bytes: 48_200_000_000,
            mb_per_second: 142.3,
            eta_seconds: Some(230),
            ..Default::default()
        };
        assert_eq!(
            import_progress(&progress),
            "Copying 37 of 612 · 8.4 of 48 GB · 142 MB/s · about 4 min left"
        );
        assert_eq!(
            import_exceptions(&progress),
            (None, Some("1 failed".into()))
        );
        progress.eta_seconds = None;
        assert!(import_progress(&progress).ends_with("· estimating…"));
        progress.phase = Phase::Paused;
        assert_eq!(
            import_progress(&progress),
            "Paused 37 of 612 · 8.4 of 48 GB"
        );
        assert!((import_fraction(&progress) - 0.174).abs() < 0.001);
        assert_eq!(time_left(Some(30)), "less than a minute left");
        assert_eq!(time_left(Some(4800)), "about 1 h 20 min left");
        assert_eq!(bytes_of(512, 900), "512 B of 900 B");
    }

    #[test]
    fn long_paths_shorten_in_the_middle_at_component_boundaries() {
        let path = "/tmp/claude-1000/scratchpad/hi/session/Pictures/Library";
        let short = middle_path(path, 30);
        assert_eq!(short, "/tmp/…/Pictures/Library");
        assert!(short.chars().count() <= 30);
        assert_eq!(middle_path("/home/me/Pictures", 30), "/home/me/Pictures");
        // The last component survives even when it alone is long.
        assert_eq!(
            middle_path("/media/me/EOS_DIGITAL_WITH_A_LONG_NAME", 12),
            "/media/…/EOS_DIGITAL_WITH_A_LONG_NAME"
        );
    }

    #[test]
    fn duplicate_summary_distinguishes_all_matches_from_extra_copies() {
        assert_eq!(
            duplicate_summary("Shoot", 2400, 1131, 2262),
            "Shoot · 2,262 photos in 1,131 duplicate sets · 1,131 extra copies"
        );
        assert_eq!(
            duplicate_summary("Roll", 2, 1, 2),
            "Roll · 2 photos in 1 duplicate set · 1 extra copy"
        );
        assert_eq!(
            duplicate_summary("Album", 12, 0, 0),
            "Album · No exact duplicates · checked 12 photos"
        );
    }

    #[test]
    fn duplicate_empty_states_follow_the_scan() {
        let (title, body, button) = duplicates_empty(None, "the whole library");
        assert_eq!(title, "Review duplicate photos");
        assert!(body.starts_with("Scan the whole library for exact file matches"));
        assert_eq!(button, Some(SCAN_DUPLICATES));
        let mut scan = DuplicateScanState {
            phase: ScanPhase::Completed,
            total: 7,
            ..DuplicateScanState::default()
        };
        let (title, body, button) = duplicates_empty(Some(&scan), "the whole library");
        assert_eq!(title, "No exact duplicates");
        assert!(body.starts_with("Checked 7 photos in the whole library"));
        assert_eq!(button, Some("Scan again"));
        scan.phase = ScanPhase::Running;
        scan.processed = 12_043;
        scan.candidates = 50_112;
        let (title, body, button) = duplicates_empty(Some(&scan), "Demo Shoot");
        assert_eq!(title, "Checking for duplicates…");
        assert_eq!(body, "Checked 12,043 of 50,112 candidates in Demo Shoot.");
        assert_eq!(button, None);
        scan.phase = ScanPhase::Stale;
        assert_eq!(
            duplicates_empty(Some(&scan), "").0,
            "Duplicate results are out of date"
        );
        scan.phase = ScanPhase::Failed;
        scan.errors = vec!["Permission denied".into()];
        let (title, body, button) = duplicates_empty(Some(&scan), "");
        assert_eq!(title, "Duplicate scan failed");
        assert_eq!(body, "Permission denied");
        assert_eq!(button, Some("Retry"));
    }

    #[test]
    fn locked_catalog_reads_as_plain_language() {
        let raw = "Decisions remain unsaved: Decision was not saved: database is locked: \
                   Error code 5: The database file is locked";
        let copy = toast_copy(NoticeKind::UnsavedDecisions, raw, 1);
        assert_eq!(copy.title, "Couldn't save 1 decision");
        assert_eq!(
            copy.detail.as_deref(),
            Some("The catalog is busy (database locked). Your changes are kept in this window.")
        );
        assert!(!copy.title.contains("Error code") && !copy.detail.unwrap().contains("code"));
        assert_eq!(copy.raw.as_deref(), Some(raw));
        let copy = toast_copy(NoticeKind::UnsavedDecisions, raw, 3);
        assert_eq!(copy.title, "Couldn't save 3 decisions");
    }

    #[test]
    fn preference_failures_say_they_retry() {
        let copy = toast_copy(
            NoticeKind::UnsavedPreferences,
            "Preferences remain unsaved: Permission denied (os error 13)",
            0,
        );
        assert_eq!(copy.title, "Couldn't save preferences");
        assert_eq!(
            copy.detail.as_deref(),
            Some("Permission was denied. Shadowroom keeps retrying.")
        );
    }

    #[test]
    fn area_prefixes_become_headlines() {
        let copy = toast_copy(
            NoticeKind::General,
            "Import: /media/card/IMG_0412.CR3: No such file or directory (os error 2)",
            0,
        );
        assert_eq!(copy.title, "Import failed");
        assert_eq!(copy.detail.as_deref(), Some("A file or folder is missing."));
        assert!(copy.raw.is_some_and(|raw| raw.contains("IMG_0412")));
        let copy = toast_copy(NoticeKind::General, "Export: destination is not empty", 0);
        assert_eq!(copy.title, "Export failed");
        assert_eq!(copy.detail.as_deref(), Some("Destination is not empty."));
        assert_eq!(copy.raw, None);
    }

    #[test]
    fn sentences_split_into_title_and_detail() {
        let copy = toast_copy(
            NoticeKind::General,
            "Decision writer is disconnected. Your changes remain unsaved in this window.",
            0,
        );
        assert_eq!(copy.title, "Decision writer is disconnected");
        assert_eq!(
            copy.detail.as_deref(),
            Some("Your changes remain unsaved in this window.")
        );
        let copy = toast_copy(NoticeKind::General, "Select photos before deleting", 0);
        assert_eq!(copy.title, "Select photos before deleting");
        assert_eq!(copy.detail, None);
        assert_eq!(copy.raw, None);
    }

    #[test]
    fn engine_codes_are_recognised_only_as_whole_segments() {
        assert!(is_code("Error code 5"));
        assert!(is_code("error code 1555"));
        assert!(!is_code("Error code"));
        assert!(!is_code("Error codes differ"));
        assert_eq!(segments("a: Error code 5: b"), ["a", "b"]);
    }
}
