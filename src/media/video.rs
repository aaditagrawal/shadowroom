//! Import-only video posters. The card is never handed to a shell or opened
//! by filename in the decoder. A THM stays on the ordinary JPEG path.
use super::*;
use crate::model::Photo;

fn movie_path(path: &Path) -> bool {
    // Import admits unknown extensions only after sniffing a movie header.
    // Repeat that bounded check on the pinned descriptor before decoding.
    !import_thumbnail::is_jpeg(path)
        && !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("thm"))
        && !crate::indexer::is_photo(path)
}

fn local_movie(photo: &Photo) -> bool {
    photo.id < 0
        && !photo.is_remote()
        && photo.companion_path.is_none()
        && photo.path.is_absolute()
        && photo.size_bytes > 0
}

pub(super) fn grid_pass(photo: &Photo, pass: GridPass) -> Option<GridPass> {
    if !movie_path(photo.preview_path()) {
        return Some(pass);
    }
    // Never launch a process speculatively for offscreen tiles.
    (pass == GridPass::Import && local_movie(photo)).then_some(GridPass::ImportVideo)
}

impl MediaPipeline {
    /// Submit one visible Import movie at Fit. Keep this opt-in separate from
    /// generic photo requests, including remote previews and automation.
    pub fn request_import_video(&self, photo: &Photo, changed: bool) -> bool {
        self.submit_import_video(photo, changed, false)
    }

    /// False on contention, so the loupe can defer the retry to a later frame.
    pub fn retry_import_video(&self, photo: &Photo) -> bool {
        self.submit_import_video(photo, true, true)
    }

    fn submit_import_video(&self, photo: &Photo, changed: bool, retry: bool) -> bool {
        if !local_movie(photo) || !movie_path(&photo.path) {
            return false;
        }
        let key = self.photo_key(photo, PreviewKind::Fit);
        let Ok(mut state) = self.shared.state.try_lock() else {
            return false;
        };
        apply_cancellation(&self.shared, &mut state);
        if changed {
            state.begin_navigation(false);
        }
        if retry {
            state.errors.remove(&key);
        }
        let generation = self.shared.generation.load(Ordering::Relaxed);
        let queued = state.enqueue(key, generation, GridPass::ImportVideo);
        drop(state);
        if queued || changed {
            self.shared.wake.notify_all();
        }
        true
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn decode(_: &Arc<Shared>, _: &Task) -> Result<(Preview, MemoryPermit)> {
    bail!("Video stills are unavailable on this platform")
}

#[cfg(target_os = "linux")]
pub(super) use linux::decode;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use anyhow::ensure;
    use std::{
        ffi::CString,
        io, mem,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::{
                ffi::OsStrExt,
                fs::{FileExt, MetadataExt},
                process::CommandExt,
            },
        },
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };

    const FFMPEG: &str = "/usr/bin/ffmpeg";
    const MIB: usize = 1024 * 1024;
    const TIMEOUT: Duration = Duration::from_secs(4);
    const HEADER_LIMIT: usize = 64;
    const CODECS: &str = "mpeg1video,mpeg2video,mpeg4,h263,h264,libopenh264,hevc,mjpeg,mjpegb,prores,dnxhd,vp8,vp9,av1,libdav1d,libaom-av1,wmv1,wmv2,wmv3,vc1,ffv1,rawvideo,dvvideo";

