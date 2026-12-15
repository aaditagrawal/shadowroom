//! Import shows a still. Handing the original clip to the user's player is
//! deliberately only available from a click or keypress in the loupe.
use super::*;
use std::process::{Command, Stdio};

impl ImportUi {
    /// A broken camera thumbnail should not hide a playable clip. Give the
    /// movie a fresh ID so an in-flight THM completion cannot replace its frame.
    /// The caller has temporarily lent out the previews array.
    fn switch_to_movie(&mut self, index: usize, preview: &mut Photo) {
        self.photo_lookup.remove(&preview.id);
        *preview = self.items[index].photo.clone();
        preview.id = self.next_preview_id;
        self.next_preview_id -= 1;
        self.photo_lookup.insert(preview.id, index);
        self.cells[index].source = IngestPreview::Video;
    }

    fn player_source(&self, expected: Option<usize>) -> Option<&ingest::SourceFile> {
        if !self.open
            || self.show_history
            || self.loupe.is_none()
            || self.active_field.is_some()
            || self.menu.is_some()
            || self.confirm.is_some()
        {
            return None;
        }
        let group = &self.items[self.visible[self.focused_position()?]];
        (group.kind == "video"
            && !group.photo.is_remote()
            && group.photo.path == group.primary.path
            && expected.is_none_or(|id| id == group.id))
        .then_some(&group.primary)
    }
}

impl Workspace {
    pub(super) fn use_video_if_thm_failed(
        &mut self,
        index: usize,
        preview: &mut Photo,
        kind: PreviewKind,
    ) {
        if self.import_ui.cells[index].source == IngestPreview::Thm
            && self.media.photo_error(preview, kind).is_some()
        {
            self.import_ui.switch_to_movie(index, preview);
        }
    }

    pub(super) fn video_placeholder(&self) -> Div {
        div()
            .flex()
            .justify_center()
            .items_center()
            .w(px(36.))
            .h(px(24.))
            .border_1()
            .border_color(self.icon_muted())
            .text_color(self.icon_muted())
            .child("▶")
    }

    pub(super) fn player_button(&self, id: usize, cx: &gpui::Context<Self>) -> Stateful<Div> {
        self.dialog_button(
            "ingest-open-player",
            "Open in Player",
            ButtonKind::Secondary,
            false,
        )
        .gap(px(space::SM))
        .child(icon("external", self.icon_muted()))
        .tooltip(self.tip("Open the original video in your default player", "P"))
        .on_click(cx.listener(move |this, _, _, cx| this.open_video_player(Some(id), cx)))
    }

