//! Bounded filesystem listings for the built-in picker. Call from an I/O worker.
use crate::kernels::files as kernel;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};

const MAX_ENTRIES: usize = 512;
const MAX_SCANNED: usize = 16_384;

#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub path: PathBuf,
    pub directory: bool,
}

#[derive(Debug)]
pub struct Listing {
    pub directory: PathBuf,
    pub entries: Vec<Entry>,
    pub truncated: bool,
    pub unreadable: usize,
}

/// Keep actual paths, including non-UTF8 names, separate from display labels.
/// Follow directory symlinks as a file chooser normally does; this never writes.
pub fn list(path: &Path, json_files: bool) -> Result<Listing> {
    let directory =
        fs::canonicalize(path).with_context(|| format!("Cannot open {}", path.display()))?;
    ensure!(directory.is_dir(), "Choose a directory to browse");
    // Unix can permit reading the names without permission to look up any
    // children. Check traversal once so those entries still count as unreadable.
    let searchable = directory.join(".").is_dir();
    let mut listing = Listing {
        directory: directory.clone(),
        entries: Vec::new(),
        truncated: false,
        unreadable: 0,
    };
    for (scanned, item) in fs::read_dir(&directory)?.enumerate() {
        if scanned >= MAX_SCANNED {
            listing.truncated = true;
            break;
        }
        let entry = match item {
            Ok(entry) => entry,
            Err(_) => {
                listing.unreadable += 1;
                continue;
            }
        };
        // Most filesystems report the type with the directory entry. Avoid a
        // path allocation and metadata lookup for every photo in a shoot.
        // Follow links and fall back to metadata if the type was unavailable.
        let kind = match entry.file_type() {
            Ok(kind) if searchable && !kind.is_symlink() => kind,
            _ => match fs::metadata(entry.path()) {
                Ok(metadata) => metadata.file_type(),
                Err(_) => {
                    listing.unreadable += 1;
                    continue;
                }
            },
        };
        if !kind.is_dir()
            && !(json_files
                && kind.is_file()
                && Path::new(&entry.file_name())
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("json")))
        {
            continue;
        }
        if listing.entries.len() >= MAX_ENTRIES {
            listing.truncated = true;
            break;
        }
        listing.entries.push(Entry {
            path: entry.path(),
            directory: kind.is_dir(),
        });
    }
    sort(&mut listing.entries);
    Ok(listing)
}

/// Folders first, then by name. All entries are in one folder.
fn sort(entries: &mut Vec<Entry>) {
    if entries.len() < 2 {
        return;
    }
    if kernel::available() {
        let mut keys = kernel::List::with_capacity(entries.len(), entries.len() * 32);
        for entry in entries.iter() {
            let name = entry.path.file_name().unwrap_or_default();
            keys.push(&[&[u8::from(!entry.directory)], name.as_encoded_bytes()]);
        }
        if let Some((order, _)) = kernel::group_keys(&keys) {
            let mut old = std::mem::take(entries);
            entries.extend(
                order
                    .into_iter()
                    .map(|i| std::mem::take(&mut old[i as usize])),
            );
            return;
        }
    }
    entries.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a.path.cmp(&b.path))
    });
}