    // Only the two normal media workers can take a movie. The additional
    // JPEG grid workers cannot, regardless of processor count.
    pub(in crate::media) fn decode(
        shared: &Arc<Shared>,
        task: &Task,
    ) -> Result<(Preview, MemoryPermit)> {
        let source = &task.key.source;
        ensure!(
            task.grid == GridPass::ImportVideo && source.remote.is_none() && !source.sensor_raw,
            "Local Import movies only"
        );
        let edge = match task.key.kind {
            PreviewKind::Thumbnail => 384,
            PreviewKind::Fit => 1920,
            PreviewKind::Full => bail!("Use a video player for full resolution"),
        };
        // Account for the child heap and libraries, one RGB frame, RGBA and
        // the derived thumbnail. Constrain the child further on small budgets.
        let budget = shared.state.lock().unwrap().budget;
        // The child has exited before RGB conversion starts; the PPM is the
        // only frame buffer that overlaps its allocations.
        let overhead = 32 * MIB + edge * edge * 3;
        let data = budget
            .saturating_sub(overhead + 8 * MIB)
            .clamp(72 * MIB, 192 * MIB);
        let permit = reserve(shared, task, data + overhead)?;
        let file = open_local(source)?;
        let before = file.metadata()?;
        let mut header = [0; crate::videos::SNIFF_BYTES];
        let n = source.size.min(header.len() as u64) as usize;
        file.read_exact_at(&mut header[..n], 0)?;
        let format = demuxer(&header[..n])
            .context("Unrecognized video container. Open in a video player.")?;
        ensure!(current(shared, task), "Video preview cancelled");
        shared.state.lock().unwrap().stats.source_reads += 1;
        let mut command = decoder(file, format, edge, data);
        let mut child = command
            .spawn()
            .context("Video stills require FFmpeg at /usr/bin/ffmpeg")?;
        let bytes = collect(&mut child, edge * edge * 3 + HEADER_LIMIT, TIMEOUT, || {
            current(shared, task)
        })?;
        ensure!(current(shared, task), "Video preview cancelled");
        let after = open_local(source)?.metadata()?;
        ensure!(
            (
                before.dev(),
                before.ino(),
                before.ctime(),
                before.ctime_nsec()
            ) == (after.dev(), after.ino(), after.ctime(), after.ctime_nsec()),
            "Video changed during preview. Scan again."
        );
        let image = frame(bytes, edge)?;
        let (w, h) = image.dimensions();
        let preview = make_preview(
            DynamicImage::ImageRgb8(image),
            task.key.kind,
            w,
            h,
            ColorStatus::AssumedSrgb,
            false,
        );
        Ok((preview, permit))
    }

    /// O_PATH avoids activating a device or blocking on a FIFO. Reject links
    /// in *every* component and check the filesystem of the pinned inode.
    fn open_local(source: &SourceKey) -> Result<File> {
        let path = &source.path;
        ensure!(
            path.is_absolute()
                && !path.as_os_str().as_bytes().starts_with(b"//")
                && !path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
            "Local video path required"
        );
        let name = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: open_how is an all-integer Linux ABI struct. Zero unused
        // fields for forward compatibility. All syscall pointers remain live.
        let fd = unsafe {
            let mut how: libc::open_how = mem::zeroed();
            how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
            how.resolve = libc::RESOLVE_NO_SYMLINKS;
            libc::syscall(
                libc::SYS_openat2,
                libc::AT_FDCWD,
                name.as_ptr(),
                &how,
                mem::size_of_val(&how),
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error())
                .context("Open local video without symbolic links");
        }
        // SAFETY: openat2 returned an owned descriptor.
        let pinned = unsafe { File::from_raw_fd(fd as i32) };
        let metadata = pinned.metadata()?;
        let modified = metadata
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        ensure!(
            metadata.is_file()
                && source.size > 0
                && metadata.len() == source.size
                && modified == source.modified,
            "Video unavailable or changed. Scan again."
        );
        let mut stats = mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: fstatfs writes a complete statfs on success.
        if unsafe { libc::fstatfs(pinned.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: the syscall above succeeded.
        let fs_type = unsafe { stats.assume_init() }.f_type;
        ensure!(
            matches!(
                fs_type,
                libc::EXT4_SUPER_MAGIC
                    | libc::BTRFS_SUPER_MAGIC
                    | libc::F2FS_SUPER_MAGIC
                    | libc::MSDOS_SUPER_MAGIC
                    | libc::TMPFS_MAGIC
                    | libc::OVERLAYFS_SUPER_MAGIC
                    | libc::ISOFS_SUPER_MAGIC
                    | libc::UDF_SUPER_MAGIC
                    | 0x58465342
                    | 0x2011bab0
                    | 0x5346544e
                    | 0x2fc12fc1 // XFS, exFAT, NTFS, ZFS
            ),
            "Video previews require a local disk"
        );
        // Reopen only our pinned regular inode, never the original pathname.
        Ok(File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))?)
    }

