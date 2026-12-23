//! The duplicate scanner proves byte equality. A cleanup also needs to prove
//! that those files are still present, distinct, and safe to separate.
use super::{CHUNK, Candidate, Source, fingerprint};
use crate::{
    deletion::{DeletionFile, DeletionPlan},
    kernels::files::{self as kernel, EditRole},
    model::{Photo, PhotoDecision},
    sidecar,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

#[derive(Debug, Default)]
struct Evidence {
    groups: Vec<Vec<i64>>,
    identities: HashMap<i64, blake3::Hash>,
    hashes: HashMap<i64, Vec<blake3::Hash>>,
}

/// Only completed, in-process scans supply evidence. Retain compact identities
/// for duplicate members, not all catalog photos or their metadata.
#[derive(Clone, Debug, Default)]
pub struct CleanupProof(Arc<Evidence>);

fn identity(sources: &[Source]) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    for source in sources {
        for bytes in [
            source.path.as_os_str().as_encoded_bytes(),
            source.fingerprint.as_bytes(),
        ] {
            hash.update(&(bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
    }
    hash.finalize()
}

impl CleanupProof {
    pub fn groups(&self) -> &[Vec<i64>] {
        &self.0.groups
    }
    pub(super) fn photo_count(&self) -> usize {
        self.0.identities.len()
    }

    pub(super) fn record(
        &mut self,
        candidates: Vec<Candidate>,
        digests: Vec<String>,
    ) -> Result<&[i64]> {
        let data = Arc::get_mut(&mut self.0).context("Duplicate results already published")?;
        let mut group = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            group.push(candidate.id);
            data.identities
                .insert(candidate.id, identity(&candidate.sources));
        }
        let hashes = digests
            .into_iter()
            .map(blake3::Hash::from_hex)
            .collect::<std::result::Result<_, _>>()?;
        data.hashes.insert(group[0], hashes);
        data.groups.push(group);
        Ok(data.groups.last().unwrap())
    }

    pub(super) fn sort(&mut self) {
        Arc::get_mut(&mut self.0)
            .unwrap()
            .groups
            .sort_unstable_by_key(|g| g[0]);
    }
}

/// The approval snapshot for either restorable catalog Trash or system Trash.
#[derive(Clone, Debug)]
pub struct CleanupPlan {
    plan: DeletionPlan,
    skipped_sidecars: usize,
}
impl CleanupPlan {
    pub fn discard_ids(&self) -> Vec<i64> {
        self.plan.photo_ids.clone()
    }
    /// Number of extra photos kept for safety, not the number of files.
    pub fn skipped_count(&self) -> usize {
        self.skipped_sidecars
    }
    pub fn skipped_sidecars(&self) -> usize {
        self.skipped_sidecars
    }
    pub fn validate(&self) -> Result<()> {
        self.plan.validate_cleanup()
    }
    pub fn into_system_trash(self) -> DeletionPlan {
        self.plan
    }
}

/// Recheck supplied groups by reading every media member. The first photo in
/// each group is the keeper. Use the proof variant for an existing native scan
/// so replacements of *all* members since that scan are detected too.
pub fn prepare_cleanup(groups: Vec<Vec<Photo>>) -> Result<CleanupPlan> {
    prepare(groups, None)
}

/// Plan only the complete set of matches the user reviewed. Reordering inside
/// a group is allowed so a selected keeper can come first.
pub fn prepare_cleanup_for_scan(
    groups: Vec<Vec<Photo>>,
    proof: CleanupProof,
) -> Result<CleanupPlan> {
    let mut ids: Vec<_> = groups
        .iter()
        .map(|group| {
            let mut ids: Vec<_> = group.iter().map(|p| p.id).collect();
            ids.sort_unstable();
            ids
        })
        .collect();
    ids.sort_unstable_by_key(|group| group.first().copied());
    ensure!(
        !ids.is_empty() && ids == proof.groups(),
        "Duplicate results changed. Scan again."
    );
    prepare(groups, Some(&proof.0))
}

/// Recheck the opened handle and the pathname around every full read.
fn digest(source: &Source, buffer: &mut [u8]) -> Result<blake3::Hash> {
    let mut file = source.open()?;
    let mut hash = blake3::Hasher::new();
    let mut remaining = source.size;
    while remaining > 0 {
        let len = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..len])?;
        hash.update(&buffer[..len]);
        remaining -= len as u64;
    }
    ensure!(
        fingerprint(&file.metadata()?)? == source.fingerprint,
        "File changed while checking duplicates: {}",
        source.path.display()
    );
    source.validate()?;
    Ok(hash.finalize())
}

