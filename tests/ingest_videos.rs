//! "Videos go to": where import and export put videos, with the same
//! verification, never-overwrite and backup guarantees as photos.
use shadowroom::{
    catalog::Catalog,
    ingest::{self, Control, DefaultHooks, FsCapacity, FsStats, IngestOptions, Phase},
    model::{Flag, Photo},
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

struct Fixture {
    temp: TempDir,
    source: PathBuf,
    catalog: Catalog,
}
impl Fixture {
    fn new() -> Self {
        // Ingest resolves destination roots; keep macOS /var -> /private/var equal.
        let temp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let source = temp.path().join("card");
        fs::create_dir_all(source.join("DCIM")).unwrap();
        let catalog = Catalog::open(&temp.path().join("catalog.sqlite3")).unwrap();
        let fixture = Self {
            temp,
            source,
            catalog,
        };
        fixture.write("DCIM/IMG_0001.JPG", b"still photo bytes");
        fixture.write("DCIM/C0001.MP4", b"movie bytes from the camera");
        fixture
    }
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.source.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }
    fn options(&self, video_folder: &str) -> IngestOptions {
        IngestOptions {
            library_root: self.path("library"),
            folder_template: "shoot".into(),
            file_template: "{original}".into(),
            backup_roots: vec![self.path("backup")],
            include_videos: true,
            video_folder: video_folder.into(),
            ..Default::default()
        }
    }
    fn plan(&self, video_folder: &str) -> anyhow::Result<ingest::IngestPlan> {
        let scan = ingest::scan(&self.source, &self.catalog, |_| {}, &Control::default())?;
        ingest::plan(
            &scan,
            self.options(video_folder),
            self.catalog.ingest_sequences()?,
        )
    }
    fn run(&self, plan: &ingest::IngestPlan) -> ingest::Progress {
        ingest::execute_with(
            plan,
            &self.catalog,
            &Control::default(),
            &Disks,
            &DefaultHooks,
            |_| {},
        )
        .unwrap()
        .progress
    }
    fn relative(plan: &ingest::IngestPlan, kind: &str) -> PathBuf {
        plan.groups
            .iter()
            .find(|g| g.group.kind == kind)
            .unwrap()
            .files[0]
            .relative
            .clone()
    }
}

/// Every folder under the temp directory's "videos" is on its own disk.
struct Disks;
impl FsStats for Disks {
    fn capacity(&self, path: &Path) -> anyhow::Result<FsCapacity> {
        let own = path.components().any(|c| c.as_os_str() == "videos");
        Ok(FsCapacity {
            filesystem: if own { "video-disk" } else { "main" }.into(),
            available: if own { 3_000_000 } else { 9_000_000 },
        })
    }
}

#[test]
fn same_as_photos_keeps_the_existing_layout() {
    let f = Fixture::new();
    let plan = f.plan("").unwrap();
    assert_eq!(
        Fixture::relative(&plan, "video"),
        PathBuf::from("shoot/C0001.MP4")
    );
    assert_eq!(plan.video_example, None);
    assert_eq!(plan.video_folder(), None);
    let space = ingest::copy_space(&plan, &Disks).unwrap();
    assert_eq!(space.len(), 2);
    assert!(space.iter().all(|s| !s.videos && s.required == plan.bytes));
}

#[test]
fn a_relative_video_folder_is_a_subfolder_of_library_and_backups() {
    let f = Fixture::new();
    let plan = f.plan("Videos/").unwrap();
    // The subfolder and filename templates still apply beneath it.
    assert_eq!(
        Fixture::relative(&plan, "video"),
        PathBuf::from("Videos/shoot/C0001.MP4")
    );
    assert_eq!(
        Fixture::relative(&plan, "photo"),
        PathBuf::from("shoot/IMG_0001.JPG")
    );
    assert_eq!(plan.example, Some(f.path("library/shoot/IMG_0001.JPG")));
    assert_eq!(
        plan.video_example,
        Some(f.path("library/Videos/shoot/C0001.MP4"))
    );
    // Everything stays on the library's and backups' disks.
    assert_eq!(ingest::copy_space(&plan, &Disks).unwrap().len(), 2);

    let progress = f.run(&plan);
    assert_eq!(progress.phase, Phase::Completed, "{:?}", progress.errors);
    for root in ["library", "backup"] {
        assert_eq!(
            fs::read(f.path(root).join("Videos/shoot/C0001.MP4")).unwrap(),
            b"movie bytes from the camera"
        );
        assert!(f.path(root).join("shoot/IMG_0001.JPG").is_file());
        assert!(!f.path(root).join("shoot/C0001.MP4").exists());
    }
}

