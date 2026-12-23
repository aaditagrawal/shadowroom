//! Renaming local photo folders on disk while the catalog follows them.
//!
//! A rename moves the directory with one atomic, no-replace `rename` and then
//! rewrites every catalog path beneath it in one transaction. Photo IDs, and
//! with them ratings, flags, labels, Trash state and undo history, never
//! change. If the catalog update fails, the directory is moved back.
use crate::{catalog::Catalog, kernels::files as kernel};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// The longest name most filesystems store (NAME_MAX, in bytes).
pub const MAX_NAME_BYTES: usize = 255;

/// Characters refused in folder names. Besides the separator, these are the
/// ones exFAT/FAT cards, SMB shares and Windows reject, so a renamed photo
/// folder can still be copied to them.
const RESERVED: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];

/// The cleaned name to rename a folder to, or why it cannot be used. Leading
/// and trailing whitespace is dropped; everything else is kept as typed.
pub fn validate_folder_name(name: &str) -> std::result::Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a folder name".into());
    }
    if name == "." || name == ".." {
        return Err(format!("“{name}” is reserved"));
    }
    if let Some(c) = name.chars().find(|c| RESERVED.contains(c)) {
        return Err(format!("Folder names can’t contain “{c}”"));
    }
    if name.chars().any(char::is_control) {
        return Err("Folder names can’t contain control characters".into());
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(format!(
            "Name is too long ({} of {MAX_NAME_BYTES} bytes)",
            name.len()
        ));
    }
    Ok(name.to_owned())
}

/// A completed rename: where the folder was, where it is now, and how many
/// catalog photos moved with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderRename {
    pub from: PathBuf,
    pub to: PathBuf,
    pub photos: usize,
}

/// `path` with its leading `from` replaced by `to`, if it lies at or under `from`.
pub fn rebase(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    if let Some(moved) = kernel::rebase(path, from, to) {
        return moved;
    }
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

/// [`rebase`] for the catalog's string folder keys.
pub fn rebase_str(path: &str, from: &Path, to: &Path) -> Option<String> {
    rebase(Path::new(path), from, to).map(|p| p.to_string_lossy().into_owned())
}

impl Catalog {
    /// Renames the local folder `from` to `name` within the same parent.
    /// Fails without changing anything when the name is invalid, another
    /// file or folder already uses it, or `from` is not a real directory.
    pub fn rename_folder(&self, from: &Path, name: &str) -> Result<FolderRename> {
        let name = validate_folder_name(name).map_err(anyhow::Error::msg)?;
        let from = PathBuf::from(
            from.to_str()
                .context("Folder path is not valid UTF-8")?
                .trim_end_matches('/'),
        );
        ensure!(
            from.is_absolute() && from.parent().is_some(),
            "Only local folders can be renamed"
        );
        let metadata = fs::symlink_metadata(&from)
            .with_context(|| format!("“{}” is no longer on disk", from.display()))?;
        ensure!(
            metadata.is_dir(),
            "“{}” is not a folder (links are never renamed)",
            from.display()
        );
        let parent = from.parent().expect("checked above");
        let to = parent.join(&name);
        if to == from {
            return Ok(FolderRename {
                from: from.clone(),
                to,
                photos: 0,
            });
        }
        // A case-only rename on a case-insensitive volume names the same
        // directory; anything else at the new name is a collision.
        let case_only = match fs::symlink_metadata(&to) {
            Ok(existing) => {
                ensure!(
                    same_entry(&metadata, &existing),
                    "A {} named “{name}” already exists in {}",
                    if existing.is_dir() { "folder" } else { "file" },
                    parent.display()
                );
                true
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error).context("Check the new folder name"),
        };
        let _ingest = self
            .ingest_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Ingest lock poisoned"))?;
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Catalog lock poisoned"))?;
        if case_only {
            fs::rename(&from, &to)
        } else {
            rename_noreplace(&from, &to)
        }
        .map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => {
                anyhow::anyhow!(
                    "A folder named “{name}” already exists in {}",
                    parent.display()
                )
            }
            _ => anyhow::Error::new(error).context(format!("Rename “{}”", from.display())),
        })?;
        match relocate(&mut connection, &from, &to) {
            Ok(photos) => Ok(FolderRename { from, to, photos }),
            Err(error) => {
                // Put the folder back so disk and catalog keep agreeing.
                let restored = if case_only {
                    fs::rename(&to, &from)
                } else {
                    rename_noreplace(&to, &from)
                };
                match restored {
                    Ok(()) => Err(error.context("Catalog update failed; the folder was not renamed")),
                    Err(back) => Err(error.context(format!(
                        "Catalog update failed and the folder stays at “{}” ({back}); refresh the catalog",
                        to.display()
                    ))),
                }
            }
        }
    }
}

