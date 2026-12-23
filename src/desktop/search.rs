//! Photo and folder results in the command palette (CAT-06): Ctrl/Cmd+K
//! finds commands, filenames and folders; Ctrl/Cmd+F opens it for photos only.
use super::*;
use std::collections::{BinaryHeap, HashMap};

/// Rows per result group in the mixed palette.
const GROUP_ROWS: usize = 8;
/// Rows in photo-search mode (Ctrl/Cmd+F), which shows nothing else.
const PHOTO_MODE_ROWS: usize = 50;

/// Look for either ASCII case of the first byte before comparing the rest.
/// The offset tells us whether this is a prefix without scanning it again.
fn find_folded(haystack: &str, needle: &[u8]) -> Option<usize> {
    let Some((&first, rest)) = needle.split_first() else {
        return Some(0);
    };
    let lower = first.to_ascii_lowercase();
    let upper = first.to_ascii_uppercase();
    let bytes = haystack.as_bytes();
    let end = bytes.len().checked_sub(rest.len())?;
    let mut i = 0;
    while i < end {
        let byte = bytes[i];
        if (byte == lower || byte == upper)
            && bytes[i + 1..i + needle.len()].eq_ignore_ascii_case(rest)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn starts_folded(haystack: &str, needle: &[u8]) -> bool {
    haystack
        .as_bytes()
        .get(..needle.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(needle))
}

/// Keep only the best rows, with the worst retained key at the heap's head.
/// Count every match, including the ones hidden by the limit.
fn best_matches<T: Ord>(matches: impl Iterator<Item = T>, limit: usize) -> (Vec<T>, usize) {
    let mut best = BinaryHeap::with_capacity(limit);
    let mut total = 0;
    for rank in matches {
        total += 1;
        if best.len() < limit {
            best.push(rank);
        } else if let Some(mut worst) = best.peek_mut()
            && rank < *worst
        {
            *worst = rank;
        }
    }
    (best.into_sorted_vec(), total)
}

fn photo_rank(photo: &Photo, i: usize, needle: &[u8]) -> Option<(bool, usize, usize)> {
    if photo.trashed {
        return None;
    }
    let offset = find_folded(&photo.filename, needle)?;
    // The catalog position breaks ties, including ties at the cutoff.
    Some((offset != 0, photo.filename.len(), i))
}

fn photo_matches(
    photos: &[Photo],
    needle: &[u8],
    limit: usize,
) -> (Vec<(bool, usize, usize)>, usize) {
    let matches = photos
        .iter()
        .enumerate()
        .filter_map(|(i, photo)| photo_rank(photo, i, needle));
    best_matches(matches, limit)
}

/// Kept with the palette cache, which resets on catalog and trash changes.
/// Extending a substring can only narrow its matches. Reuse the previous
/// positions only when no results were hidden by the row limit.
#[derive(Default)]
pub(super) struct CompleteMatches {
    needle: Vec<u8>,
    indices: Vec<usize>,
    /// The filenames joined, and where each ends; empty for photos in Trash.
    names: Vec<u8>,
    ends: Vec<u32>,
}

impl CompleteMatches {
    fn clear(&mut self) {
        self.needle.clear();
        self.indices.clear();
    }

    /// [`photo_matches`] over the joined filenames.
    fn search_names(
        &mut self,
        photos: &[Photo],
        needle: &[u8],
        limit: usize,
    ) -> Option<(Vec<(bool, usize, usize)>, usize)> {
        if self.ends.len() != photos.len() {
            // One letter is found before the names are joined.
            if needle.len() < 2 || !shadowroom::kernels::available() {
                return None;
            }
            self.names.clear();
            self.ends.clear();
            self.ends.reserve_exact(photos.len());
            for photo in photos {
                if !photo.trashed {
                    self.names.extend_from_slice(photo.filename.as_bytes());
                }
                self.ends.push(u32::try_from(self.names.len()).ok()?);
            }
        }
        shadowroom::kernels::desktop::search_names(&self.names, &self.ends, needle, limit)
    }

    fn search(
        &mut self,
        photos: &[Photo],
        needle: &[u8],
        limit: usize,
    ) -> (Vec<(bool, usize, usize)>, usize) {
        let result = if !self.needle.is_empty() && needle.starts_with(&self.needle) {
            best_matches(
                self.indices
                    .iter()
                    .filter_map(|&i| photo_rank(photos.get(i)?, i, needle)),
                limit,
            )
        } else {
            self.search_names(photos, needle, limit)
                .unwrap_or_else(|| photo_matches(photos, needle, limit))
        };
        self.clear();
        if result.0.len() == result.1 {
            self.needle.extend_from_slice(needle);
            self.indices.extend(result.0.iter().map(|m| m.2));
        }
        result
    }
}

/// The end of a row's description when its local folder shares its name with
/// another folder: the fewest parents that tell them apart (" · in Card A", or
/// " · in Card A/DCIM" when the direct parents match too). Otherwise empty.
/// Takes only the rows shown, so a query costs one pass over the folders.
fn parent_hints<'a>(
    folders: &'a [folder_tree::FolderNode],
    scopes: impl Iterator<Item = &'a str> + Clone,
) -> Vec<String> {
    // Remote labels already include the host, drive and path.
    fn local_name(scope: &str) -> Option<&str> {
        if !scope.starts_with('/') {
            return None;
        }
        Path::new(scope).file_name()?.to_str()
    }
    // Nearest parent first; the root comes last.
    let parents = |scope: &'a str| Path::new(scope).components().rev().skip(1);
    let mut namesakes: HashMap<&str, Vec<&str>> = scopes
        .clone()
        .filter_map(|scope| Some((local_name(scope)?, Vec::new())))
        .collect();
    if !namesakes.is_empty() {
        for folder in folders.iter().filter(|f| f.scope.starts_with('/')) {
            if let Some(found) = namesakes.get_mut(folder.name.as_str()) {
                found.push(&folder.scope);
            }
        }
    }
    scopes
        .map(|scope| {
            let others = local_name(scope).and_then(|name| namesakes.get(name));
            let own: Vec<_> = parents(scope).collect();
            let depth = others
                .into_iter()
                .flatten()
                .filter_map(|&other| {
                    let shared = own
                        .iter()
                        .zip(parents(other))
                        .take_while(|(a, b)| *a == b)
                        .count();
                    // Every parent shared, up to the root: the same folder.
                    (shared < own.len()).then_some(shared + 1)
                })
                .max();
            let Some(depth) = depth else {
                return String::new();
            };
            let shown: PathBuf = own[..depth].iter().rev().collect();
            format!(" · in {}", shown.display())
        })
        .collect()
}

/// Photo rows (filename substring, prefix matches first) then folder rows
/// (name or path), each capped. Photo mode only shows photos.
fn search_catalog(
    photos: &[Photo],
    folders: &[folder_tree::FolderNode],
    query: &str,
    photos_only: bool,
    matches: &mut CompleteMatches,
    scope_display: impl Fn(&str) -> String,
) -> Vec<PaletteItem> {
    let needle = query.trim().as_bytes();
    // A single ASCII byte matches nearly every file in the mixed palette.
    if needle.is_empty() || (needle.len() < 2 && !photos_only) {
        matches.clear();
        return Vec::new();
    }
    let limit = if photos_only {
        PHOTO_MODE_ROWS
    } else {
        GROUP_ROWS
    };
    let (best, total) = matches.search(photos, needle, limit);
    let scopes: Vec<_> = best.iter().map(|m| photos[m.2].folder_key()).collect();
    let hints = parent_hints(folders, scopes.iter().map(String::as_str));
    let mut items: Vec<_> = best
        .into_iter()
        .zip(scopes.iter().zip(hints))
        .map(|((_, _, i), (scope, hint))| {
            let photo = &photos[i];
            let folder = scope_display(scope);
            item(
                &photo.filename,
                &format!("Photo · {folder}{hint}"),
                "",
                "loupe",
                Cmd::RevealPhoto(photo.id),
            )
        })
        .collect();
    if total > limit
        && let Some(last) = items.last_mut()
    {
        last.detail = format!(
            "Photo · {} · keep typing",
            plural(total - limit, "more match", "more matches")
        );
    }
    if photos_only {
        return items;
    }
    let matches = folders.iter().enumerate().filter_map(|(i, folder)| {
        // Local tree nodes already have their display name. Remote labels
        // also include the host, drive and path, and can change while open.
        let name = if folder.scope.starts_with('/') && !matches!(folder.name.as_str(), "." | "..") {
            Cow::Borrowed(folder.name.as_str())
        } else {
            Cow::Owned(scope_display(&folder.scope))
        };
        if find_folded(&name, needle).is_none() && find_folded(&folder.scope, needle).is_none() {
            return None;
        }
        Some((!starts_folded(&folder.name, needle), name, &folder.scope, i))
    });
    let (best, _) = best_matches(matches, GROUP_ROWS);
    let hints = parent_hints(folders, best.iter().map(|m| m.2.as_str()));
    items.extend(best.into_iter().zip(hints).map(|((_, name, _, i), hint)| {
        let folder = &folders[i];
        item(
            &name,
            &format!("Folder · {}{hint}", plural(folder.total, "photo", "photos")),
            "",
            "folder",
            Cmd::ScopeFolder(folder.browse_scope()),
        )
    }));
    items
}

impl Workspace {
    /// Opens the palette for photos only (Ctrl/Cmd+F). From the full palette
    /// it narrows to photos and keeps the query; pressing it again closes.
    pub(super) fn open_photo_search(&mut self) {
        if self.palette && self.palette_photos {
            self.palette = false;
        } else if !self.palette {
            self.getting_started = false;
            self.import_ui.menu = None;
            self.palette = true;
            self.palette_query.clear();
            self.palette_edit.focus("");
        }
        self.palette_index = 0;
        self.palette_photos = self.palette;
        self.palette_cache.borrow_mut().take();
    }

    pub(super) fn search_items(
        &self,
        query: &str,
        matches: &mut CompleteMatches,
    ) -> Vec<PaletteItem> {
        search_catalog(
            &self.photos,
            self.folder_tree.folders(),
            query,
            self.palette_photos,
            matches,
            |scope| self.scope_display(scope),
        )
    }

    /// Selects a photo found by search: in the view when it is there,
    /// otherwise after showing the whole library. Catalog scrolls to it.
    pub(super) fn reveal_photo(&mut self, id: i64, cx: &mut Context<Self>) {
        let name = self
            .photo_index
            .get(&id)
            .map(|&i| self.photos[i].filename.clone());
        let Some(name) = name else {
            return;
        };
        let mut widened = false;
        if self.visible_position(id).is_none() {
            self.clear_filters();
            widened = true;
        }
        let Some(position) = self.visible_position(id) else {
            self.announce(format!("{name} isn't in this view"), Tone::Warning);
            return;
        };
        self.navigation_direction = if position >= self.selected { 1 } else { -1 };
        self.select(position, false, false, cx);
        if self.mode == ViewMode::Grid {
            self.reveal_grid_row(position / self.grid_cols(), true);
        }
        if widened {
            self.announce(format!("Showing all photos to find {name}"), Tone::Info);
        }
    }

    /// Scopes the view to a folder, as its sidebar row does.
    pub(super) fn scope_folder(&mut self, scope: String) {
        self.import_scope = None;
        if self.scope.as_ref() != Some(&scope) {
            self.selected = 0;
            self.multi.clear();
            self.selection_anchor = None;
            self.review_selection = None;
            self.review_subset = None;
            self.grid_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        self.reveal_folder_ancestors(&scope);
        self.scope = Some(scope);
        self.rebuild(None);
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: the parent glob carries gpui::test, which shadows #[test].
    use super::{
        Cmd, GROUP_ROWS, PHOTO_MODE_ROWS, PaletteCache, Photo, find_folded,
        folder_tree::FolderTree, photo_matches, search_catalog, starts_folded,
    };

    #[test]
    fn filename_search_folds_ascii_case_without_allocating() {
        assert_eq!(find_folded("IMG_4512.CR3", b"4512"), Some(4));
        assert_eq!(find_folded("06-Ridge copy.jpg", b"ridge"), Some(3));
        assert_eq!(find_folded("06-ridge.jpg", b"lake"), None);
        assert_eq!(find_folded("", b""), Some(0));
        assert_eq!(find_folded("ab", b"abc"), None);
        assert_eq!(find_folded("aaAB", b"aab"), Some(1));
        assert_eq!(find_folded("ÉTÉ.jpg", "été".as_bytes()), None);
        assert_eq!(find_folded("ÉTÉ.jpg", "É".as_bytes()), Some(0));
        assert!(starts_folded("Demo Shoot", b"demo"));
        assert!(!starts_folded("06-ridge.jpg", b"ridge"));
    }

    #[test]
    fn modes_keep_query_thresholds_hidden_counts_and_reveal_ids() {
        let mut photos: Vec<_> = (0..=PHOTO_MODE_ROWS)
            .map(|i| Photo {
                id: 100 - i as i64,
                filename: format!("IMG_{i:02}.jpg"),
                folder: "/Pictures".into(),
                ..Photo::default()
            })
            .collect();
        let search = |photos: &[Photo], query, only| {
            search_catalog(
                photos,
                &[],
                query,
                only,
                &mut Default::default(),
                str::to_owned,
            )
        };
        assert!(search(&photos, " i ", false).is_empty());
        assert!(search(&photos, "  ", true).is_empty());
        let rows = search(&photos, " i ", true);
        assert_eq!(rows.len(), PHOTO_MODE_ROWS);
        assert!(matches!(rows[0].command, Cmd::RevealPhoto(100)));
        assert_eq!(rows[49].detail, "Photo · 1 more match · keep typing");
        let mixed = search(&photos, " IM ", false);
        assert_eq!(mixed.len(), GROUP_ROWS);
        assert_eq!(mixed[7].detail, "Photo · 43 more matches · keep typing");

        photos[0].trashed = true;
        let rows = search(&photos, "i", true);
        assert!(matches!(rows[0].command, Cmd::RevealPhoto(99)));
        assert_eq!(rows[49].detail, "Photo · /Pictures");
        photos[0].trashed = false;
        photos[0].filename = "Été.jpg".into();
        assert!(matches!(
            search(&photos, "É", false)[0].command,
            Cmd::RevealPhoto(100)
        ));
    }

    #[test]
    fn mixed_folder_matches_rank_by_prefix_then_display_name_then_scope() {
        let mut counts: Vec<_> = (0..12)
            .rev()
            .map(|i| (format!("/{i:02}/Lake"), 1))
            .collect();
        counts.push(("/Lake trip/Beach".into(), 3));
        counts.push(("remote-root:id/Lake".into(), 2));
        let tree = FolderTree::from_counts(&counts);
        let photos = [Photo {
            id: 7,
            filename: "LAKE.jpg".into(),
            ..Photo::default()
        }];
        let search = |query, only| {
            search_catalog(
                &photos,
                tree.folders(),
                query,
                only,
                &mut Default::default(),
                |scope| {
                    if scope.starts_with("remote-root:") {
                        "Desk / Card / Lake".into()
                    } else {
                        scope.into()
                    }
                },
            )
        };
        let rows = search("lake", false);
        assert_eq!(rows.len(), GROUP_ROWS + 1);
        assert!(matches!(rows[0].command, Cmd::RevealPhoto(7)));
        assert_eq!(rows[1].title, "Desk / Card / Lake");
        assert_eq!(rows[1].detail, "Folder · 2 photos");
        for (i, row) in rows[2..].iter().enumerate() {
            assert!(
                matches!(&row.command, Cmd::ScopeFolder(scope) if *scope == format!("folder-tree:/{i:02}/Lake"))
            );
        }
        assert_eq!(search("lake", true).len(), 1);
        assert_eq!(search("trip", false)[0].title, "Beach");
        assert!(matches!(&search("Desk", false)[0].command,
            Cmd::ScopeFolder(scope) if scope == "folder-tree:remote-root:id/Lake"));
    }

    #[test]
    fn same_named_local_folders_name_the_parents_that_differ() {
        let counts = [
            ("/Photos/Card A/DCIM/100CANON", 24),
            ("/Photos/Card B/DCIM/100CANON", 1),
            ("/Photos/Card B/DCIM/101CANON", 2),
            ("/Photos/Trip/100CANON", 3),
            ("/Lake", 4),
            ("/Trips/Lake", 5),
            ("/Old/Trips/Lake", 6),
            ("remote-root:id/DCIM/100CANON", 7),
            ("remote-root:id/DCIM/101CANON", 8),
        ]
        .map(|(folder, count)| (folder.to_owned(), count));
        let tree = FolderTree::from_counts(&counts);
        let photo = |id, folder: &str| Photo {
            id,
            filename: format!("IMG_{id}.CR3"),
            folder: folder.into(),
            ..Photo::default()
        };
        let photos = [
            photo(1, "/Photos/Card A/DCIM/100CANON"),
            photo(2, "/Photos/Card B/DCIM/100CANON"),
            photo(3, "/Photos/Card B/DCIM/101CANON"),
            photo(4, "/Lake"),
        ];
        let search = |query, only| -> Vec<(String, String)> {
            search_catalog(
                &photos,
                tree.folders(),
                query,
                only,
                &mut Default::default(),
                |scope| match scope.strip_prefix("remote-root:id/") {
                    Some(sub) => format!("Desk / {}", sub.replace('/', " / ")),
                    None => scope.rsplit('/').next().unwrap().into(),
                },
            )
            .into_iter()
            .map(|row| (row.title, row.detail))
            .collect()
        };
        let rows = |rows: &[(&str, &str)]| -> Vec<(String, String)> {
            rows.iter()
                .map(|&(title, detail)| (title.into(), detail.into()))
                .collect()
        };
        // Titles and order stay as they were. Unique and remote names get no hint.
        assert_eq!(
            search("canon", false),
            rows(&[
                ("100CANON", "Folder · 24 photos · in Card A/DCIM"),
                ("100CANON", "Folder · 1 photo · in Card B/DCIM"),
                ("100CANON", "Folder · 3 photos · in Trip"),
                ("101CANON", "Folder · 2 photos"),
                ("Desk / DCIM / 100CANON", "Folder · 7 photos"),
                ("Desk / DCIM / 101CANON", "Folder · 8 photos"),
            ])
        );
        // A parent list that reaches the root starts with it.
        assert_eq!(
            search("lake", false),
            rows(&[
                ("Lake", "Folder · 4 photos · in /"),
                ("Lake", "Folder · 6 photos · in Old/Trips"),
                ("Lake", "Folder · 5 photos · in /Trips"),
            ])
        );
        // One listed folder is still ambiguous when its namesake is not listed.
        assert_eq!(
            search("card a/dcim/100", false),
            rows(&[("100CANON", "Folder · 24 photos · in Card A/DCIM")])
        );
        assert_eq!(
            search("img", true),
            rows(&[
                ("IMG_1.CR3", "Photo · 100CANON · in Card A/DCIM"),
                ("IMG_2.CR3", "Photo · 100CANON · in Card B/DCIM"),
                ("IMG_3.CR3", "Photo · 101CANON"),
                ("IMG_4.CR3", "Photo · Lake · in /"),
            ])
        );
    }

    fn full_sort(
        photos: &[Photo],
        needle: &[u8],
        limit: usize,
    ) -> (Vec<(bool, usize, usize)>, usize) {
        let mut matches: Vec<_> = photos
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                !p.trashed
                    && p.filename
                        .as_bytes()
                        .windows(needle.len())
                        .any(|window| window.eq_ignore_ascii_case(needle))
            })
            .map(|(i, p)| (!starts_folded(&p.filename, needle), p.filename.len(), i))
            .collect();
        let total = matches.len();
        matches.sort_unstable();
        matches.truncate(limit);
        (matches, total)
    }

    #[test]
    fn bounded_photo_matches_keep_exact_totals_and_catalog_ties() {
        let photos: Vec<_> = (0..360)
            .map(|i| Photo {
                id: 360 - i,
                filename: match i {
                    0..120 => format!("long-IMG_{i:04}.JPG"),
                    120..300 => format!("iMg_{i:04}.jpg"),
                    300..350 => "IMG.jpg".into(),
                    _ => "ÉTÉ.jpg".into(),
                },
                trashed: i % 5 == 0,
                ..Photo::default()
            })
            .collect();
        for limit in [GROUP_ROWS, PHOTO_MODE_ROWS] {
            for query in [
                "i",
                "IMG",
                "jpg",
                "ÉTÉ",
                "été",
                "1",
                "long-img_003",
                "missing",
            ] {
                for end in [0, limit, limit + 1, 120, 300, 320, photos.len()] {
                    let needle = query.as_bytes();
                    assert_eq!(
                        photo_matches(&photos[..end], needle, limit),
                        full_sort(&photos[..end], needle, limit),
                        "query {query:?}, limit {limit}, end {end}"
                    );
                }
            }
        }
    }

    #[test]
    fn joined_filenames_find_what_the_photo_records_do() {
        let mut random = super::random_numbers(8);
        let parts = [
            "IMG", "img", "_", "0", "1", "00", "é", "É", ".JPG", ".nef", "a", "A", "@", "[", "{",
        ];
        for round in 0..600 {
            let mut text = |most: usize| {
                let count = random(most + 1);
                (0..count)
                    .map(|_| parts[random(parts.len())])
                    .collect::<String>()
            };
            let count = [0, 1, 5, 80, 400][round % 5];
            let photos: Vec<_> = (0..count)
                .map(|i| Photo {
                    filename: text(if i % 50 == 0 { 60 } else { 6 }),
                    trashed: i % 7 == 3,
                    ..Photo::default()
                })
                .collect();
            let mut joined = super::CompleteMatches::default();
            for limit in [1, GROUP_ROWS, PHOTO_MODE_ROWS] {
                let needle = text(4);
                if let Some(found) = joined.search_names(&photos, needle.as_bytes(), limit) {
                    assert_eq!(
                        found,
                        photo_matches(&photos, needle.as_bytes(), limit),
                        "round {round}, {needle:?}, limit {limit}"
                    );
                }
            }
        }
    }

    #[test]
    fn only_complete_photo_results_can_be_narrowed() {
        let mut photos: Vec<_> = (0..60)
            .map(|i| Photo {
                filename: format!("IMG_{i:02}.jpg"),
                trashed: i == 56,
                ..Photo::default()
            })
            .collect();
        for name in ["xIMG_57.jpg", "IMG_5.jpg", "Été.jpg"] {
            photos.push(Photo {
                filename: name.into(),
                ..Photo::default()
            });
        }
        for limit in [GROUP_ROWS, PHOTO_MODE_ROWS] {
            let mut previous = super::CompleteMatches::default();
            for query in [
                "IMG", "IMG_5", "IMG_57", "IMG_577", "IMG_5777", "IMG_5", "img_5", "img_57", "É",
                "Ét", "img", "img_59",
            ] {
                let needle = query.as_bytes();
                assert_eq!(
                    previous.search(&photos, needle, limit),
                    full_sort(&photos, needle, limit),
                    "query {query:?}, limit {limit}"
                );
                assert!(previous.indices.len() <= limit);
            }
        }
    }

    #[test]
    fn photo_search_resets_on_catalog_scope_and_mode_changes() {
        fn context(slot: &mut Option<PaletteCache>, epoch: u64, only: bool) -> &mut PaletteCache {
            PaletteCache::for_context(slot, ([false; 14], epoch), "off", 0, only, Vec::new)
        }
        fn find(cache: &mut PaletteCache, photos: &[Photo], query: &str) -> Vec<i64> {
            search_catalog(
                photos,
                &[],
                query,
                cache.photos_only,
                &mut cache.photo_matches,
                str::to_owned,
            )
            .into_iter()
            .map(|row| match row.command {
                Cmd::RevealPhoto(id) => id,
                _ => panic!("only photos were provided"),
            })
            .collect()
        }
        let mut photos: Vec<_> = ["other.jpg", "card.jpg", "card.png"]
            .iter()
            .enumerate()
            .map(|(i, filename)| Photo {
                id: i as i64 + 1,
                filename: (*filename).into(),
                ..Photo::default()
            })
            .collect();
        let mut slot = None;
        assert_eq!(find(context(&mut slot, 1, true), &photos, "card"), [2, 3]);
        photos.remove(0);
        assert_eq!(find(context(&mut slot, 2, true), &photos, "card."), [2, 3]);
        photos.swap(0, 1);
        assert_eq!(find(context(&mut slot, 3, true), &photos, "card.j"), [2]);
        photos[0].filename = "card.jpeg".into();
        assert_eq!(
            find(context(&mut slot, 4, true), &photos, "card.jp"),
            [2, 3]
        );
        photos[1].trashed = true;
        assert!(find(context(&mut slot, 5, true), &photos, "card.jpg").is_empty());
        photos[1].trashed = false;
        assert_eq!(find(context(&mut slot, 6, true), &photos, "card.jpg"), [2]);
        // A new scope advances the epoch even when the catalog stays unchanged.
        let scoped = context(&mut slot, 7, true);
        assert!(scoped.photo_matches.needle.is_empty());
        assert_eq!(find(scoped, &photos, "c"), [2, 3]);
        let mixed = context(&mut slot, 7, false);
        assert!(mixed.photo_matches.needle.is_empty());
        for short in ["", "  ", "c"] {
            assert_eq!(find(mixed, &photos, "card"), [2, 3]);
            assert!(find(mixed, &photos, short).is_empty());
            assert!(mixed.photo_matches.needle.is_empty());
        }
    }

    #[test]
    #[ignore]
    fn bench_photo_matches() {
        use std::{hint::black_box, time::Instant};
        let photos: Vec<_> = (0..50_000)
            .map(|i| Photo {
                id: i,
                filename: match i % 4 {
                    0 => format!("IMG_{i:05}.CR3"),
                    1 => format!("shoot-IMG_{i:05}.JPG"),
                    2 => format!("DSC_{i:05}.NEF"),
                    _ => format!("IMG_{i:05}-edit.JPG"),
                },
                trashed: i % 29 == 0,
                ..Photo::default()
            })
            .collect();
        for (query, limit) in [
            ("i", PHOTO_MODE_ROWS),
            ("img", GROUP_ROWS),
            ("jpg", PHOTO_MODE_ROWS),
            ("123", PHOTO_MODE_ROWS),
            ("xyz", GROUP_ROWS),
        ] {
            let needle = query.as_bytes();
            let expected = full_sort(&photos, needle, limit);
            assert_eq!(photo_matches(&photos, needle, limit), expected);
            let mut joined = super::CompleteMatches::default();
            let _ = joined.search_names(&photos, b"join the names", limit);
            let mut from_names = |photos: &[Photo], needle: &[u8], limit| {
                let found = joined.search_names(photos, needle, limit);
                found.unwrap_or_else(|| photo_matches(photos, needle, limit))
            };
            assert_eq!(from_names(&photos, needle, limit), expected);
            let mut samples = [Vec::new(), Vec::new(), Vec::new()];
            for pass in 0..11 {
                for slot in (0..3).map(|i| (pass + i) % 3) {
                    let start = Instant::now();
                    let photos = black_box(&photos);
                    black_box(match slot {
                        0 => full_sort(photos, black_box(needle), limit),
                        1 => photo_matches(photos, black_box(needle), limit),
                        _ => from_names(photos, black_box(needle), limit),
                    });
                    samples[slot].push(start.elapsed());
                }
            }
            let [before, after, names] = samples.map(|mut times| {
                times.sort_unstable();
                times[times.len() / 2]
            });
            println!(
                "50k photos, {query:?}, {} hits, top {limit}: full {before:?}, bounded {after:?}, joined {names:?}",
                expected.1
            );
        }
    }
}