    pub(super) fn open_video_player(
        &mut self,
        expected: Option<usize>,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(source) = self.import_ui.player_source(expected).cloned() else {
            return;
        };
        let filename = source
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        cx.spawn(async move |this, cx| {
            let launched = cx
                .background_executor()
                .spawn(async move {
                    player_command(&source)?
                        .spawn()
                        .context("Could not start the default player")
                })
                .await;
            let result: Result<()> = async {
                let mut child = launched?;
                // Some xdg-open implementations wait for playback to end. Reap
                // the launcher without occupying a worker for the entire movie.
                let mut delay = Duration::from_millis(80);
                loop {
                    if let Some(status) = child.try_wait()? {
                        anyhow::ensure!(
                            status.success(),
                            "Check your default video player ({status})"
                        );
                        return Ok(());
                    }
                    cx.background_executor().timer(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(2));
                }
            }
            .await;
            if let Err(error) = result {
                let _ = this.update(cx, |this, cx| {
                    this.error =
                        Some(format!("Could not open {filename} in a player. {error:#}").into());
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

/// Recheck the scanned source on a worker, including removable media that
/// may have disappeared or been replaced since the scan. Never pass a URL,
/// option or a thumbnail to the launcher.
fn player_command(source: &ingest::SourceFile) -> Result<Command> {
    let path = &source.path;
    anyhow::ensure!(path.is_absolute(), "Choose a local video file.");
    let metadata = std::fs::symlink_metadata(path).context("Check that the source is connected")?;
    // Import canonicalizes the root and skips symlinks. Check the parents
    // too in case a directory was replaced after the scan.
    anyhow::ensure!(
        metadata.is_file() && metadata.len() != 0 && path.canonicalize()? == *path,
        "Choose a regular video file."
    );
    let modified = metadata
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos().min(i64::MAX as u128) as i64);
    anyhow::ensure!(
        metadata.len() == source.size && modified == source.mtime_ns,
        "The source has changed. Scan it again."
    );
    anyhow::ensure!(
        shadowroom::videos::is_video_file(path),
        "Choose a video file."
    );
    #[cfg(target_os = "macos")]
    let mut command = Command::new("/usr/bin/open");
    #[cfg(not(target_os = "macos"))]
    let mut command = Command::new("xdg-open");
    command
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::{ImportUi, IngestPreview, ingest, player_command};
    use shadowroom::{catalog::Catalog, settings::Settings};
    use std::fs;

    #[test]
    fn import_video_uses_camera_thumbnail_but_always_opens_the_original_clip() {
        let temp = tempfile::tempdir().unwrap();
        let card = temp.path().canonicalize().unwrap().join("My card");
        fs::create_dir(&card).unwrap();
        let clip = card.join("- Jim's (take $2) .MOV");
        let thm = clip.with_extension("tHm");
        fs::write(&clip, b"\x00\x00\x00\x14ftypqt  ").unwrap();
        fs::write(&thm, b"unreadable thumbnail").unwrap();
        let catalog = Catalog::open(&temp.path().join("catalog.db")).unwrap();
        let scan = ingest::scan(&card, &catalog, |_| {}, &ingest::Control::default()).unwrap();
        let mut page = ImportUi::new(&Settings::default());
        page.open = true;
        page.append(scan.groups[0].clone());
        assert!(
            page.player_source(None).is_none(),
            "grid has no player shortcut"
        );
        page.preview_focused(0);
        assert_eq!(page.cells[0].source, IngestPreview::Thm);
        assert_eq!(page.previews[0].path, thm);
        assert!(
            page.player_source(Some(usize::MAX)).is_none(),
            "stale click"
        );
        let id = page.cells[0].id;
        let original = page.player_source(Some(id)).unwrap().clone();
        let cmd = player_command(&original).unwrap();
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), [clip.as_os_str()]);
        #[cfg(target_os = "linux")]
        assert_eq!(cmd.get_program(), "xdg-open");
        #[cfg(target_os = "macos")]
        assert_eq!(cmd.get_program(), "/usr/bin/open");

        let mut previews = std::mem::take(&mut page.previews);
        let old = previews[0].id;
        page.switch_to_movie(0, &mut previews[0]);
        page.previews = previews;
        let movie = &page.previews[0];
        assert_eq!(page.cells[0].source, IngestPreview::Video);
        assert_eq!(movie.path, clip);
        assert_eq!(movie.modified_at, original.mtime_ns / 1_000_000);
        assert_eq!(movie.size_bytes, original.size);
        assert!(movie.id < 0 && movie.id != old);
        assert!(!page.photo_lookup.contains_key(&old));
        assert_eq!(page.photo_lookup[&movie.id], 0);
        assert_eq!(page.player_source(None).unwrap().path, clip);
        page.active_field = Some(0);
        assert!(page.player_source(None).is_none());
        page.active_field = None;
        page.items[0].kind = "photo".into();
        assert!(page.player_source(None).is_none());

        #[cfg(unix)]
        {
            let moved = card.with_file_name("replacement");
            fs::rename(&card, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &card).unwrap();
            assert!(player_command(&original).is_err());
            fs::remove_file(&card).unwrap();
            fs::rename(moved, &card).unwrap();
        }
        fs::write(&clip, b"changed after scanning").unwrap();
        assert!(player_command(&original).is_err());
        fs::remove_file(&clip).unwrap();
        assert!(player_command(&original).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&thm, &clip).unwrap();
            assert!(player_command(&original).is_err());
        }
    }

    #[test]
    fn import_video_player_rejects_non_video_and_non_local_targets() {
        let temp = tempfile::tempdir().unwrap();
        let photo = temp.path().canonicalize().unwrap().join("still.jpg");
        fs::write(&photo, b"not a movie").unwrap();
        let metadata = fs::metadata(&photo).unwrap();
        let source = ingest::SourceFile {
            path: photo,
            size: metadata.len(),
            mtime_ns: metadata
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as i64,
        };
        assert!(player_command(&source).is_err());
        for path in [
            "--help",
            "https://example.invalid/video.mp4",
            "relative.mp4",
        ] {
            assert!(
                player_command(&ingest::SourceFile {
                    path: path.into(),
                    ..source.clone()
                })
                .is_err()
            );
        }
        assert!(
            player_command(&ingest::SourceFile {
                path: temp.path().into(),
                ..source
            })
            .is_err()
        );
    }
}