fn precise_identity(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.ctime_nsec() % 1_000_000 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

/// Coarse timestamps can hide same-size rewrites between planning and
/// confirmation. Only those files need another content read.
pub(crate) fn confirmation_digest(path: &Path) -> Result<blake3::Hash> {
    digest(&Source::read(path)?, &mut [0; 32 * 1024])
}

fn media(photo: &Photo) -> impl Iterator<Item = (&Path, u64, i64)> {
    std::iter::once((photo.path.as_path(), photo.size_bytes, photo.modified_at)).chain(
        photo.companion_path.as_deref().map(|path| {
            (
                path,
                photo.companion_size_bytes,
                photo.companion_modified_at,
            )
        }),
    )
}

fn prepare(groups: Vec<Vec<Photo>>, proof: Option<&Evidence>) -> Result<CleanupPlan> {
    ensure!(!groups.is_empty(), "No exact duplicates to clean up");
    let mut photos = Vec::new();
    let mut keep_for = HashMap::new();
    let mut ids = HashSet::new();
    let mut paths = HashSet::new();
    let mut buffer = vec![0; CHUNK];
    let mut checked = Vec::new();
    let mut coarse = HashMap::new();
    for group in groups {
        ensure!(
            group.len() >= 2,
            "Each duplicate group needs a keeper and a copy"
        );
        let keeper = group[0].id;
        let first = group.iter().map(|p| p.id).min().unwrap();
        let mut hashes = proof
            .map(|data| {
                data.hashes
                    .get(&first)
                    .context("Missing duplicate scan digest")
            })
            .transpose()?
            .cloned();
        for photo in group {
            photo.require_local("Duplicate cleanup")?;
            ensure!(
                !photo.trashed && photo.id > 0 && ids.insert(photo.id),
                "Invalid, trashed or repeated duplicate photo ID {}",
                photo.id
            );
            let mut sources = Vec::with_capacity(2);
            let mut reliable = true;
            for (path, size, modified) in media(&photo) {
                ensure!(
                    path.is_absolute()
                        && paths.insert(path.to_owned())
                        && path.canonicalize()? == path,
                    "Duplicate paths overlap or contain a symbolic link: {}",
                    path.display()
                );
                let metadata = fs::symlink_metadata(path)?;
                ensure!(
                    metadata.is_file(),
                    "Not a regular duplicate file: {}",
                    path.display()
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(
                        metadata.nlink() == 1,
                        "Hard-linked duplicate: {}",
                        path.display()
                    );
                }
                reliable &= precise_identity(&metadata);
                let time = metadata
                    .modified()?
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |v| v.as_millis() as i64);
                ensure!(
                    (size == 0 || size == metadata.len()) && (modified == 0 || modified == time),
                    "Catalog file changed. Scan again: {}",
                    path.display()
                );
                sources.push(Source {
                    path: path.to_owned(),
                    size: metadata.len(),
                    fingerprint: fingerprint(&metadata)?,
                });
            }
            if let Some(proof) = proof {
                ensure!(
                    proof.identities.get(&photo.id) == Some(&identity(&sources)),
                    "Duplicate file changed since the scan: {}",
                    photo.path.display()
                );
            }
            if proof.is_none() || !reliable {
                let actual = sources
                    .iter()
                    .map(|s| digest(s, &mut buffer))
                    .collect::<Result<Vec<_>>>()?;
                ensure!(
                    hashes.get_or_insert_with(|| actual.clone()) == &actual,
                    "Duplicate files no longer match. Scan again."
                );
                if !reliable {
                    coarse.extend(sources.iter().map(|s| s.path.clone()).zip(actual));
                }
            }
            if photo.id != keeper {
                keep_for.insert(photo.id, keeper);
            }
            checked.extend(sources);
            photos.push(photo);
        }
    }
    let mut unknown_edits = HashSet::new();
    let mut plan = DeletionPlan::prepare_duplicates(&photos, &mut unknown_edits)?;
    for file in &mut plan.files {
        file.confirmation_hash =
            if file.kind == "sidecar" && !precise_identity(&fs::symlink_metadata(&file.path)?) {
                Some(digest(&Source::read(&file.path)?, &mut buffer)?)
            } else {
                coarse.remove(&file.path)
            };
    }
    // Never accept a replacement in the gap between comparison and freezing.
    for source in checked {
        source.validate()?;
    }
    let count = keep_for.len();
    keep_for.retain(|id, _| !unknown_edits.contains(id));
    protect_edits(&photos, &plan, &mut keep_for, &mut buffer)?;
    let skipped_sidecars = count - keep_for.len();
    ensure!(
        !keep_for.is_empty(),
        "All {skipped_sidecars} duplicate copies have separate edits or sidecars. Review them individually."
    );
    Ok(CleanupPlan {
        plan: plan.protect_keepers(keep_for)?,
        skipped_sidecars,
    })
}