#[test]
fn an_absolute_video_folder_gets_the_videos_and_backups_still_copy_them() {
    let f = Fixture::new();
    let videos = f.path("videos/Shadowroom");
    let plan = f.plan(&videos.to_string_lossy()).unwrap();
    assert_eq!(plan.video_folder(), Some(videos.clone()));
    assert_eq!(
        Fixture::relative(&plan, "video"),
        PathBuf::from("shoot/C0001.MP4")
    );
    assert_eq!(plan.video_example, Some(videos.join("shoot/C0001.MP4")));

    // The library needs only the photos; the video disk only the videos,
    // with its own free space; each backup still needs everything.
    let video_bytes = plan.video_bytes();
    assert_eq!(video_bytes, b"movie bytes from the camera".len() as u64);
    let space = ingest::copy_space(&plan, &Disks).unwrap();
    assert_eq!(space.len(), 3);
    assert_eq!(
        (space[0].required, space[0].filesystem.as_str()),
        (plan.bytes - video_bytes, "main")
    );
    assert_eq!(space[1].required, plan.bytes);
    assert!(space[2].videos);
    assert_eq!(space[2].root, videos);
    assert_eq!(
        (
            space[2].required,
            space[2].available,
            space[2].filesystem.as_str()
        ),
        (video_bytes, 3_000_000, "video-disk")
    );
    // Library and backup share "main": their bytes add up there.
    assert_eq!(space[0].filesystem_required, plan.bytes * 2 - video_bytes);

    // Never overwrite: a different file already at the video's name.
    fs::create_dir_all(videos.join("shoot")).unwrap();
    fs::write(videos.join("shoot/C0001.MP4"), b"someone else's clip").unwrap();
    let progress = f.run(&plan);
    assert_eq!(progress.phase, Phase::Completed, "{:?}", progress.errors);
    assert_eq!(
        fs::read(videos.join("shoot/C0001.MP4")).unwrap(),
        b"someone else's clip"
    );
    assert_eq!(
        fs::read(videos.join("shoot/C0001-1.MP4")).unwrap(),
        b"movie bytes from the camera"
    );
    assert!(f.path("library/shoot/IMG_0001.JPG").is_file());
    assert!(!f.path("library/shoot/C0001.MP4").exists());
    assert!(!f.path("library/shoot/C0001-1.MP4").exists());
    // The backup mirrors the library's layout and holds the video too.
    assert!(f.path("backup/shoot/IMG_0001.JPG").is_file());
    assert_eq!(
        fs::read(f.path("backup/shoot/C0001-1.MP4")).unwrap(),
        b"movie bytes from the camera"
    );
    assert!(
        progress
            .destinations
            .iter()
            .any(|d| d.starts_with(&videos.to_string_lossy().into_owned()))
    );
}

#[test]
fn an_absolute_folder_inside_the_library_is_treated_as_its_subfolder() {
    let f = Fixture::new();
    let plan = f.plan(&f.path("library/Clips").to_string_lossy()).unwrap();
    assert_eq!(plan.video_folder(), None);
    assert_eq!(
        Fixture::relative(&plan, "video"),
        PathBuf::from("Clips/shoot/C0001.MP4")
    );
}

#[test]
fn unsafe_video_folders_are_refused_before_copying() {
    let f = Fixture::new();
    assert!(f.plan("../outside").is_err());
    assert!(f.plan("~someone/Videos").is_err());
    // Inside the card, or overlapping a backup: refused by preflight.
    for folder in [f.source.join("clips"), f.path("backup/videos")] {
        let plan = f.plan(&folder.to_string_lossy()).unwrap();
        assert!(ingest::preflight(&plan, &Disks).is_err(), "{folder:?}");
    }
    // Not enough space on the video folder's own disk.
    f.write("DCIM/C0002.MOV", &vec![7; 2_500_000]);
    let plan = f.plan(&f.path("videos").to_string_lossy()).unwrap();
    let error = ingest::preflight(&plan, &Disks).unwrap_err().to_string();
    assert!(error.contains("videos"), "{error}");
}

