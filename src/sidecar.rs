//! XMP sidecars next to the originals hold culling decisions.
//!
//! The sidecar for `IMG_0001.ARW` is `IMG_0001.xmp` in the same folder, the
//! Lightroom/Photo Mechanic naming. Shadowroom writes only sidecars it created
//! (marked with `xmp:CreatorTool="Shadowroom"` and its namespace) and never
//! rewrites a sidecar another application owns; it still reads ratings and
//! labels from those. Writes are atomic (hidden temporary file, then rename).
use crate::model::{ColorLabel, Flag, PhotoDecision};
use anyhow::{Context, Result, bail};
use std::{
    borrow::Cow,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub const NAMESPACE: &str = "https://shadowroom.app/ns/1.0/";
const CREATOR: &str = "Shadowroom";
/// Real XMP packets are small; anything larger is not a culling sidecar.
const READ_LIMIT: usize = 4 * 1024 * 1024;

/// Decision fields present in a sidecar. Absent fields leave the catalog value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SidecarDecision {
    pub rating: Option<u8>,
    pub flag: Option<Flag>,
    pub label: Option<ColorLabel>,
    pub trashed: Option<bool>,
}
impl SidecarDecision {
    pub fn apply(&self, decision: PhotoDecision) -> PhotoDecision {
        PhotoDecision {
            id: decision.id,
            rating: self.rating.unwrap_or(decision.rating),
            flag: self.flag.unwrap_or(decision.flag),
            label: self.label.unwrap_or(decision.label),
            trashed: self.trashed.unwrap_or(decision.trashed),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sidecar {
    /// Written by Shadowroom, so it may be rewritten.
    pub owned: bool,
    pub decision: SidecarDecision,
}

/// `dir/IMG_0001.xmp` for `dir/IMG_0001.ARW`.
pub fn sidecar_path(photo: &Path) -> Option<PathBuf> {
    let stem = photo.file_stem()?;
    let mut name = stem.to_os_string();
    name.push(".xmp");
    Some(photo.with_file_name(name))
}

/// The sidecar file actually in use for [`sidecar_path`]: an existing
/// `IMG_0001.XMP` (as some cameras and Windows tools write it) is the same
/// sidecar on case-sensitive filesystems, never a reason to create another.
pub fn locate(sidecar: &Path) -> PathBuf {
    locate_with_metadata(sidecar).0.into_owned()
}

/// The metadata used to choose the spelling also identifies that version.
/// A non-regular lowercase entry still takes precedence over an uppercase one.
pub(crate) fn locate_with_metadata(sidecar: &Path) -> (Cow<'_, Path>, Option<fs::Metadata>) {
    if let Ok(metadata) = fs::symlink_metadata(sidecar) {
        return (Cow::Borrowed(sidecar), Some(metadata));
    }
    let upper = sidecar.with_extension("XMP");
    if let Ok(metadata) = fs::symlink_metadata(&upper) {
        return (Cow::Owned(upper), Some(metadata));
    }
    (Cow::Borrowed(sidecar), None)
}

pub fn is_sidecar_name(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("xmp"))
}

/// Size and nanosecond mtime identify one version of a sidecar file.
pub fn stamp(metadata: &fs::Metadata) -> String {
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    format!("{}:{mtime}", metadata.len())
}

/// The current stamp, or None when no regular sidecar file exists.
pub fn current_stamp(path: &Path) -> Option<String> {
    fs::symlink_metadata(path)
        .ok()
        .filter(fs::Metadata::is_file)
        .map(|metadata| stamp(&metadata))
}

pub fn has_decision(decision: &PhotoDecision) -> bool {
    decision.rating != 0
        || decision.flag != Flag::None
        || decision.label != ColorLabel::None
        || decision.trashed
}

pub fn read(path: &Path) -> Result<Sidecar> {
    let bytes = crate::fsutil::read_bounded(path, READ_LIMIT)?;
    Ok(parse(&String::from_utf8_lossy(&bytes)))
}

pub fn parse(xml: &str) -> Sidecar {
    // An owned sidecar may be replaced, so both parsers must agree on that.
    if let Some(sidecar) = crate::kernels::catalog::xmp_parse(xml)
        && (!sidecar.owned || is_owned(xml))
    {
        return sidecar;
    }
    let owned = is_owned(xml);
    let flag = field(xml, "shadowroom:Flag").map(|flag| Flag::from(flag.as_str()));
    let rating = field(xml, "xmp:Rating").and_then(|rating| rating.parse::<i32>().ok());
    let prior = field(xml, "shadowroom:PriorRating").and_then(|rating| rating.parse::<u8>().ok());
    let decision = SidecarDecision {
        // Adobe's -1 means rejected; the rating it replaced is kept separately.
        rating: prior
            .or_else(|| rating.filter(|r| (0..=5).contains(r)).map(|r| r as u8))
            .filter(|r| *r <= 5),
        flag: flag.or_else(|| (rating == Some(-1)).then_some(Flag::Reject)),
        label: field(xml, "xmp:Label").map(|label| {
            ["Red", "Yellow", "Green", "Blue", "Purple"]
                .into_iter()
                .find(|name| name.eq_ignore_ascii_case(label.trim()))
                .map_or(ColorLabel::None, ColorLabel::from)
        }),
        trashed: field(xml, "shadowroom:Trashed").map(|value| value.eq_ignore_ascii_case("true")),
    };
    Sidecar { owned, decision }
}

fn is_owned(xml: &str) -> bool {
    xml.contains(NAMESPACE) && field(xml, "xmp:CreatorTool").is_some_and(|tool| tool == CREATOR)
}

/// An attribute (`name="value"`) or simple element (`<name>value</name>`).
fn field(xml: &str, name: &str) -> Option<String> {
    let mut rest = xml;
    while let Some(at) = rest.find(name) {
        let before = rest[..at].chars().next_back();
        let after = &rest[at + name.len()..];
        rest = after;
        let boundary = before.is_none_or(|c| c.is_whitespace() || c == '<');
        if !boundary {
            continue;
        }
        let trimmed = after.trim_start();
        if let Some(value) = trimmed.strip_prefix('=') {
            let value = value.trim_start();
            let quote = value.chars().next()?;
            if quote != '"' && quote != '\'' {
                continue;
            }
            let end = value[1..].find(quote)?;
            return Some(unescape(&value[1..1 + end]));
        }
        if before == Some('<')
            && let Some(value) = trimmed.strip_prefix('>')
        {
            let end = value.find('<')?;
            return Some(unescape(value[..end].trim()));
        }
    }
    None
}

fn unescape(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub fn render(decision: &PhotoDecision) -> String {
    if let Some(xml) = crate::kernels::catalog::xmp_render(decision) {
        return xml;
    }
    let rating = if decision.flag == Flag::Reject {
        -1
    } else {
        i32::from(decision.rating)
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n  <rdf:Description rdf:about=\"\"\n    xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\n    xmlns:shadowroom=\"{NAMESPACE}\"\n    xmp:CreatorTool=\"{CREATOR}\"\n    xmp:Rating=\"{rating}\"\n    xmp:Label=\"{}\"\n    shadowroom:Flag=\"{}\"\n    shadowroom:PriorRating=\"{}\"\n    shadowroom:Trashed=\"{}\"/>\n </rdf:RDF>\n</x:xmpmeta>\n",
        decision.label.as_str(),
        decision.flag.as_str(),
        decision.rating,
        if decision.trashed { "True" } else { "False" },
    )
}

#[derive(Debug)]
pub struct NotOwned;
impl std::fmt::Display for NotOwned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sidecar belongs to another application")
    }
}
impl std::error::Error for NotOwned {}

/// Write `decision` atomically, returning the new stamp. A sidecar written by
/// another application is never replaced ([`NotOwned`]).
fn ensure_owned_or_absent(path: &Path) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(path)
        && (!metadata.is_file() || !read(path)?.owned)
    {
        bail!(NotOwned);
    }
    Ok(())
}