/// Rewrites every local catalog path under `from` to the same place under
/// `to`, in one transaction. Records already under `to` describe files that
/// cannot exist (that name was free on disk) and are retired first, so the
/// unique path index never rejects the move.
fn relocate(connection: &mut rusqlite::Connection, from: &Path, to: &Path) -> Result<usize> {
    let range = |root: &Path| -> Result<(String, String, String)> {
        let root = root.to_str().context("Folder path is not valid UTF-8")?;
        // '/' sorts immediately before '0': [root/, root0) is every descendant.
        Ok((root.to_owned(), format!("{root}/"), format!("{root}0")))
    };
    let (_, from_lower, from_upper) = range(from)?;
    let (_, to_lower, to_upper) = range(to)?;
    let transaction = connection.transaction()?;
    // Catalog paths compare bytewise, so this never matches rows under
    // `from`, even for a case-only rename.
    transaction.execute(
        "DELETE FROM photos WHERE source_device IS NULL AND path>=?1 AND path<?2",
        params![to_lower, to_upper],
    )?;
    let keyed = path_keyed_tables(&transaction)?;
    for table in keyed.iter().filter(|table| **table != "sources") {
        transaction.execute(
            &format!("DELETE FROM {table} WHERE path>=?1 AND path<?2"),
            params![to_lower, to_upper],
        )?;
    }
    let rows = {
        let mut statement = transaction.prepare(
            "SELECT id,path,data FROM photos WHERE source_device IS NULL AND path>=?1 AND path<?2",
        )?;
        let mut rows = statement.query(params![from_lower, from_upper])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            found.push((
                row.get::<_, i64>(0)?,
                PathBuf::from(row.get::<_, String>(1)?),
                row.get::<_, String>(2)?,
            ));
        }
        found
    };
    {
        let mut update = transaction.prepare("UPDATE photos SET path=?1,data=?2 WHERE id=?3")?;
        for (id, path, data) in &rows {
            let path = rebase(path, from, to).context("Catalog path outside the folder")?;
            if let (Some(from), Some(to), Some(path)) = (from.to_str(), to.to_str(), path.to_str())
                && let Some(moved) =
                    kernel::move_metadata(data, kernel::Moved::Folder(from, to), path)
            {
                update.execute(params![path, moved, id])?;
                continue;
            }
            let mut metadata: serde_json::Value = serde_json::from_str(data)?;
            let object = metadata
                .as_object_mut()
                .context("Photo metadata is not an object")?;
            object.insert("path".into(), path.to_string_lossy().into_owned().into());
            for field in ["folder", "companion_path"] {
                if let Some(moved) = object
                    .get(field)
                    .and_then(serde_json::Value::as_str)
                    .and_then(|value| rebase_str(value, from, to))
                {
                    object.insert(field.into(), moved.into());
                }
            }
            update.execute(params![
                path.to_string_lossy(),
                serde_json::to_string(&metadata)?,
                id
            ])?;
        }
    }
    let rebase_column = |table: &str, transaction: &rusqlite::Transaction<'_>| -> Result<()> {
        let paths: Vec<String> = transaction
            .prepare(&format!(
                "SELECT path FROM {table} WHERE path=?1 OR (path>=?2 AND path<?3)"
            ))?
            .query_map(
                params![from.to_string_lossy(), from_lower, from_upper],
                |row| row.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?;
        let mut update = transaction.prepare(&format!(
            "UPDATE OR REPLACE {table} SET path=?1 WHERE path=?2"
        ))?;
        for path in paths {
            if let Some(moved) = rebase_str(&path, from, to) {
                update.execute(params![moved, path])?;
            }
        }
        Ok(())
    };
    // Exact-duplicate hashes, sidecar sync state, and opened folders at or
    // below the renamed one (which stay registered) follow it.
    for table in &keyed {
        rebase_column(table, &transaction)?;
    }
    transaction.commit()?;
    Ok(rows.len())
}