#[test]
fn a_clip_without_a_video_extension_is_recognised_by_its_mime_type() {
    let f = Fixture::new();
    let mut movie = vec![0, 0, 0, 24];
    movie.extend_from_slice(b"ftypXAVC");
    movie.resize(128 * 1024, 1);
    f.write("DCIM/CLIP0002.BIN", &movie);
    // Small files the camera writes beside clips are not opened as footage.
    f.write("DCIM/INDEX.BIN", b"\0\0\0\x18ftypmp42");
    let plan = f.plan("Videos").unwrap();
    let clip = plan
        .groups
        .iter()
        .find(|g| g.group.primary.path.ends_with("CLIP0002.BIN"))
        .expect("sniffed clip is imported");
    assert_eq!(clip.group.kind, "video");
    assert_eq!(
        clip.files[0].relative,
        PathBuf::from("Videos/shoot/CLIP0002.BIN")
    );
    assert!(
        !plan
            .groups
            .iter()
            .any(|g| g.group.primary.path.ends_with("INDEX.BIN"))
    );
}

#[test]
fn export_sends_picked_videos_to_their_folder_without_overwriting() {
    let f = Fixture::new();
    let photo = f.source.join("DCIM/IMG_0001.JPG");
    let video = f.source.join("DCIM/C0001.MP4");
    f.catalog
        .upsert_photos(&[
            Photo {
                path: photo.clone(),
                ..Photo::default()
            },
            Photo {
                path: video.clone(),
                ..Photo::default()
            },
        ])
        .unwrap();
    for photo in f.catalog.photos().unwrap() {
        f.catalog.set_flag(photo.id, Flag::Pick).unwrap();
    }
    let out = f.path("client");
    fs::create_dir_all(out.join("Videos")).unwrap();
    fs::write(out.join("Videos/C0001.MP4"), b"earlier export").unwrap();
    let plan = f
        .catalog
        .prepare_export(&out, true, &[])
        .unwrap()
        .with_video_folder("Videos/")
        .unwrap();
    assert_eq!(plan.video_destination(), Some(out.join("Videos").as_path()));
    assert!(plan.execute().unwrap() >= 2);
    assert_eq!(
        fs::read(out.join("IMG_0001.JPG")).unwrap(),
        b"still photo bytes"
    );
    assert!(!out.join("C0001.MP4").exists());
    assert_eq!(
        fs::read(out.join("Videos/C0001.MP4")).unwrap(),
        b"earlier export"
    );
    assert_eq!(
        fs::read(out.join("Videos/C0001-1.MP4")).unwrap(),
        b"movie bytes from the camera"
    );
    // The one manifest records the verified video at its real destination.
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("shadowroom-picks-manifest.json")).unwrap())
            .unwrap();
    let destinations: Vec<_> = manifest["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["files"].as_array().unwrap())
        .map(|file| (file["destination"].clone(), file["status"].clone()))
        .collect();
    assert!(destinations.contains(&(
        serde_json::json!(out.join("Videos/C0001-1.MP4")),
        serde_json::json!("verified")
    )));

    // An absolute folder of their own; empty keeps videos with the photos.
    let own = f.path("videos/exported");
    let plan = f
        .catalog
        .prepare_export(&f.path("client2"), true, &[])
        .unwrap()
        .with_video_folder(&own.to_string_lossy())
        .unwrap();
    assert!(plan.execute().unwrap() >= 2);
    assert!(own.join("C0001.MP4").is_file());
    assert!(f.path("client2/IMG_0001.JPG").is_file());
    let plan = f
        .catalog
        .prepare_export(&f.path("client3"), true, &[])
        .unwrap()
        .with_video_folder("")
        .unwrap();
    assert_eq!(plan.video_destination(), None);
    assert!(plan.execute().unwrap() >= 2);
    assert!(f.path("client3/C0001.MP4").is_file());
    // A video folder inside the photos' own folder is refused.
    let plan = f
        .catalog
        .prepare_export(&f.path("client4"), true, &[])
        .unwrap()
        .with_video_folder(&f.source.join("DCIM/out").to_string_lossy())
        .unwrap();
    assert!(plan.execute().is_err());

    // A hand-selected unflagged video follows the same routing and excludes
    // the unrelated picked still.
    let id = f
        .catalog
        .photos()
        .unwrap()
        .iter()
        .find(|p| p.path == video)
        .unwrap()
        .id;
    f.catalog.set_flag(id, Flag::None).unwrap();
    let selected = f.path("selected");
    f.catalog
        .prepare_export_kind(&selected, shadowroom::catalog::ExportKind::Selection, &[id])
        .unwrap()
        .with_video_folder("Videos/")
        .unwrap()
        .execute()
        .unwrap();
    assert_eq!(
        fs::read(selected.join("Videos/C0001.MP4")).unwrap(),
        b"movie bytes from the camera"
    );
    assert!(!selected.join("IMG_0001.JPG").exists());
}