pub fn write(path: &Path, decision: &PhotoDecision) -> Result<String> {
    ensure_owned_or_absent(path)?;
    let parent = path.parent().context("Sidecar has no folder")?;
    let name = path
        .file_name()
        .context("Sidecar has no name")?
        .to_string_lossy();
    let temporary = parent.join(format!(
        ".{name}.shadowroom-{:016x}.tmp",
        rand::random::<u64>()
    ));
    let result = (|| -> Result<String> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .with_context(|| format!("Create {}", temporary.display()))?;
        file.write_all(render(decision).as_bytes())?;
        file.flush()?;
        drop(file);
        // Re-check just before replacing: another application may have
        // created its own sidecar meanwhile.
        ensure_owned_or_absent(path)?;
        fs::rename(&temporary, path).with_context(|| format!("Replace {}", path.display()))?;
        Ok(stamp(&fs::symlink_metadata(path)?))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision(rating: u8, flag: Flag, label: ColorLabel, trashed: bool) -> PhotoDecision {
        PhotoDecision {
            id: 1,
            rating,
            flag,
            label,
            trashed,
        }
    }

    #[test]
    fn rendered_sidecars_round_trip_and_are_owned() {
        for d in [
            decision(4, Flag::Pick, ColorLabel::Green, false),
            decision(3, Flag::Reject, ColorLabel::None, true),
            decision(0, Flag::None, ColorLabel::Purple, false),
        ] {
            let parsed = parse(&render(&d));
            assert!(parsed.owned);
            assert_eq!(
                parsed
                    .decision
                    .apply(decision(0, Flag::None, ColorLabel::None, false)),
                d
            );
        }
    }

    #[test]
    fn foreign_sidecars_supply_rating_and_label_only() {
        let lightroom = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:CreatorTool="Adobe Photoshop Lightroom Classic" xmp:Rating="5" xmp:Label="red" crs:Exposure2012="+0.50"/></rdf:RDF></x:xmpmeta>"#;
        let parsed = parse(lightroom);
        assert!(!parsed.owned);
        assert_eq!(parsed.decision.rating, Some(5));
        assert_eq!(parsed.decision.label, Some(ColorLabel::Red));
        assert_eq!(parsed.decision.flag, None);
        assert_eq!(parsed.decision.trashed, None);
        let rejected = parse("<rdf:Description><xmp:Rating>-1</xmp:Rating></rdf:Description>");
        assert_eq!(rejected.decision.flag, Some(Flag::Reject));
        assert_eq!(rejected.decision.rating, None);
        // A prefix of another name is not the field.
        assert_eq!(parse(r#"<a myxmp:Rating="3"/>"#).decision.rating, None);
    }

    #[test]
    #[cfg(unix)]
    fn lowercase_symlink_still_blocks_the_uppercase_alternative() {
        let dir = tempfile::tempdir().unwrap();
        let lower = dir.path().join("photo.xmp");
        let upper = dir.path().join("photo.XMP");
        let target = dir.path().join("other");
        fs::write(&target, b"untouched").unwrap();
        std::os::unix::fs::symlink(&target, &lower).unwrap();
        if upper.exists() {
            // A case-insensitive filesystem has just one name.
            return;
        }
        fs::write(&upper, b"also untouched").unwrap();
        let (path, metadata) = locate_with_metadata(&lower);
        assert_eq!(path.as_ref(), lower.as_path());
        assert!(metadata.unwrap().is_symlink());
        let error = write(&path, &decision(5, Flag::Pick, ColorLabel::Red, false)).unwrap_err();
        assert!(error.is::<NotOwned>());
        assert_eq!(fs::read(target).unwrap(), b"untouched");
        assert_eq!(fs::read(upper).unwrap(), b"also untouched");
    }

    #[test]
    fn writes_are_atomic_and_never_replace_foreign_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let path = sidecar_path(&dir.path().join("IMG_1.ARW")).unwrap();
        assert_eq!(path, dir.path().join("IMG_1.xmp"));
        let stamp = write(&path, &decision(2, Flag::Pick, ColorLabel::None, false)).unwrap();
        assert_eq!(current_stamp(&path), Some(stamp));
        assert_eq!(read(&path).unwrap().decision.rating, Some(2));
        write(&path, &decision(5, Flag::None, ColorLabel::None, false)).unwrap();
        assert_eq!(read(&path).unwrap().decision.rating, Some(5));

        let foreign = dir.path().join("IMG_2.xmp");
        fs::write(&foreign, "<x:xmpmeta xmp:Rating=\"1\"/>").unwrap();
        let error = write(&foreign, &decision(4, Flag::None, ColorLabel::None, false)).unwrap_err();
        assert!(error.is::<NotOwned>());
        assert_eq!(
            fs::read_to_string(&foreign).unwrap(),
            "<x:xmpmeta xmp:Rating=\"1\"/>"
        );
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            names.len(),
            2,
            "no temporary file is left behind: {names:?}"
        );
    }
}