/// The folder pair a rename outside Shadowroom would explain: `old` and `new`
/// share a parent and the same path below one renamed component
/// (`P/a/rest` → `P/b/rest`). Moves between drives or folders never match.
fn renamed_component(old: &Path, new: &Path) -> Option<(PathBuf, PathBuf)> {
    if let Some(found) = kernel::renamed_part(old, new) {
        return found.map(|(a, b)| (kernel::head(old, a).into(), kernel::head(new, b).into()));
    }
    let old_parts: Vec<_> = old.components().collect();
    let new_parts: Vec<_> = new.components().collect();
    let common = old_parts
        .iter()
        .zip(&new_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let (old_rest, new_rest) = (&old_parts[common..], &new_parts[common..]);
    if common == 0 || old_rest.len() < 2 || old_rest.len() != new_rest.len() {
        return None;
    }
    if old_rest[1..] != new_rest[1..] {
        return None;
    }
    let parent: PathBuf = old_parts[..common].iter().collect();
    Some((
        parent.join(old_rest[0].as_os_str()),
        parent.join(new_rest[0].as_os_str()),
    ))
}

// Derive the basename from the authoritative POSIX path, even for old rows
// with missing or stale metadata. Quote before splitting so quotes, Unicode
// and literal backslashes in a filename survive. Use exactly the same SQLite
// expression in both places so the planner can use all three index keys.
const BASENAME: &str =
    r#"json_extract('[' || replace(json_quote(path), '/', '","') || ']', '$[#-1]')"#;

pub(crate) fn migrate(transaction: &rusqlite::Transaction<'_>) -> Result<()> {
    transaction.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS photos_moved_by_name
         ON photos(size_bytes, modified_at, {BASENAME}) WHERE source_device IS NULL;
         DROP INDEX IF EXISTS photos_moved;"
    ))?;
    Ok(())
}

pub(crate) static RENAME_CANDIDATES: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "SELECT id,path FROM photos WHERE source_device IS NULL
         AND size_bytes=?1 AND modified_at=?2 AND {BASENAME}=?3"
    )
});

/// The record a newly indexed `photo` continues after its folder was renamed
/// outside Shadowroom: one local photo with the same size and modification
/// time whose path differs only by that folder, and whose old folder is gone.
/// Adopting it keeps the photo's ID and decisions instead of starting over.
pub(crate) fn renamed_record(
    transaction: &rusqlite::Transaction<'_>,
    photo: &crate::model::Photo,
) -> Result<Option<(i64, PathBuf)>> {
    // A folder rename cannot change the filename. A burst, export or copy
    // can easily have thousands of photos with the same size and timestamp.
    let Some(name) = photo.path.file_name() else {
        return Ok(None);
    };
    let mut statement = transaction.prepare_cached(&RENAME_CANDIDATES)?;
    let mut rows = statement.query(params![
        photo.size_bytes as i64,
        photo.modified_at,
        name.to_string_lossy()
    ])?;
    let mut found = None;
    while let Some(row) = rows.next()? {
        let old = PathBuf::from(row.get_ref(1)?.as_str()?);
        let Some((old_folder, _)) = renamed_component(&old, &photo.path) else {
            continue;
        };
        if !matches!(fs::symlink_metadata(&old_folder), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            continue;
        }
        if found.is_some() {
            // Two equally good candidates: keep both records rather than guess.
            return Ok(None);
        }
        found = Some((row.get(0)?, old));
    }
    Ok(found)
}

/// Catalog tables keyed by a local path, besides `photos`. `xmp_state`
/// exists only in catalogs that mirror decisions to sidecars.
fn path_keyed_tables(transaction: &rusqlite::Transaction<'_>) -> Result<Vec<&'static str>> {
    let mut tables = Vec::new();
    for table in ["exact_hashes", "xmp_state", "sources"] {
        let exists: bool = transaction
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            )?
            .query_row([table], |row| row.get(0))?;
        if exists {
            tables.push(table);
        }
    }
    Ok(tables)
}

