//! One reviewed Trash operation over an entire completed exact scan.
//! The UI chooses the keeper. The worker verifies the files before offering
//! the plan, then checks them again after the user confirms.
use super::*;
use shadowroom::duplicates::{CleanupPlan, CleanupProof, prepare_cleanup_for_scan};

pub(super) struct Cleanup {
    scan: u64,
    revision: u64,
    scope: Option<String>,
    imported: bool,
    pub(super) sets: usize,
    pub(super) skipped: usize,
    in_app: Option<CleanupPlan>,
}

impl Cleanup {
    pub(super) fn description(&self) -> String {
        let scope = if self.imported {
            "imported photos"
        } else {
            self.scope.as_deref().map_or("the library", |s| {
                s.strip_prefix(FOLDER_TREE_SCOPE).unwrap_or(s)
            })
        };
        let mut text = format!(
            "Keep one photo per set across the whole scan ({}, {scope}). Prefer picks, then unflagged photos, then rejects. Break ties by higher rating, then a color label, then file path.",
            plural(self.sets, "set", "sets")
        );
        if self.skipped > 0 {
            text.push_str(&format!(
                " Keeping {} with separate edits.",
                plural(self.skipped, "extra copy", "extra copies")
            ));
        }
        text
    }
}

/// UI sorting, current selection and group iteration order must not decide
/// which original survives. A label breaks otherwise equal rating ties.
fn rank(p: &Photo) -> (u8, std::cmp::Reverse<u8>, bool, &Path, i64) {
    let flag = match p.flag {
        Flag::Pick => 0,
        Flag::None => 1,
        Flag::Reject => 2,
    };
    (
        flag,
        std::cmp::Reverse(p.rating),
        p.label == ColorLabel::None,
        &p.path,
        p.id,
    )
}

fn keep_first(group: &mut [Photo]) {
    if let Some((index, _)) = group.iter().enumerate().min_by_key(|(_, p)| rank(p)) {
        group.swap(0, index);
    }
}

fn prepare(
    mut groups: Vec<Vec<Photo>>,
    proof: CleanupProof,
    mut cleanup: Cleanup,
    in_app: bool,
) -> anyhow::Result<Confirmation> {
    for group in &mut groups {
        keep_first(group);
    }
    // Retain only the small display fields for the final frozen discard set.
    let extras: HashMap<_, _> = groups
        .iter()
        .flat_map(|g| g.iter().skip(1))
        .map(|p| {
            (
                p.id,
                (p.path.clone(), p.flag, p.rating, p.companion_path.is_some()),
            )
        })
        .collect();
    let plan = prepare_cleanup_for_scan(groups, proof)?;
    let ids = plan.discard_ids();
    anyhow::ensure!(!ids.is_empty(), "No extra copies are safe to move.");
    cleanup.skipped = plan.skipped_count();
    let mut subject = Subject::default();
    let mut directories = Vec::new();
    let mut files = 0;
    for id in &ids {
        let Some((path, flag, rating, paired)) = extras.get(id) else {
            anyhow::bail!("The scan changed. Scan for duplicates again.");
        };
        if let Some(folder) = path.parent() {
            directories.push(folder.display().to_string());
        }
        files += 1 + usize::from(*paired);
        if *flag == Flag::Pick {
            subject.picks += 1;
        } else if *rating >= 3 {
            subject.rated += 1;
        }
    }
    directories.sort();
    directories.dedup();
    subject
        .ids
        .extend(ids.iter().take(super::THUMBNAILS).copied());
    let mut confirmation = Confirmation {
        photos: ids.len(),
        files,
        sources: directories,
        destination: "Shadowroom in-app Trash. Files stay in their original locations.".into(),
        permanent: false,
        preserved: Vec::new(),
        subject,
        action: Action::InApp(ids),
    };
    if in_app {
        cleanup.in_app = Some(plan);
    } else {
        let plan = plan.into_system_trash();
        confirmation.files = plan.file_count();
        confirmation.destination = plan.destination_description().to_owned();
        confirmation
            .preserved
            .clone_from(&plan.preserved_shared_sidecars);
        confirmation.action = Action::Files(plan);
    }
    confirmation.subject.cleanup = Some(cleanup);
    Ok(confirmation)
}

impl Workspace {
    pub(in crate::desktop) fn can_clean_duplicates(&self) -> bool {
        self.duplicates_only && self.duplicate_results_current() && !self.duplicate_slots.is_empty()
    }

