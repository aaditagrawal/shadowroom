//! Photo and folder results in the command palette (CAT-06): Ctrl/Cmd+K
//! finds commands, filenames and folders; Ctrl/Cmd+F opens it for photos only.
use super::*;
use std::collections::BinaryHeap;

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

fn photo_matches(
    photos: &[Photo],
    needle: &[u8],
    limit: usize,
) -> (Vec<(bool, usize, usize)>, usize) {
    let matches = photos.iter().enumerate().filter_map(|(i, photo)| {
        if photo.trashed {
            return None;
        }
        let offset = find_folded(&photo.filename, needle)?;
        // The catalog position breaks ties, including ties at the cutoff.
        Some((offset != 0, photo.filename.len(), i))
    });
    best_matches(matches, limit)
}

/// Photo rows (filename substring, prefix matches first) then folder rows
/// (name or path), each capped. Photo mode only shows photos.
fn search_catalog(
    photos: &[Photo],
    folders: &[folder_tree::FolderNode],
    query: &str,
    photos_only: bool,
    scope_display: impl Fn(&str) -> String,
) -> Vec<PaletteItem> {
    let needle = query.trim().as_bytes();
    // A single ASCII byte matches nearly every file in the mixed palette.
    if needle.is_empty() || (needle.len() < 2 && !photos_only) {
        return Vec::new();
    }
    let limit = if photos_only {
        PHOTO_MODE_ROWS
    } else {
        GROUP_ROWS
    };
    let (best, total) = photo_matches(photos, needle, limit);
    let mut items: Vec<_> = best
        .into_iter()
        .map(|(_, _, i)| {
            let photo = &photos[i];
            let folder = scope_display(&photo.folder_key());
            item(
                &photo.filename,
                &format!("Photo · {folder}"),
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
    items.extend(best.into_iter().map(|(_, name, _, i)| {
        let folder = &folders[i];
        item(
            &name,
            &format!("Folder · {}", plural(folder.total, "photo", "photos")),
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

    pub(super) fn search_items(&self, query: &str) -> Vec<PaletteItem> {
        search_catalog(
            &self.photos,
            self.folder_tree.folders(),
            query,
            self.palette_photos,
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
        if self.visible_position(id).is_none() && self.review_subset.is_some() {
            self.review_subset = None;
            self.rebuild(Some(id));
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
        Cmd, GROUP_ROWS, PHOTO_MODE_ROWS, Photo, find_folded, folder_tree::FolderTree,
        photo_matches, search_catalog, starts_folded,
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
        let search =
            |photos: &[Photo], query, only| search_catalog(photos, &[], query, only, str::to_owned);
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
            search_catalog(&photos, tree.folders(), query, only, |scope| {
                if scope.starts_with("remote-root:") {
                    "Desk / Card / Lake".into()
                } else {
                    scope.into()
                }
            })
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
            let mut samples = [Vec::new(), Vec::new()];
            for pass in 0..11 {
                for slot in [pass % 2, 1 - pass % 2] {
                    let start = Instant::now();
                    let search = [full_sort, photo_matches][slot];
                    black_box(search(black_box(&photos), black_box(needle), limit));
                    samples[slot].push(start.elapsed());
                }
            }
            let [before, after] = samples.map(|mut times| {
                times.sort_unstable();
                times[times.len() / 2]
            });
            println!(
                "50k photos, {query:?}, {} hits, top {limit}: full {before:?}, bounded {after:?}",
                expected.1
            );
        }
    }
}