/// Moves `old`'s path-keyed rows (hashes, sidecar state) to `new` after the
/// photo record itself continued at `new`.
pub(crate) fn follow_path(
    transaction: &rusqlite::Transaction<'_>,
    old: &Path,
    new: &Path,
) -> Result<()> {
    for table in path_keyed_tables(transaction)?
        .into_iter()
        .filter(|table| *table != "sources")
    {
        transaction
            .prepare_cached(&format!(
                "UPDATE OR REPLACE {table} SET path=?1 WHERE path=?2"
            ))?
            .execute(params![new.to_string_lossy(), old.to_string_lossy()])?;
    }
    Ok(())
}

fn same_entry(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        false
    }
}

/// Renames `from` to `to`, failing with `AlreadyExists` instead of replacing
/// whatever is at `to` (plain `rename` silently replaces an empty directory).
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let source = CString::new(from.as_os_str().as_bytes())?;
        let target = CString::new(to.as_os_str().as_bytes())?;
        // The kernel ABI, not glibc's >= 2.28 renameat2 symbol.
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                source.as_ptr(),
                libc::AT_FDCWD,
                target.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // Filesystems without no-replace support (some FUSE and network
        // mounts) fall back to a checked rename; the window is tiny and a
        // non-empty directory at `to` still makes rename fail.
        if !matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) {
            return Err(error);
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let source = CString::new(from.as_os_str().as_bytes())?;
        let target = CString::new(to.as_os_str().as_bytes())?;
        let result =
            unsafe { libc::renamex_np(source.as_ptr(), target.as_ptr(), libc::RENAME_EXCL) };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP)) {
            return Err(error);
        }
    }
    match fs::symlink_metadata(to) {
        Ok(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernels::files::testing;

    #[test]
    fn renamed_components_match_the_rust_rules() {
        let mut rng = testing::random(2);
        let names = ["a", "b", "ab", "abc", ".", "..", "", "photo.jpg"];
        let mut found = 0;
        for i in 0..60_000 {
            let mut random = |limit: usize| rand::Rng::random_range(&mut rng, 0..limit);
            let mut path = |count: usize| -> Vec<&str> {
                (0..count)
                    .map(|_| names[[3, names.len()][i % 2].min(random(64) % 8)])
                    .collect()
            };
            let old = path(i % 6);
            let mut new = if i % 5 == 0 { path(i % 4) } else { old.clone() };
            for _ in 0..random(3) {
                if !new.is_empty() {
                    let at = random(new.len());
                    new[at] = names[random(names.len())];
                }
            }
            let text = |parts: Vec<&str>| {
                let root = if i % 9 == 0 { "" } else { "/" };
                format!("{root}{}", parts.join("/"))
            };
            let (old, new) = (text(old), text(new));
            let result = testing::same(|| renamed_component(Path::new(&old), Path::new(&new)));
            found += usize::from(result.is_some());
            // The exact text matters too: the catalog compares paths by bytes.
            for to in ["/x", "/x/", "/", "", "x", "/x//y"] {
                let end = old.len().min(i % 13);
                let end = (0..=end)
                    .rev()
                    .find(|&end| old.is_char_boundary(end))
                    .unwrap();
                for from in [&old[..end], &new] {
                    testing::same(|| {
                        rebase(Path::new(&old), Path::new(from), Path::new(to))
                            .map(PathBuf::into_os_string)
                    });
                }
            }
        }
        assert!(found > 5000, "{found}");
        assert_eq!(
            testing::same(|| renamed_component(
                Path::new("/p/a/x/1.jpg"),
                Path::new("/p/ab/x/1.jpg")
            )),
            Some(("/p/a".into(), "/p/ab".into()))
        );
    }

    #[test]
    #[ignore = "compare the kernels with Rust using --release --ignored --nocapture"]
    fn benchmark_folder_kernels() {
        let old = Path::new("/home/me/Pictures/2026/2026-05-28 Harbour walk/Selects/IMG_1234.CR3");
        let new = Path::new("/home/me/Pictures/2026/2026-05-28 Harbour/Selects/IMG_1234.CR3");
        testing::time("rebase x1000", 500, || {
            for _ in 0..1000 {
                let from = Path::new("/home/me/Pictures/2026/2026-05-28 Harbour walk");
                std::hint::black_box(rebase(old, from, std::hint::black_box(new))).unwrap();
            }
        });
        testing::time("renamed component x1000", 500, || {
            for _ in 0..1000 {
                std::hint::black_box(renamed_component(old, std::hint::black_box(new))).unwrap();
            }
        });
    }

    use crate::model::{Flag, Photo};

    fn photo(path: &Path) -> Photo {
        Photo {
            path: path.into(),
            filename: path.file_name().unwrap().to_string_lossy().into(),
            folder: path.parent().unwrap().to_string_lossy().into(),
            size_bytes: 3,
            modified_at: 7,
            ..Default::default()
        }
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, Catalog) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let catalog = Catalog::open(&root.join("catalog.db")).unwrap();
        (dir, root, catalog)
    }

    #[test]
    fn names_are_trimmed_and_unsafe_ones_refused() {
        assert_eq!(
            validate_folder_name("  2026-11-27_Thanksgiving ").unwrap(),
            "2026-11-27_Thanksgiving"
        );
        assert_eq!(validate_folder_name("Café 🦃").unwrap(), "Café 🦃");
        for bad in ["", "   ", ".", "..", "a/b", "a:b", "a?b", "a\u{7}b", "a|b"] {
            assert!(validate_folder_name(bad).is_err(), "{bad:?}");
        }
        assert!(validate_folder_name(&"x".repeat(255)).is_ok());
        let long = validate_folder_name(&"é".repeat(128)).unwrap_err();
        assert!(long.contains("256 of 255"), "{long}");
    }

    #[test]
    fn rename_moves_the_folder_and_keeps_ids_decisions_and_pairs() {
        let (_dir, root, catalog) = fixture();
        let old = root.join("Photos/2026-11-27");
        fs::create_dir_all(old.join("Day 2")).unwrap();
        let raw = old.join("IMG_1.NEF");
        let jpeg = old.join("IMG_1.JPG");
        let nested = old.join("Day 2/IMG_2.JPG");
        // A sibling whose name extends the folder's must not move with it.
        let sibling = root.join("Photos/2026-11-27b/IMG_3.JPG");
        fs::create_dir_all(sibling.parent().unwrap()).unwrap();
        for path in [&raw, &jpeg, &nested, &sibling] {
            fs::write(path, b"abc").unwrap();
        }
        let mut pair = photo(&raw);
        pair.companion_path = Some(jpeg.clone());
        catalog
            .upsert_photos(&[pair, photo(&nested), photo(&sibling)])
            .unwrap();
        catalog.register_source(&old).unwrap();
        let ids: std::collections::HashMap<_, _> = catalog
            .photos()
            .unwrap()
            .into_iter()
            .map(|p| (p.path.clone(), p.id))
            .collect();
        catalog.set_rating(ids[&raw], 4).unwrap();
        catalog.set_flag(ids[&nested], Flag::Pick).unwrap();

        let renamed = catalog
            .rename_folder(&old, " 2026-11-27_Thanksgiving ")
            .unwrap();
        let new = root.join("Photos/2026-11-27_Thanksgiving");
        assert_eq!(
            renamed,
            FolderRename {
                from: old.clone(),
                to: new.clone(),
                photos: 2
            }
        );
        assert!(!old.exists() && new.join("Day 2/IMG_2.JPG").is_file());
        let photos = catalog.photos().unwrap();
        let by_id = |id| photos.iter().find(|p| p.id == id).unwrap();
        let moved = by_id(ids[&raw]);
        assert_eq!(moved.path, new.join("IMG_1.NEF"));
        assert_eq!(moved.folder, new.to_string_lossy());
        assert_eq!(moved.companion_path, Some(new.join("IMG_1.JPG")));
        assert_eq!(moved.rating, 4);
        let deep = by_id(ids[&nested]);
        assert_eq!(deep.path, new.join("Day 2/IMG_2.JPG"));
        assert_eq!(deep.folder, new.join("Day 2").to_string_lossy());
        assert_eq!(deep.flag, Flag::Pick);
        assert_eq!(by_id(ids[&sibling]).path, sibling);
        let sources: Vec<String> = catalog
            .connection
            .lock()
            .unwrap()
            .prepare("SELECT path FROM sources")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(sources, [new.to_string_lossy().into_owned()]);

        // Undo is the same operation in reverse.
        let back = catalog.rename_folder(&new, "2026-11-27").unwrap();
        assert_eq!((back.to.as_path(), back.photos), (old.as_path(), 2));
        assert_eq!(catalog.photos().unwrap().len(), 3);
        assert!(raw.is_file());
    }

    #[test]
    fn collisions_and_missing_folders_change_nothing() {
        let (_dir, root, catalog) = fixture();
        let old = root.join("a");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("1.jpg"), b"abc").unwrap();
        catalog.upsert_photos(&[photo(&old.join("1.jpg"))]).unwrap();
        // An empty directory would be silently replaced by rename(2).
        fs::create_dir(root.join("empty")).unwrap();
        fs::write(root.join("file"), b"x").unwrap();
        for taken in ["empty", "file"] {
            let error = catalog.rename_folder(&old, taken).unwrap_err().to_string();
            assert!(error.contains("already exists"), "{error}");
        }
        assert!(catalog.rename_folder(&old, "x/y").is_err());
        assert!(catalog.rename_folder(&root.join("gone"), "z").is_err());
        assert!(old.join("1.jpg").is_file());
        assert_eq!(catalog.photos().unwrap()[0].path, old.join("1.jpg"));
        // Unchanged names are a no-op, not a collision with itself.
        assert_eq!(catalog.rename_folder(&old, "a").unwrap().photos, 0);
    }

    #[test]
    fn stale_records_at_the_new_name_are_retired() {
        let (_dir, root, catalog) = fixture();
        let old = root.join("a");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("1.jpg"), b"abc").unwrap();
        // The catalog remembers a folder "b" that was deleted outside the app.
        catalog
            .upsert_photos(&[photo(&old.join("1.jpg")), photo(&root.join("b/1.jpg"))])
            .unwrap();
        let renamed = catalog.rename_folder(&old, "b").unwrap();
        assert_eq!(renamed.photos, 1);
        let photos = catalog.photos().unwrap();
        assert_eq!(photos.len(), 1);
        assert_eq!(photos[0].path, root.join("b/1.jpg"));
    }

    #[test]
    fn reindexing_a_folder_renamed_outside_keeps_its_records() {
        let (_dir, root, catalog) = fixture();
        let old = root.join("Shoots/2026-10-25");
        fs::create_dir_all(old.join("raw")).unwrap();
        fs::create_dir_all(root.join("Elsewhere")).unwrap();
        for path in [old.join("a.jpg"), old.join("raw/b.jpg"), old.join("c.jpg")] {
            fs::write(path, b"abc").unwrap();
        }
        catalog
            .upsert_photos(&[
                photo(&old.join("a.jpg")),
                photo(&old.join("raw/b.jpg")),
                photo(&old.join("c.jpg")),
            ])
            .unwrap();
        let before = catalog.photos().unwrap();
        let id_at = |path: PathBuf| before.iter().find(|p| p.path == path).unwrap().id;
        let (a_id, b_id) = (id_at(old.join("a.jpg")), id_at(old.join("raw/b.jpg")));
        catalog.set_rating(a_id, 5).unwrap();
        // Renamed in a file manager, then one file moved to another folder.
        let new = root.join("Shoots/2026-10-25 Hike");
        fs::rename(&old, &new).unwrap();
        fs::rename(new.join("c.jpg"), root.join("Elsewhere/c.jpg")).unwrap();
        catalog
            .upsert_photos(&[
                photo(&new.join("a.jpg")),
                photo(&new.join("raw/b.jpg")),
                photo(&root.join("Elsewhere/c.jpg")),
            ])
            .unwrap();
        let after = catalog.photos().unwrap();
        let find = |path: &Path| after.iter().find(|p| p.path == path).unwrap();
        let a = find(&new.join("a.jpg"));
        assert_eq!((a.id, a.rating), (a_id, 5));
        assert_eq!(a.folder, new.to_string_lossy());
        assert_eq!(find(&new.join("raw/b.jpg")).id, b_id);
        // Not a folder rename: a new record beside the stale one.
        assert!(
            !before
                .iter()
                .any(|p| p.id == find(&root.join("Elsewhere/c.jpg")).id)
        );
        assert_eq!(after.len(), 4);
    }

    #[test]
    fn rename_lookup_uses_the_path_even_when_metadata_is_stale() {
        let (_dir, root, catalog) = fixture();
        let name = "a\"[🍂]\\'雪.jpg";
        let old = root.join("Trip").join(name);
        let new = root.join("Travel").join(name);
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::write(&old, b"abc").unwrap();
        let mut original = photo(&old);
        original.filename.clear();
        catalog.upsert_photos(&[original]).unwrap();
        let id = catalog.photos().unwrap()[0].id;
        catalog.set_rating(id, 4).unwrap();
        let batch = (0..1024)
            .map(|n| photo(&root.join(format!("Trip/{n}.jpg"))))
            .collect::<Vec<_>>();
        catalog.upsert_photos(&batch).unwrap();
        {
            let db = catalog.connection.lock().unwrap();
            let mut query = db.prepare(&RENAME_CANDIDATES).unwrap();
            let ids = query
                .query_map(params![3, 7, name], |row| row.get::<_, i64>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(ids, [id]);
            // Detect a scan of all same-size, same-time candidates regardless
            // of the query planner's human-readable EXPLAIN wording.
            assert!(query.get_status(rusqlite::StatementStatus::VmStep) < 1024);
        }
        fs::rename(old.parent().unwrap(), new.parent().unwrap()).unwrap();
        catalog.upsert_photos(&[photo(&new)]).unwrap();
        let moved = catalog
            .photos()
            .unwrap()
            .into_iter()
            .find(|p| p.path == new)
            .unwrap();
        assert_eq!((moved.id, moved.rating), (id, 4));
    }

    #[test]
    fn ambiguous_rename_candidates_never_inherit_decisions() {
        let (_dir, root, catalog) = fixture();
        for folder in ["a", "b"] {
            fs::create_dir(root.join(folder)).unwrap();
            catalog
                .upsert_photos(&[photo(&root.join(folder).join("1.jpg"))])
                .unwrap();
        }
        for p in catalog.photos().unwrap() {
            catalog.set_rating(p.id, 5).unwrap();
            let folder = p.path.parent().unwrap();
            fs::rename(folder, root.join(format!("archive-{}", p.id))).unwrap();
        }
        let new = root.join("c/1.jpg");
        catalog.upsert_photos(&[photo(&new)]).unwrap();
        let after = catalog.photos().unwrap();
        assert_eq!(after.len(), 3);
        assert_eq!(after.iter().find(|p| p.path == new).unwrap().rating, 0);
    }

    #[test]
    fn only_a_single_renamed_component_explains_a_move() {
        let pair = |a: &str, b: &str| renamed_component(Path::new(a), Path::new(b));
        assert_eq!(
            pair("/p/a/x/1.jpg", "/p/b/x/1.jpg"),
            Some(("/p/a".into(), "/p/b".into()))
        );
        assert_eq!(
            pair("/p/a/1.jpg", "/q/a/1.jpg"),
            Some(("/p".into(), "/q".into()))
        );
        assert_eq!(pair("/p/a/1.jpg", "/p/a/2.jpg"), None);
        assert_eq!(pair("/p/a/1.jpg", "/p/b/c/1.jpg"), None);
        assert_eq!(pair("/media/card/1.jpg", "/home/me/Pictures/1.jpg"), None);
    }

    #[test]
    fn rebase_only_matches_whole_components() {
        let (from, to) = (Path::new("/p/2026"), Path::new("/p/2026 trip"));
        assert_eq!(rebase(Path::new("/p/2026"), from, to).unwrap(), to);
        assert_eq!(
            rebase_str("/p/2026/a/b.jpg", from, to).unwrap(),
            "/p/2026 trip/a/b.jpg"
        );
        assert!(rebase(Path::new("/p/20261/x"), from, to).is_none());
    }
}