    pub(super) fn cleanup_current(&self, cleanup: &Cleanup) -> bool {
        self.can_clean_duplicates()
            && self.scope == cleanup.scope
            && self.import_scope.is_some() == cleanup.imported
            && self.decision_epoch == cleanup.revision
            && self.duplicate_scan.as_ref().is_some_and(|scan| {
                scan.id == cleanup.scan && self.duplicate_results_valid(scan.display_groups())
            })
    }

    pub(in crate::desktop) fn request_duplicate_cleanup(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = self.deletion_ready() {
            self.error = Some(error.into());
            return;
        }
        let Some(scan) = self
            .duplicate_scan
            .as_ref()
            .filter(|_| self.can_clean_duplicates())
        else {
            self.error = Some("Scan this folder or the library for duplicates first.".into());
            return;
        };
        let proof = scan.cleanup_proof();
        if proof.groups().is_empty() || !self.duplicate_results_valid(proof.groups()) {
            self.error = Some("The duplicate results are out of date. Scan again.".into());
            return;
        }
        let mut groups = Vec::with_capacity(proof.groups().len());
        for group in proof.groups() {
            let mut members = Vec::with_capacity(group.len());
            for id in group {
                let photo = &self.photos[self.photo_index[id]];
                if photo.trashed || !self.in_scope(photo) {
                    self.error = Some("The contents of this scan changed. Scan again.".into());
                    return;
                }
                members.push(photo.clone());
            }
            groups.push(members);
        }
        let Some(token) = self.deletion.begin() else {
            return;
        };
        self.error = None;
        self.palette = false;
        self.image_context = None;
        let cleanup = Cleanup {
            scan: scan.id,
            revision: self.decision_epoch,
            scope: self.scope.clone(),
            imported: self.import_scope.is_some(),
            sets: groups.len(),
            skipped: 0,
            in_app: None,
        };
        let in_app = self.settings.trash_mode == "in_app";
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { prepare(groups, proof, cleanup, in_app) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(confirmation) => {
                        this.deletion.prepared(token, confirmation);
                    }
                    Err(error) if this.deletion.end_preparation(token) => {
                        this.error =
                            Some(format!("Cannot move duplicate copies: {error:#}").into());
                    }
                    Err(_) => return,
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn confirm_duplicate_catalog_trash(
        &mut self,
        mut cleanup: Cleanup,
        ids: Vec<i64>,
        cx: &mut Context<Self>,
    ) {
        let Some(plan) = cleanup.in_app.take() else {
            return;
        };
        let Some(token) = self.deletion.begin() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { plan.validate() })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.deletion.end_preparation(token) {
                    return;
                }
                let result = result
                    .map_err(|e| format!("{e:#}"))
                    .and_then(|_| this.deletion_ready())
                    .and_then(|_| {
                        if this.cleanup_current(&cleanup) {
                            this.trash_photos(&ids, true)
                        } else {
                            Err("The duplicate results changed. Scan again.".to_owned())
                        }
                    });
                match result {
                    Ok(()) => {
                        this.leave_cleaned_duplicates();
                        this.announce_action(
                            format!(
                                "Moved {} to in-app Trash",
                                plural(ids.len(), "duplicate copy", "duplicate copies")
                            ),
                            Tone::Success,
                            "Undo",
                            Cmd::Undo,
                            "⌘Z",
                        );
                    }
                    Err(message) => this.error = Some(message.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn leave_cleaned_duplicates(&mut self) {
        self.duplicates_only = false;
        self.duplicate_slots.clear();
        self.duplicate_sources.clear();
        self.duplicate_scan = None;
        self.rebuild(self.selected_id());
    }
}

#[cfg(test)]
mod tests {
    use super::{Flag, Photo, keep_first};

    #[test]
    fn keeper_is_stable_across_flag_rating_and_filename_ties() {
        let candidate = |id: i64, flag, rating| Photo {
            id,
            path: format!("/photos/{id}.jpg").into(),
            flag,
            rating,
            ..Photo::default()
        };
        let mut group = vec![
            candidate(7, Flag::Reject, 5),
            candidate(4, Flag::None, 5),
            candidate(3, Flag::None, 5),
            candidate(5, Flag::Pick, 0),
            candidate(6, Flag::Pick, 1),
        ];
        for expected in [6, 5, 3, 4, 7] {
            group.reverse();
            keep_first(&mut group);
            assert_eq!(group.remove(0).id, expected);
        }
    }
}