    fn demuxer(header: &[u8]) -> Option<&'static str> {
        if header.starts_with(&[
            0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0, 0xaa, 0, 0x62, 0xce,
            0x6c,
        ]) {
            return Some("asf");
        }
        match crate::videos::sniff_mime(header)? {
            "video/mp4" | "video/quicktime" | "video/3gpp" | "video/3gpp2" | "video/x-m4v" => {
                Some("mov")
            }
            "video/x-msvideo" => Some("avi"),
            "video/x-matroska" => Some("matroska"),
            "application/mxf" => Some("mxf"),
            "video/mpeg" => Some("mpeg"),
            "video/mp2t" => Some("mpegts"),
            _ => None,
        }
    }

    fn decoder(file: File, format: &str, edge: usize, data: usize) -> Command {
        let mut command = Command::new(FFMPEG);
        command
            .env_clear()
            .env("MALLOC_ARENA_MAX", "1")
            .env("OPENBLAS_NUM_THREADS", "1")
            .current_dir("/")
            .stdin(file)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .args([
                "-nostdin",
                "-v",
                "error",
                "-cpucount",
                "1",
                "-max_alloc",
                "67108864",
                "-filter_threads",
                "1",
                "-threads",
                "1",
                "-max_pixels",
                "16777216",
                "-probesize",
                "2097152",
                "-analyzeduration",
                "500000",
                "-max_streams",
                "16",
                "-max_probe_packets",
                "128",
                "-protocol_whitelist",
                "fd",
                "-format_whitelist",
                "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,mpegts,mpeg,mxf,asf",
                "-codec_whitelist",
                CODECS,
            ]);
        if format == "mov" {
            command.args(["-enable_drefs", "0", "-use_absolute_path", "0"]);
        }
        command.args(["-f", format, "-i", "fd:", "-map", "0:V:0", "-an", "-sn", "-dn", "-frames:v", "1", "-vf"])
            .arg(format!("scale=w='min(iw,{edge})':h='min(ih,{edge})':force_original_aspect_ratio=decrease:flags=fast_bilinear"))
            .args(["-threads", "1", "-c:v", "ppm", "-pix_fmt", "rgb24", "-f", "image2pipe", "pipe:1"]);
        // SAFETY: after fork use only stack data and resource limit syscalls.
        // No allocation, locks, logging or access to process-global state.
        unsafe {
            command.pre_exec(move || {
                for (resource, limit) in [
                    (libc::RLIMIT_DATA, data),
                    (libc::RLIMIT_AS, 768 * MIB),
                    (libc::RLIMIT_CPU, 3),
                    (libc::RLIMIT_CORE, 0),
                    (libc::RLIMIT_FSIZE, 0),
                    (libc::RLIMIT_NOFILE, 32),
                ] {
                    let value = limit as libc::rlim_t;
                    if libc::setrlimit(
                        resource,
                        &libc::rlimit {
                            rlim_cur: value,
                            rlim_max: value,
                        },
                    ) != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        command
    }

    /// Drain stdout while the child runs. No unbounded wait_with_output, no
    /// reader thread left behind on cancellation, and no stderr pipe to fill.
    fn collect(
        child: &mut Child,
        limit: usize,
        timeout: Duration,
        live: impl Fn() -> bool,
    ) -> Result<Vec<u8>> {
        let result = (|| {
            let mut pipe = child
                .stdout
                .take()
                .context("Missing video decoder output")?;
            let deadline = Instant::now() + timeout;
            let mut bytes = Vec::with_capacity(limit);
            let mut chunk = [0u8; 32 * 1024];
            let mut poll = libc::pollfd {
                fd: pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let mut eof = false;
            loop {
                ensure!(live(), "Video preview cancelled");
                ensure!(
                    Instant::now() < deadline,
                    "Video preview timed out. Open in a video player."
                );
                if eof {
                    if let Some(status) = child.try_wait()? {
                        ensure!(
                            status.success(),
                            "FFmpeg could not decode this video. Open in a video player."
                        );
                        return Ok(bytes);
                    }
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
                // SAFETY: one valid pollfd, with a live, exclusively read pipe.
                let ready = unsafe { libc::poll(&mut poll, 1, 15) };
                if ready < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error.into());
                }
                if ready == 0 {
                    continue;
                }
                let count = pipe.read(&mut chunk)?;
                ensure!(count <= limit - bytes.len(), "Video frame too large");
                bytes.extend_from_slice(&chunk[..count]);
                eof = count == 0;
            }
        })();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    }

    fn frame(mut bytes: Vec<u8>, edge: usize) -> Result<image::RgbImage> {
        let header = &bytes[..bytes.len().min(HEADER_LIMIT)];
        let end = header
            .windows(5)
            .position(|v| v == b"\n255\n")
            .context("No video frame")?;
        let dimensions = std::str::from_utf8(&header[..end])?
            .strip_prefix("P6\n")
            .and_then(|s| s.split_once(' '))
            .context("Invalid video frame")?;
        let w = dimensions.0.parse::<usize>()?;
        let h = dimensions.1.parse::<usize>()?;
        ensure!(
            (1..=edge).contains(&w)
                && (1..=edge).contains(&h)
                && bytes.len() == end + 5 + w * h * 3,
            "Invalid video frame size"
        );
        bytes.copy_within(end + 5.., 0);
        bytes.truncate(w * h * 3);
        image::RgbImage::from_raw(w as u32, h as u32, bytes).context("Incomplete video frame")
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::symlink;

        fn photo(path: &Path) -> Photo {
            let metadata = path.metadata().unwrap();
            Photo {
                path: path.to_owned(),
                id: -1,
                size_bytes: metadata.len(),
                modified_at: metadata
                    .modified()
                    .unwrap()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as i64,
                ..Default::default()
            }
        }

        #[test]
        fn import_only_visible_movies_and_camera_thumbnails_are_distinct() {
            let mut p = Photo {
                id: -1,
                path: "/card/clip".into(),
                size_bytes: 80_000,
                ..Default::default()
            };
            assert!(grid_pass(&p, GridPass::Import) == Some(GridPass::ImportVideo));
            assert!(grid_pass(&p, GridPass::Ahead).is_none());
            p.path.set_extension("THM");
            assert!(grid_pass(&p, GridPass::Import) == Some(GridPass::Import));
            p.path.set_extension("ORF");
            assert!(grid_pass(&p, GridPass::Import) == Some(GridPass::Import));
            p.path.set_extension("mov");
            p.id = 1;
            assert!(grid_pass(&p, GridPass::Import).is_none());
            p.id = -1;
            p.source = crate::model::PhotoSource::Remote(crate::model::RemoteSource {
                device_id: "test".into(),
                root_id: "source".into(),
                volume_id: "card".into(),
                relative_path: "clip.mov".into(),
                size_bytes: p.size_bytes,
                modified_at: 0,
                companion_path: None,
                companion_size_bytes: 0,
                companion_modified_at: 0,
                available: true,
            });
            assert!(grid_pass(&p, GridPass::Import).is_none());
            assert!(!local_movie(&p));
        }

        #[test]
        fn generic_requests_full_and_over_budget_jobs_cannot_launch_a_decoder() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("sample.mov");
            fs::write(&path, b"\0\0\0\x20ftypqt  ").unwrap();
            let p = photo(&path);
            let pipeline = MediaPipeline::new(dir.path().join("cache"), 64 * MIB);
            let mut task = Task {
                key: photo_key(&p, PreviewKind::Fit),
                generation: 0,
                sequence: 0,
                grid: GridPass::Other,
            };
            let error = |task: &Task| decode(&pipeline.shared, task).err().unwrap().to_string();
            assert!(error(&task).contains("Local Import"));
            task.grid = GridPass::ImportVideo;
            task.key.kind = PreviewKind::Full;
            assert!(error(&task).contains("full resolution"));
            task.key.kind = PreviewKind::Thumbnail;
            assert!(error(&task).contains("memory"));
            let busy = pipeline.shared.state.lock().unwrap();
            assert!(!pipeline.retry_import_video(&p));
            assert_eq!(busy.stats.source_reads, 0);
            assert!(busy.pending.is_empty());
        }

        #[test]
        fn refuse_links_special_files_changed_sources_and_non_movie_inputs() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("movie.mp4");
            fs::write(&path, b"#EXTM3U\nhttps://example.invalid/segment.ts").unwrap();
            let source = photo_key(&photo(&path), PreviewKind::Thumbnail).source;
            let original = open_local(&source).unwrap();
            assert!(demuxer(&fs::read(&path).unwrap()).is_none());
            assert!(demuxer(b"ffconcat version 1.0\nfile '/tmp/example'").is_none());
            assert!(demuxer(b"\0\0\0\x20ftypheic").is_none());
            let link = dir.path().join("symlink");
            symlink(&path, &link).unwrap();
            assert!(
                open_local(&SourceKey {
                    path: link,
                    ..source.clone()
                })
                .is_err()
            );
            let parent = dir.path().join("linked-parent");
            symlink(dir.path(), &parent).unwrap();
            assert!(
                open_local(&SourceKey {
                    path: parent.join("movie.mp4"),
                    ..source.clone()
                })
                .is_err()
            );
            let fifo = dir.path().join("fifo.mp4");
            let name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
            // SAFETY: valid NUL-terminated temporary filename.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            assert!(
                open_local(&SourceKey {
                    path: fifo,
                    ..source.clone()
                })
                .is_err()
            );
            fs::rename(&path, dir.path().join("moved")).unwrap();
            fs::write(&path, b"replacement").unwrap();
            assert!(open_local(&source).is_err());
            assert_eq!(original.metadata().unwrap().len(), source.size);
        }

        #[test]
        fn only_a_single_complete_bounded_rgb_frame_is_accepted() {
            let good = b"P6\n2 1\n255\n\xff\x80\0\0\0\xff";
            assert_eq!(frame(good.to_vec(), 2).unwrap().dimensions(), (2, 1));
            assert!(frame(good.to_vec(), 1).is_err());
            assert!(frame(good[..good.len() - 1].to_vec(), 2).is_err());
            assert!(frame(good.repeat(2), 2).is_err());
            assert!(frame(b"P6\n0 1\n255\n".to_vec(), 2).is_err());
            assert!(frame(b"P6\n99999999999 99999999999\n255\n".to_vec(), 384).is_err());
        }

        #[test]
        fn timeout_cancellation_and_output_limit_kill_and_reap_the_decoder() {
            for (program, arg, live, reason) in [
                ("/usr/bin/sleep", "5", true, "timed out"),
                ("/usr/bin/sleep", "5", false, "cancelled"),
                ("/usr/bin/yes", "frame", true, "too large"),
            ] {
                let mut child = Command::new(program)
                    .arg(arg)
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let timeout = if program.ends_with("yes") {
                    Duration::from_secs(2)
                } else {
                    Duration::from_millis(20)
                };
                let error = collect(&mut child, 16, timeout, || live).unwrap_err();
                assert!(error.to_string().contains(reason), "{error}");
                assert!(child.try_wait().unwrap().is_some());
                // SAFETY: query this specific test child without blocking.
                assert_eq!(
                    unsafe {
                        libc::waitpid(child.id() as i32, std::ptr::null_mut(), libc::WNOHANG)
                    },
                    -1
                );
                assert_eq!(
                    io::Error::last_os_error().raw_os_error(),
                    Some(libc::ECHILD)
                );
            }
        }

        fn wait_for(pipeline: &MediaPipeline, p: &Photo, kind: PreviewKind) -> Arc<Preview> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(preview) = pipeline.get_photo(p, kind) {
                    return preview;
                }
                assert!(Instant::now() < deadline, "timed out decoding {kind:?}");
                if let Some(error) = pipeline.photo_error(p, kind) {
                    panic!("{}", error.message);
                }
                pipeline.wait_for_change(Duration::from_millis(10));
            }
        }

        #[test]
        fn real_ffmpeg_import_grid_loupe_and_disk_cache_on_a_large_renamed_clip() {
            if !Path::new(FFMPEG).is_file() {
                eprintln!("Optional local FFmpeg is not installed");
                return;
            }
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("-a film; [$].bin");
            assert!(
                Command::new(FFMPEG)
                    .env_clear()
                    .args([
                        "-nostdin",
                        "-v",
                        "error",
                        "-f",
                        "lavfi",
                        "-i",
                        "color=c=red:size=640x360:rate=2:duration=1",
                        "-threads",
                        "1",
                        "-c:v",
                        "mpeg4",
                        "-f",
                        "mp4",
                    ])
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
            // Sparse padding exceeds the still-image safety limit. The movie
            // must stay on its descriptor, never in the source byte cache.
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(SOURCE_LIMIT + 1)
                .unwrap();
            let p = photo(&path);
            let cache = dir.path().join("cache");
            let pipeline = MediaPipeline::new(cache.clone(), 384 * MIB);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !pipeline.request_import_thumbnails(std::iter::once(&p), std::iter::empty(), true)
            {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            let small = wait_for(&pipeline, &p, PreviewKind::Thumbnail);
            assert_eq!((small.width, small.height), (384, 216));
            assert!(small.rgba[0] > 220 && small.rgba[1] < 20);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !pipeline.request_import_video(&p, true) {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            let fit = wait_for(&pipeline, &p, PreviewKind::Fit);
            assert_eq!((fit.width, fit.height), (640, 360));
            assert!(pipeline.get_photo(&p, PreviewKind::Full).is_none());
            // The UI's nonblocking stats() returns zeros under contention.
            // Check one consistent snapshot even if a worker is finishing.
            {
                let state = pipeline.shared.state.lock().unwrap();
                assert!(state.sources.is_empty());
                assert_eq!(state.stats.source_reads, 2);
                assert!(state.stats.peak_estimated_bytes <= 384 * MIB);
            }
            assert!(pipeline.shutdown(Duration::from_secs(3)));
            let warm = MediaPipeline::new(cache, 384 * MIB);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !warm.request_import_video(&p, true) {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            let cached = wait_for(&warm, &p, PreviewKind::Fit);
            assert_eq!(cached.rgba, fit.rgba);
            let stats = warm.shared.state.lock().unwrap().stats;
            assert_eq!(stats.disk_hits, 1);
            assert_eq!(stats.source_reads, 0);
            assert_eq!(photo(&path).modified_at, p.modified_at);
        }
    }
}
