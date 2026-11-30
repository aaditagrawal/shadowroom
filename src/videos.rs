//! Recognising video files and deciding where they go on import and export.
//!
//! A "Videos go to" folder is either empty (videos go with the photos), a
//! subfolder of the destination (`Videos/`), or a folder of its own given as
//! an absolute path (`~/Videos/Shadowroom`). The same rules serve import
//! (destination: the library folder) and export (destination: the chosen
//! export folder).
use anyhow::{Result, bail, ensure};
use std::{
    io::Read,
    path::{Component, Path, PathBuf},
};

/// Camera and phone video containers, lowercase. `lrv` (GoPro/DJI low-res
/// proxy) is a sidecar beside a main clip and a video on its own.
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "m4v", "mts", "m2ts", "m2t", "avi", "mxf", "mkv", "webm", "mpg", "mpeg", "mod",
    "tod", "wmv", "3gp", "3g2", "braw", "crm", "r3d", "insv", "lrv",
];

fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}

/// The MIME type of a known video extension.
pub fn mime_for_extension(extension: &str) -> Option<&'static str> {
    Some(match extension.to_ascii_lowercase().as_str() {
        "mp4" | "insv" | "lrv" => "video/mp4",
        "mov" => "video/quicktime",
        "m4v" => "video/x-m4v",
        "mts" | "m2ts" | "m2t" => "video/mp2t",
        "avi" => "video/x-msvideo",
        "mxf" => "application/mxf",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mpg" | "mpeg" | "mod" | "tod" => "video/mpeg",
        "wmv" => "video/x-ms-wmv",
        "3gp" => "video/3gpp",
        "3g2" => "video/3gpp2",
        "braw" => "video/x-braw",
        "crm" => "video/x-canon-crm",
        "r3d" => "video/x-red-r3d",
        _ => return None,
    })
}

/// Whether a MIME type names a video: any `video/*`, plus the camera
/// containers registered under `application/` (MXF, Matroska, MPEG-TS).
pub fn is_video_mime(mime: &str) -> bool {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    mime.starts_with("video/")
        || matches!(
            mime.as_str(),
            "application/mxf" | "application/x-matroska" | "application/x-mpegts"
        )
}

/// A video by its extension alone (no file access).
pub fn is_video(path: &Path) -> bool {
    VIDEO_EXTENSIONS.contains(&extension(path).as_str())
}

/// The video MIME type of a file's first bytes, for files whose extension
/// says nothing (renamed, or written by a camera without one). Still-image
/// ISO-BMFF brands (HEIC, AVIF, Canon CR3) are not videos.
pub fn sniff_mime(header: &[u8]) -> Option<&'static str> {
    if header.len() >= 12 && &header[4..8] == b"ftyp" {
        let brand = &header[8..12];
        return match brand {
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"mif1" | b"msf1"
            | b"avif" | b"avis" | b"crx " | b"jxl " => None,
            b"qt  " => Some("video/quicktime"),
            b"3gp4" | b"3gp5" | b"3gp6" | b"3ge6" | b"3gg6" => Some("video/3gpp"),
            b"3g2a" | b"3g2b" | b"3g2c" => Some("video/3gpp2"),
            b"M4V " | b"M4VH" | b"M4VP" => Some("video/x-m4v"),
            // isom, iso2-6, mp41, mp42, avc1, XAVC, MSNV, dash and other movie brands.
            _ => Some("video/mp4"),
        };
    }
    // QuickTime movies without an ftyp atom start with moov/mdat/wide/free.
    if header.len() >= 8
        && matches!(
            &header[4..8],
            b"moov" | b"mdat" | b"wide" | b"free" | b"pnot"
        )
    {
        return Some("video/quicktime");
    }
    if header.len() >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"AVI " {
        return Some("video/x-msvideo");
    }
    if header.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return Some("video/x-matroska");
    }
    // SMPTE universal label of an MXF header partition pack.
    if header.starts_with(&[0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01]) {
        return Some("application/mxf");
    }
    // MPEG-PS pack header (MOD/TOD/VOB-style camcorder files).
    if header.starts_with(&[0x00, 0x00, 0x01, 0xba]) {
        return Some("video/mpeg");
    }
    // MPEG transport streams: 188-byte packets (TS) or 192-byte packets with a
    // 4-byte timecode (M2TS/MTS), each starting with the 0x47 sync byte.
    let synced =
        |start: usize, stride: usize| (0..3).all(|n| header.get(start + n * stride) == Some(&0x47));
    if synced(0, 188) || synced(4, 192) {
        return Some("video/mp2t");
    }
    None
}

/// Bytes `sniff_mime` needs to recognise every format it knows.
pub const SNIFF_BYTES: usize = 4 + 2 * 192 + 1;

/// A video by extension, else by MIME type sniffed from its first bytes.
/// Reads at most `SNIFF_BYTES`, only when the extension is not a known one.
pub fn is_video_file(path: &Path) -> bool {
    is_video(path) || sniff_path(path).is_some_and(is_video_mime)
}