/// Resolve relative entries against the directory shown, never the process cwd.
pub fn address(text: &str, directory: &Path) -> Result<PathBuf> {
    ensure!(!text.is_empty(), "Enter a path");
    if text == "~" || text.starts_with("~/") {
        let home = directories::BaseDirs::new().context("Home directory is unavailable")?;
        return Ok(home.home_dir().join(text.strip_prefix("~/").unwrap_or("")));
    }
    let path = PathBuf::from(text);
    Ok(if path.is_absolute() {
        path
    } else {
        directory.join(path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn listing_order_matches_the_rust_order() {
        use crate::kernels::files::testing;
        let mut rng = testing::random(13);
        for _ in 0..500 {
            let folder = Path::new("/photos/a b");
            let entries: Vec<_> = (0..rand::Rng::random_range(&mut rng, 0..40))
                .map(|i| Entry {
                    path: folder.join(format!(
                        "{}{}",
                        testing::join(&mut rng, &["a", "B", "-", ".", "é", "10", "folder-000"], 4),
                        i % 7
                    )),
                    directory: rand::Rng::random(&mut rng),
                })
                .collect();
            testing::same(|| {
                let mut entries = entries.clone();
                sort(&mut entries);
                entries
                    .into_iter()
                    .map(|entry| (entry.path, entry.directory))
                    .collect::<Vec<_>>()
            });
        }
    }

    #[test]
    #[ignore = "compare the kernel with Rust using --release --ignored --nocapture"]
    fn benchmark_listing_order() {
        let mut entries: Vec<_> = (0..MAX_ENTRIES)
            .map(|i| Entry {
                path: format!("/home/me/Pictures/2026/Session {:03}", i * 37 % 512).into(),
                directory: i % 8 != 0,
            })
            .collect();
        crate::kernels::files::testing::time("picker order, 512 entries", 2000, || {
            entries.rotate_left(1);
            let mut entries = entries.clone();
            sort(&mut entries);
            entries
        });
    }

    #[test]
    fn directory_and_theme_listings_keep_file_types_separate() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("shoot")).unwrap();
        fs::write(root.path().join("theme.JSON"), "{}").unwrap();
        fs::write(root.path().join("photo.jpg"), "pixels").unwrap();
        assert_eq!(list(root.path(), false).unwrap().entries.len(), 1);
        let all = list(root.path(), true).unwrap();
        assert_eq!(all.entries.len(), 2);
        assert!(all.entries[0].directory);
        assert!(!all.entries[1].directory);
    }
    #[cfg(unix)]
    #[test]
    fn links_follow_the_target_type_but_keep_the_displayed_name() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        fs::create_dir(dir.join("shoot")).unwrap();
        fs::write(dir.join("theme.txt"), "{}").unwrap();
        symlink("shoot", dir.join("alias.JSON")).unwrap();
        symlink("theme.txt", dir.join("theme.Json")).unwrap();
        symlink("theme.Json", dir.join("hidden.txt")).unwrap();
        symlink("missing", dir.join("broken")).unwrap();
        for json_files in [false, true] {
            let listing = list(dir, json_files).unwrap();
            assert_eq!(listing.unreadable, 1);
            assert!(!listing.truncated);
            let entries: Vec<_> = listing
                .entries
                .iter()
                .map(|entry| {
                    (
                        entry.path.file_name().unwrap().to_str().unwrap(),
                        entry.directory,
                    )
                })
                .collect();
            let mut expected = vec![("alias.JSON", true), ("shoot", true)];
            if json_files {
                expected.push(("theme.Json", false));
            }
            assert_eq!(entries, expected);
        }
    }
    #[test]
    fn relative_paths_use_the_displayed_directory() {
        assert_eq!(
            address("next", Path::new("/photos")).unwrap(),
            Path::new("/photos/next")
        );
        assert!(address("", Path::new("/")).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn listing_names_without_search_permission_keeps_the_unreadable_count() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(root.path().join("theme.json"), "{}").unwrap();
        let permissions = root.path().metadata().unwrap().permissions();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o400)).unwrap();
        let searchable = folder.metadata().is_ok(); // Root can bypass the permission bits.
        let result = list(root.path(), true);
        fs::set_permissions(root.path(), permissions).unwrap();
        let listing = result.unwrap();
        if searchable {
            assert_eq!(listing.entries.len(), 2);
            assert_eq!(listing.unreadable, 0);
        } else {
            assert!(listing.entries.is_empty());
            assert_eq!(listing.unreadable, 2);
        }
    }

    #[test]
    fn very_large_directories_are_explicitly_truncated() {
        let root = tempfile::tempdir().unwrap();
        for i in 0..MAX_ENTRIES + 1 {
            fs::create_dir(root.path().join(i.to_string())).unwrap();
        }
        let listing = list(root.path(), false).unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert!(listing.truncated);
    }

    #[test]
    #[ignore = "time the built-in picker in a dense shoot with --release --ignored --nocapture"]
    fn benchmark_picker_in_large_shoot() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("shoot");
        fs::create_dir(&folder).unwrap();
        let seed = root.path().join("seed.bmp");
        fs::write(&seed, b"pixels").unwrap();
        for i in 0..16_000 {
            fs::hard_link(&seed, folder.join(format!("IMG_{i:06}.bmp"))).unwrap();
        }
        for i in 0..32 {
            fs::create_dir(folder.join(format!("DCIM-{i:02}"))).unwrap();
        }
        for json_files in [false, true] {
            let mut times = Vec::new();
            for i in 0..13 {
                let start = std::time::Instant::now();
                let listing = list(&folder, json_files).unwrap();
                let elapsed = start.elapsed();
                assert_eq!(listing.entries.len(), 32);
                assert!(listing.entries.iter().all(|entry| entry.directory));
                assert!(!listing.truncated);
                assert_eq!(listing.unreadable, 0);
                if i > 0 {
                    times.push(elapsed);
                }
            }
            eprintln!("Picker with 16,000 files and 32 folders, JSON {json_files}, warm {times:?}");
        }
    }

    #[test]
    fn unicode_directory_paths_are_preserved() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("photos-東京");
        fs::create_dir(&child).unwrap();
        let expected = fs::canonicalize(&child).unwrap();
        assert_eq!(list(root.path(), false).unwrap().entries[0].path, expected);
    }
    // Linux permits arbitrary filename bytes; macOS filesystems reject invalid
    // UTF-8 with EILSEQ before the listing code can run.
    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_directory_paths_are_preserved() {
        use std::os::unix::ffi::OsStringExt;
        let root = tempfile::tempdir().unwrap();
        let child = root
            .path()
            .join(std::ffi::OsString::from_vec(vec![b'p', 255]));
        fs::create_dir(&child).unwrap();
        assert_eq!(list(root.path(), false).unwrap().entries[0].path, child);
    }
}