/// Distinguish stem XMP from extension-style edits on the RAW or JPEG.
/// A matching file with the wrong role is not a retained copy of that edit.
#[derive(PartialEq, Eq, Hash)]
struct Role {
    member: usize,
    extension_style: bool,
    extension: Vec<u8>,
}
fn role(photo: &Photo, path: &Path) -> Option<Role> {
    let stem = path.file_stem()?.as_encoded_bytes();
    for (member, (media, _, _)) in media(photo).enumerate() {
        if media.parent() != path.parent() {
            continue;
        }
        for (extension_style, name) in [(false, media.file_stem()), (true, media.file_name())] {
            if stem.eq_ignore_ascii_case(name?.as_encoded_bytes()) {
                return Some(Role {
                    member,
                    extension_style,
                    extension: path.extension()?.as_encoded_bytes().to_ascii_lowercase(),
                });
            }
        }
    }
    None
}

/// A case-insensitive volume can resolve the preferred .xmp path to the
/// directory's .XMP entry. Never equate two distinct files by spelling alone.
fn same_sidecar(located: &Path, metadata: &fs::Metadata, entry: &Path) -> bool {
    if located == entry {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.nlink() == 1
            && fs::symlink_metadata(entry).is_ok_and(|other| {
                other.is_file() && metadata.dev() == other.dev() && metadata.ino() == other.ino()
            })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

fn decision_only(photo: &Photo, path: &Path) -> Result<bool> {
    if !sidecar::is_sidecar_name(path) {
        return Ok(false);
    }
    let Some(preferred) = sidecar::sidecar_path(&photo.path) else {
        return Ok(false);
    };
    let (located, metadata) = sidecar::locate_with_metadata(&preferred);
    let Some(metadata) = metadata else {
        return Ok(false);
    };
    if !metadata.is_file() || !same_sidecar(&located, &metadata, path) {
        return Ok(false);
    }
    // CreatorTool alone is not proof. Third-party changes, even one added
    // attribute, must be preserved just like an unrelated editor's XMP.
    let expected = sidecar::render(&PhotoDecision::from(photo));
    Ok(metadata.len() == expected.len() as u64
        && crate::fsutil::read_bounded(path, expected.len())? == expected.as_bytes())
}

/// How each edit relates to the keeper of each of its photos: one answer per
/// photo of every edit. Does not look at the disk.
fn edit_roles(
    photos: &[Photo],
    by_id: &HashMap<i64, usize>,
    edits: &[&DeletionFile],
    shared: &[PathBuf],
    keep_for: &HashMap<i64, i64>,
) -> Vec<EditRole> {
    // The file stays with a retained sibling; protect_keepers also removes it
    // from the eventual system Trash operations.
    let is_shared = |file: &DeletionFile| shared.binary_search(&file.path).is_ok();
    if kernel::available() {
        let mut lists = kernel::CleanupLists::default();
        for photo in photos {
            let keeper = keep_for.get(&photo.id).map(|id| by_id[id]);
            lists.photo(&photo.path, photo.companion_path.as_deref(), keeper);
        }
        for file in edits {
            let owners = file.photo_ids.iter().map(|id| by_id[id]);
            lists.edit(&file.path, is_shared(file), owners);
        }
        if let Some(roles) = kernel::cleanup_roles(&lists) {
            return roles;
        }
    }
    let mut retained = HashMap::<(i64, Role), Option<usize>>::new();
    for (index, file) in edits.iter().enumerate() {
        for id in &file.photo_ids {
            if !keep_for.contains_key(id)
                && let Some(role) = role(&photos[by_id[id]], &file.path)
            {
                retained
                    .entry((*id, role))
                    .and_modify(|f| *f = None)
                    .or_insert(Some(index));
            }
        }
    }
    let mut roles = Vec::new();
    for file in edits {
        let stays = file.photo_ids.iter().any(|id| !keep_for.contains_key(id)) || is_shared(file);
        roles.extend(file.photo_ids.iter().map(|id| {
            if stays {
                return EditRole::Stays;
            }
            role(&photos[by_id[id]], &file.path)
                .and_then(|role| retained.get(&(keep_for[id], role)).copied().flatten())
                .map_or(EditRole::Alone, EditRole::Counterpart)
        }));
    }
    roles
}

fn protect_edits(
    photos: &[Photo],
    plan: &DeletionPlan,
    keep_for: &mut HashMap<i64, i64>,
    buffer: &mut [u8],
) -> Result<()> {
    let edits: Vec<_> = plan
        .files
        .iter()
        .filter(|file| file.kind == "sidecar")
        .collect();
    if edits.is_empty() {
        return Ok(());
    }
    let by_id: HashMap<_, _> = photos.iter().enumerate().map(|(i, p)| (p.id, i)).collect();
    let shared = &plan.preserved_shared_sidecars;
    let mut roles = edit_roles(photos, &by_id, &edits, shared, keep_for).into_iter();
    let mut hashes = HashMap::<&Path, blake3::Hash>::new();
    let mut unsafe_ids = HashSet::new();
    for file in &edits {
        let mut hash = None;
        for id in &file.photo_ids {
            let role = roles.next().context("Missing role of a sidecar")?;
            if role == EditRole::Stays || decision_only(&photos[by_id[id]], &file.path)? {
                continue;
            }
            let EditRole::Counterpart(other) = role else {
                unsafe_ids.insert(*id);
                continue;
            };
            let other = edits[other];
            let expected = match hashes.entry(&other.path) {
                std::collections::hash_map::Entry::Occupied(e) => *e.get(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    *e.insert(digest(&Source::read(&other.path)?, buffer)?)
                }
            };
            let actual = match hash {
                Some(hash) => hash,
                None => *hash.insert(digest(&Source::read(&file.path)?, buffer)?),
            };
            if actual != expected {
                unsafe_ids.insert(*id);
            }
        }
    }
    keep_for.retain(|id, _| !unsafe_ids.contains(id));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernels::files::testing;
    use crate::model::{ColorLabel, Flag};

    /// Photos in groups of three with one keeper each, and every sidecar they
    /// can have in some spelling.
    fn edit_fixture(
        rng: &mut rand::rngs::StdRng,
        dir: &Path,
        groups: usize,
    ) -> (Vec<Photo>, HashMap<i64, i64>) {
        use rand::{Rng, seq::IndexedRandom};
        let mut photos = Vec::new();
        let mut keep_for = HashMap::new();
        for id in 1..=groups as i64 * 3 {
            let folder = dir.join(["a", "b"].choose(rng).unwrap());
            fs::create_dir_all(&folder).unwrap();
            let stem = format!("{}{}", ["IMG", "img", "é.x"].choose(rng).unwrap(), id / 2);
            let path = folder.join(format!("{stem}.CR3"));
            fs::write(&path, b"raw").unwrap();
            let mut photo = Photo {
                id,
                path,
                ..Default::default()
            };
            let mut names = vec![stem.clone(), format!("{stem}.CR3"), format!("{stem}.cr3")];
            if rng.random() {
                let companion = folder.join(format!("{stem}.JPG"));
                fs::write(&companion, b"jpeg").unwrap();
                photo.companion_path = Some(companion);
                names.push(format!("{stem}.jpg"));
            }
            for name in names {
                for ending in ["xmp", "XMP", "aae"] {
                    if rng.random_bool(0.3) {
                        fs::write(folder.join(format!("{name}.{ending}")), b"edit").unwrap();
                    }
                }
            }
            photos.push(photo);
            let keeper = (id - 1) / 3 * 3 + 1;
            if id != keeper {
                keep_for.insert(id, keeper);
            }
        }
        (photos, keep_for)
    }
    fn roles_of(
        photos: &[Photo],
        plan: &DeletionPlan,
        keep_for: &HashMap<i64, i64>,
    ) -> Vec<EditRole> {
        let edits: Vec<_> = plan.files.iter().filter(|f| f.kind == "sidecar").collect();
        let by_id = photos.iter().enumerate().map(|(i, p)| (p.id, i)).collect();
        edit_roles(
            photos,
            &by_id,
            &edits,
            &plan.preserved_shared_sidecars,
            keep_for,
        )
    }

    #[test]
    fn edit_roles_match_the_rust_rules() {
        let mut rng = testing::random(12);
        let mut seen = HashMap::new();
        for _ in 0..60 {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().canonicalize().unwrap();
            let (photos, keep_for) = edit_fixture(&mut rng, &dir, 6);
            let plan = DeletionPlan::prepare_duplicates(&photos, &mut HashSet::new()).unwrap();
            for role in testing::same(|| roles_of(&photos, &plan, &keep_for)) {
                *seen.entry(std::mem::discriminant(&role)).or_insert(0) += 1;
            }
        }
        assert!(
            seen.len() == 3 && seen.values().all(|&n| n > 20),
            "{seen:?}"
        );
    }

    #[test]
    #[ignore = "compare the kernel with Rust using --release --ignored --nocapture"]
    fn benchmark_edit_roles() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().canonicalize().unwrap();
        for groups in [2, 400] {
            let (photos, keep_for) = edit_fixture(
                &mut testing::random(4),
                &dir.join(groups.to_string()),
                groups,
            );
            let plan = DeletionPlan::prepare_duplicates(&photos, &mut HashSet::new()).unwrap();
            let answers = roles_of(&photos, &plan, &keep_for).len();
            testing::time(
                &format!("roles of {answers} edits of {} photos", photos.len()),
                300,
                || roles_of(&photos, &plan, &keep_for),
            );
        }
    }

    fn photo(dir: &Path, id: i64, name: &str, bytes: &[u8]) -> Photo {
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        Photo {
            id,
            path,
            ..Default::default()
        }
    }

    #[cfg(unix)]
    #[test]
    fn case_insensitive_xmp_lookup_requires_one_physical_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let lower = root.join("frame.xmp");
        let upper = root.join("frame.XMP");
        fs::write(&upper, b"metadata").unwrap();
        // Model a lookup which returns the lowercase spelling and the
        // uppercase entry's metadata, even on case-sensitive CI machines.
        assert!(same_sidecar(&lower, &fs::metadata(&upper).unwrap(), &upper));
        if lower.try_exists().unwrap() {
            assert!(same_sidecar(&lower, &fs::metadata(&lower).unwrap(), &upper));
        } else {
            fs::write(&lower, b"metadata").unwrap();
            assert!(!same_sidecar(
                &lower,
                &fs::metadata(&lower).unwrap(),
                &upper
            ));
            fs::remove_file(&lower).unwrap();
            fs::hard_link(&upper, &lower).unwrap();
            assert!(!same_sidecar(
                &lower,
                &fs::metadata(&lower).unwrap(),
                &upper
            ));
        }
    }

    #[test]
    fn only_exact_decision_xmp_and_identical_keeper_edits_are_discardable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut photos: Vec<_> = (1..=9)
            .map(|id| photo(&root, id, &format!("{id}.ORF"), b"same raw"))
            .collect();
        for p in &mut photos[1..=3] {
            p.rating = 4;
            p.flag = Flag::Reject;
            p.label = ColorLabel::Blue;
        }
        let canonical = sidecar::render(&PhotoDecision::from(&photos[1]));
        fs::write(root.join("2.XMP"), &canonical).unwrap();
        fs::write(
            root.join("3.xmp"),
            canonical.replace("rdf:about=", "crs:Exposure=\"1\" rdf:about="),
        )
        .unwrap();
        fs::write(root.join("4.xmp"), canonical.replace("Blue", "Green")).unwrap();
        fs::write(root.join("5.ORF.pp3"), b"local RawTherapee edits").unwrap();
        fs::write(root.join("6.dop"), b"local DxO edits").unwrap();
        fs::write(root.join("7.AAE"), b"unmatched").unwrap();
        fs::write(root.join("8.ORF.xmp"), b"identical private edits").unwrap();
        fs::write(root.join("1.ORF.XMP"), b"identical private edits").unwrap();
        fs::write(root.join("9.xmp"), b"identical private edits").unwrap();
        let plan = prepare_cleanup(vec![photos]).unwrap();
        assert_eq!(plan.discard_ids(), [2, 8]);
        assert_eq!(plan.skipped_sidecars(), 6);
        let trash = plan.into_system_trash();
        let files: HashSet<_> = trash.files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(
            files,
            ["2.ORF", "2.XMP", "8.ORF", "8.ORF.xmp"]
                .map(|p| root.join(p))
                .into()
        );
        fs::write(root.join("1.ORF.XMP"), b"keeper edit was changed").unwrap();
        assert!(trash.validate_cleanup().is_err());
    }

    #[test]
    fn shared_stem_edits_remain_with_the_keeper_and_new_edits_cancel_approval() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let keeper = photo(&root, 1, "frame.ORF", b"same");
        let extra = photo(&root, 2, "frame.NEF", b"same");
        let shared = root.join("frame.xmp");
        fs::write(&shared, b"shared development edits").unwrap();
        let cleanup = prepare_cleanup(vec![vec![keeper, extra.clone()]]).unwrap();
        let trash = cleanup.clone().into_system_trash();
        assert_eq!(trash.preserved_shared_sidecars, [shared]);
        assert_eq!(trash.files.len(), 1);
        assert_eq!(trash.files[0].path, extra.path);
        fs::write(root.join("frame.NEF.xmp"), b"new unique edits").unwrap();
        assert!(cleanup.validate().is_err());
    }

    #[test]
    fn requires_distinct_local_groups_and_equal_companions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut a = photo(&root, 1, "first.ORF", b"same");
        let mut b = photo(&root, 2, "second.ORF", b"same");
        assert!(prepare_cleanup(Vec::new()).is_err());
        assert!(prepare_cleanup(vec![vec![a.clone()]]).is_err());
        assert!(prepare_cleanup(vec![vec![a.clone(), a.clone()]]).is_err());
        let mut overlapping = b.clone();
        overlapping.path.clone_from(&a.path);
        assert!(prepare_cleanup(vec![vec![a.clone(), overlapping]]).is_err());
        let mut in_trash = b.clone();
        in_trash.trashed = true;
        assert!(prepare_cleanup(vec![vec![a.clone(), in_trash]]).is_err());
        let jpeg_a = root.join("first.JPG");
        let jpeg_b = root.join("second.JPG");
        fs::write(&jpeg_a, b"JPEG 1").unwrap();
        fs::write(&jpeg_b, b"JPEG 2").unwrap();
        a.companion_path = Some(jpeg_a);
        assert!(prepare_cleanup(vec![vec![a.clone(), b.clone()]]).is_err());
        b.companion_path = Some(jpeg_b.clone());
        assert!(prepare_cleanup(vec![vec![a.clone(), b.clone()]]).is_err());
        fs::write(&jpeg_b, b"JPEG 1").unwrap();
        let plan = prepare_cleanup(vec![vec![a, b]]).unwrap();
        assert_eq!(plan.discard_ids(), [2]);
        fs::remove_file(jpeg_b).unwrap();
        assert!(plan.validate().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_hardlinks_directory_aliases_and_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let a = photo(&root, 1, "a.jpg", b"bytes");
        let b = photo(&root, 2, "b.jpg", b"bytes");
        let alias = root.join("alias");
        symlink(&root, &alias).unwrap();
        let mut linked = b.clone();
        linked.path = alias.join("b.jpg");
        assert!(prepare_cleanup(vec![vec![a.clone(), linked]]).is_err());
        fs::remove_file(&b.path).unwrap();
        symlink(&a.path, &b.path).unwrap();
        assert!(prepare_cleanup(vec![vec![a.clone(), b.clone()]]).is_err());
        fs::remove_file(&b.path).unwrap();
        fs::hard_link(&a.path, &b.path).unwrap();
        assert!(prepare_cleanup(vec![vec![a, b]]).is_err());
    }
}