/// The sniffed video MIME type of a file (bounded header read).
pub fn sniff_path(path: &Path) -> Option<&'static str> {
    let mut header = Vec::with_capacity(SNIFF_BYTES);
    std::fs::File::open(path)
        .ok()?
        .take(SNIFF_BYTES as u64)
        .read_to_end(&mut header)
        .ok()?;
    sniff_mime(&header)
}

/// Where videos go, resolved against one destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoRoute {
    /// Beside the photos (the default).
    WithPhotos,
    /// A relative folder inside the destination (and inside each backup).
    Subfolder(PathBuf),
    /// An absolute folder of their own, outside the destination.
    Folder(PathBuf),
}
impl VideoRoute {
    /// The root the subfolder and filename templates apply beneath.
    pub fn root(&self, destination: &Path) -> PathBuf {
        match self {
            Self::WithPhotos => destination.to_path_buf(),
            Self::Subfolder(sub) => destination.join(sub),
            Self::Folder(folder) => folder.clone(),
        }
    }
    /// Videos are written under a root other than the destination.
    pub fn separate_root(&self) -> Option<&Path> {
        match self {
            Self::Folder(folder) => Some(folder),
            _ => None,
        }
    }
}

/// The user's home folder, for `~` in a video folder.
pub fn home() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf())
}

/// Resolves a "Videos go to" folder for `destination`.
///
/// - empty (or `.`): with the photos;
/// - `~` or `~/…`: under `home`;
/// - absolute: that folder. One inside `destination` becomes the equivalent
///   subfolder, so backups mirror it;
/// - anything else: a subfolder of the destination. `..` is refused, so a
///   relative folder never leaves its destination.
pub fn resolve(folder: &str, destination: &Path, home: Option<&Path>) -> Result<VideoRoute> {
    let folder = folder.trim();
    ensure!(folder.len() <= 4096, "Video folder is too long");
    if folder.is_empty() {
        return Ok(VideoRoute::WithPhotos);
    }
    let path = if folder == "~" || folder.starts_with("~/") {
        let Some(home) = home else {
            bail!("Video folder uses ~ but the home folder is unknown");
        };
        home.join(folder.trim_start_matches('~').trim_start_matches('/'))
    } else if folder.starts_with('~') {
        bail!("Video folder: only ~/ is expanded; write the full path instead");
    } else {
        PathBuf::from(folder)
    };
    ensure!(
        !path.components().any(|c| matches!(c, Component::ParentDir)),
        "Video folder cannot contain .."
    );
    if path.is_absolute() {
        let path: PathBuf = path
            .components()
            .filter(|c| !matches!(c, Component::CurDir))
            .collect();
        return Ok(match path.strip_prefix(destination) {
            Ok(inside) if inside.as_os_str().is_empty() => VideoRoute::WithPhotos,
            Ok(inside) => VideoRoute::Subfolder(inside.to_path_buf()),
            Err(_) => VideoRoute::Folder(path),
        });
    }
    let mut sub = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => sub.push(part),
            Component::CurDir => {}
            _ => bail!("Video folder must be an absolute path or a subfolder like Videos/"),
        }
    }
    Ok(if sub.as_os_str().is_empty() {
        VideoRoute::WithPhotos
    } else {
        VideoRoute::Subfolder(sub)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(folder: &str) -> Result<VideoRoute> {
        resolve(
            folder,
            Path::new("/home/me/Pictures/Shadowroom"),
            Some(Path::new("/home/me")),
        )
    }

    #[test]
    fn empty_folder_keeps_videos_with_photos() {
        assert_eq!(route("").unwrap(), VideoRoute::WithPhotos);
        assert_eq!(route("   ").unwrap(), VideoRoute::WithPhotos);
        assert_eq!(route(".").unwrap(), VideoRoute::WithPhotos);
        assert_eq!(route("./").unwrap(), VideoRoute::WithPhotos);
    }

    #[test]
    fn relative_folder_is_a_subfolder_of_the_destination() {
        let sub = |s: &str| VideoRoute::Subfolder(PathBuf::from(s));
        assert_eq!(route("Videos/").unwrap(), sub("Videos"));
        assert_eq!(route("Videos").unwrap(), sub("Videos"));
        assert_eq!(route(" ./Videos/Clips/ ").unwrap(), sub("Videos/Clips"));
        assert_eq!(
            route("Videos").unwrap().root(Path::new("/lib")),
            PathBuf::from("/lib/Videos")
        );
    }

    #[test]
    fn tilde_and_absolute_folders_are_folders_of_their_own() {
        let folder = |s: &str| VideoRoute::Folder(PathBuf::from(s));
        assert_eq!(
            route("~/Videos/Shadowroom").unwrap(),
            folder("/home/me/Videos/Shadowroom")
        );
        assert_eq!(route("~").unwrap(), folder("/home/me"));
        assert_eq!(
            route("/mnt/media/clips/").unwrap(),
            folder("/mnt/media/clips")
        );
        assert_eq!(route("/mnt/./clips").unwrap(), folder("/mnt/clips"));
        assert_eq!(
            route("/mnt/clips").unwrap().root(Path::new("/lib")),
            PathBuf::from("/mnt/clips")
        );
        assert_eq!(
            route("/mnt/clips").unwrap().separate_root(),
            Some(Path::new("/mnt/clips"))
        );
    }

    #[test]
    fn absolute_folder_inside_the_destination_becomes_its_subfolder() {
        assert_eq!(
            route("/home/me/Pictures/Shadowroom/Videos").unwrap(),
            VideoRoute::Subfolder(PathBuf::from("Videos"))
        );
        assert_eq!(
            route("~/Pictures/Shadowroom/").unwrap(),
            VideoRoute::WithPhotos
        );
        // A sibling whose name merely starts the same is outside.
        assert_eq!(
            route("/home/me/Pictures/ShadowroomVideos").unwrap(),
            VideoRoute::Folder(PathBuf::from("/home/me/Pictures/ShadowroomVideos"))
        );
    }

    #[test]
    fn folders_that_escape_or_cannot_resolve_are_refused() {
        assert!(route("../Videos").is_err());
        assert!(route("Videos/../../etc").is_err());
        assert!(route("/mnt/../etc").is_err());
        assert!(route("~bob/Videos").is_err());
        assert!(resolve("~/Videos", Path::new("/lib"), None).is_err());
        assert!(route(&"a/".repeat(3000)).is_err());
    }

    #[test]
    fn camera_formats_are_videos_by_extension_and_mime() {
        for name in [
            "C0001.MP4",
            "IMG_1234.MOV",
            "00000.MTS",
            "00001.m2ts",
            "MVI_0001.AVI",
            "A001C002.MXF",
            "clip.mkv",
            "GX010001.LRV",
            "A001.braw",
        ] {
            assert!(is_video(Path::new(name)), "{name}");
            let ext = Path::new(name).extension().unwrap().to_str().unwrap();
            assert!(is_video_mime(mime_for_extension(ext).unwrap()), "{name}");
        }
        for name in ["IMG_1.JPG", "DSC_1.NEF", "IMG_1.HEIC", "notes.xmp", "a"] {
            assert!(!is_video(Path::new(name)), "{name}");
        }
        assert!(is_video_mime("video/mp4"));
        assert!(is_video_mime("Video/QuickTime; codecs=hvc1"));
        assert!(is_video_mime("application/mxf"));
        assert!(!is_video_mime("image/heic"));
        assert!(!is_video_mime("application/octet-stream"));
    }

    #[test]
    fn sniffing_tells_movies_from_still_image_containers() {
        let ftyp = |brand: &[u8; 4]| {
            let mut header = vec![0, 0, 0, 24];
            header.extend_from_slice(b"ftyp");
            header.extend_from_slice(brand);
            header
        };
        assert_eq!(sniff_mime(&ftyp(b"isom")), Some("video/mp4"));
        assert_eq!(sniff_mime(&ftyp(b"XAVC")), Some("video/mp4"));
        assert_eq!(sniff_mime(&ftyp(b"qt  ")), Some("video/quicktime"));
        assert_eq!(sniff_mime(&ftyp(b"heic")), None);
        assert_eq!(sniff_mime(&ftyp(b"mif1")), None);
        assert_eq!(sniff_mime(&ftyp(b"crx ")), None);
        assert_eq!(sniff_mime(b"RIFF\0\0\0\0AVI LIST"), Some("video/x-msvideo"));
        assert_eq!(sniff_mime(b"RIFF\0\0\0\0WAVEfmt "), None);
        let mut m2ts = vec![0u8; SNIFF_BYTES];
        for packet in 0..3 {
            m2ts[4 + packet * 192] = 0x47;
        }
        assert_eq!(sniff_mime(&m2ts), Some("video/mp2t"));
        assert_eq!(
            sniff_mime(&[0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d]),
            Some("application/mxf")
        );
        assert_eq!(sniff_mime(&[0xff, 0xd8, 0xff, 0xe1]), None);
        assert_eq!(sniff_mime(b""), None);
    }

    #[test]
    fn a_renamed_clip_is_found_by_its_content() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("CLIP0001.DAT");
        let mut bytes = vec![0, 0, 0, 24];
        bytes.extend_from_slice(b"ftypmp42");
        bytes.resize(64, 0);
        std::fs::write(&clip, bytes).unwrap();
        let text = dir.path().join("README.DAT");
        std::fs::write(&text, b"not a movie at all").unwrap();
        assert!(is_video_file(&clip));
        assert!(!is_video_file(&text));
        assert!(is_video_file(Path::new("/does/not/exist.MOV")));
        assert!(!is_video_file(&dir.path().join("missing.DAT")));
    }
}
