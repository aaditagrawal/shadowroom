//! Original and XMP exports share a bounded queue of file syncs. The export
//! worker owns naming, copies, verification, rollback and ordered reporting.
//! The scoped helpers only sync handles that worker opened exclusively.
use super::*;
use crossbeam_channel::{Receiver, Sender, bounded};
use std::time::{Duration, Instant};

// A large file or an unusually large group is still streamed by itself.
// The queue holds handles and digests, never full-size file contents.
const WINDOW: usize = 64;
const BYTE_LIMIT: u64 = 32 * 1024 * 1024;
const AGE_LIMIT: Duration = Duration::from_millis(100);

pub(super) type SyncFile<'a> = dyn Fn(&Path, &fs::File) -> Result<()> + Sync + 'a;
type Name<'a> = (&'a Path, &'a OsStr);

struct SyncJob {
    file: Arc<fs::File>,
    path: PathBuf,
    done: Sender<Result<()>>,
}

fn sync_output(path: &Path, file: &fs::File, sync: &SyncFile<'_>) -> Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sync(path, file)))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("Export sync worker panicked")))
}

impl SyncJob {
    fn run(self, sync: &SyncFile<'_>) {
        let result = sync_output(&self.path, &self.file, sync);
        // Release the helper's handle before rollback can run on the caller.
        drop(self.file);
        let _ = self.done.send(result);
    }
}

struct Written {
    bytes: u64,
    hash: blake3::Hash,
    source: Option<fs::Metadata>,
    target: fs::Metadata,
    sync: Receiver<Result<()>>,
}

struct Group<'a> {
    key: Name<'a>,
    stem: OsString,
    members: Vec<GroupMember>,
    generated: bool,
    report: GroupReport,
    reservation: Option<Reservation>,
    written: Vec<Result<Written>>,
}

fn xmp(p: &Photo) -> String {
    let rating = if p.flag == Flag::Reject {
        -1
    } else {
        i32::from(p.rating)
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:shadowroom=\"https://shadowroom.app/ns/1.0/\" xmp:Rating=\"{rating}\" xmp:Label=\"{}\" shadowroom:Flag=\"{}\" shadowroom:PriorRating=\"{}\"/></rdf:RDF></x:xmpmeta>\n",
        p.label.as_str(),
        p.flag.as_str(),
        p.rating,
    )
}

impl<'a> Group<'a> {
    fn new(photo: &'a Photo, target: &'a Path, generated: bool, cache: &mut SidecarCache) -> Self {
        let mut report = GroupReport {
            photo_id: photo.id,
            original: photo.path.clone(),
            basename: None,
            status: GroupStatus::Failed,
            error: None,
            files: Vec::new(),
        };
        let stem = photo
            .path
            .file_stem()
            .unwrap_or_else(|| OsStr::new("photo"));
        let (key, stem, members) = if generated {
            // Preserve unique_file's extension handling, including dotfiles.
            let key = photo.path.file_stem().unwrap_or_default();
            let name = format!("{}.xmp", key.to_string_lossy());
            let path = Path::new(&name);
            let member = GroupMember {
                source: photo.path.clone(),
                suffix: if path.extension().is_some() {
                    ".xmp".into()
                } else {
                    OsString::new()
                },
                kind: FileKind::Sidecar,
            };
            (
                key,
                path.file_stem().unwrap_or_default().to_owned(),
                vec![member],
            )
        } else {
            let members = group_members(photo, cache).unwrap_or_else(|error| {
                report.error = Some(format!("{error:#}"));
                std::iter::once(&photo.path)
                    .chain(photo.companion_path.iter())
                    .map(|source| GroupMember {
                        source: source.clone(),
                        suffix: OsString::new(),
                        kind: FileKind::Media,
                    })
                    .collect()
            });
            (
                photo.path.file_name().unwrap_or_default(),
                stem.to_owned(),
                members,
            )
        };
        report.files = members
            .iter()
            .map(|member| FileReport {
                source: member.source.clone(),
                destination: None,
                kind: member.kind,
                status: FileStatus::NotAttempted,
                bytes: 0,
                blake3: None,
                output_retained: false,
                error: None,
            })
            .collect();
        Self {
            key: (target, key),
            stem,
            members,
            generated,
            report,
            reservation: None,
            written: Vec::new(),
        }
    }

    fn reserve(&self, candidates: impl Iterator<Item = usize>) -> Result<Option<Reservation>> {
        reserve_group(
            self.key.0,
            &self.stem,
            &self.members,
            self.generated,
            candidates,
        )
    }

    fn may_block_part(&self, other: &Self) -> bool {
        // Suffixes only append to stems. Unrelated camera names can still
        // share a batch when exporting a second time into a full folder.
        // For non-ASCII, leave normalization and case folding to the disk.
        let a = self.stem.as_encoded_bytes();
        let b = other.stem.as_encoded_bytes();
        let common = a.len().min(b.len());
        if a.is_ascii() && b.is_ascii() && !a[..common].eq_ignore_ascii_case(&b[..common]) {
            return false;
        }
        !self.same_names(other)
    }

    fn same_names(&self, other: &Self) -> bool {
        self.key == other.key
            && self
                .members
                .iter()
                .map(|m| &m.suffix)
                .eq(other.members.iter().map(|m| &m.suffix))
    }

    fn assign(&mut self, reservation: Reservation) {
        self.report.basename = Some(reservation.basename.to_string_lossy().into_owned());
        for (file, output) in self.report.files.iter_mut().zip(&reservation.outputs) {
            file.destination = Some(output.path.clone());
        }
        self.reservation = Some(reservation);
    }

    fn write(&mut self, xml: Option<&[u8]>, jobs: &Sender<SyncJob>, sync: &SyncFile<'_>) -> u64 {
        let mut bytes = 0u64;
        let reservation = self.reservation.as_ref().unwrap();
        for (member, output) in self.members.iter().zip(&reservation.outputs) {
            let write = || -> Result<Written> {
                let file = output.file.as_ref().unwrap();
                let mut writer = file.as_ref();
                let (size, hash, source) = if let Some(xml) = xml {
                    writer.write_all(xml)?;
                    (xml.len() as u64, blake3::hash(xml), None)
                } else {
                    let (source, hash) = copy_source(&member.source, &mut writer, || Ok(()))?;
                    (source.len(), hash, Some(source))
                };
                let target = file.metadata()?;
                let (done, result) = bounded(1);
                let job = SyncJob {
                    file: file.clone(),
                    path: output.path.clone(),
                    done,
                };
                if let Err(unsent) = jobs.send(job) {
                    // Single input or no worker could be started.
                    unsent.0.run(sync);
                }
                Ok(Written {
                    bytes: size,
                    hash,
                    source,
                    target,
                    sync: result,
                })
            };
            let result = write();
            if let Ok(written) = &result {
                bytes = bytes.saturating_add(written.bytes);
            }
            let failed = result.is_err();
            self.written.push(result);
            if failed {
                break;
            }
        }
        bytes
    }

    /// A failed group may have freed a lower suffix before a later group
    /// reaches the front of the queue. Try only those lower names. Copy from
    /// our verified output, never re-read a possibly changing original.
    fn close_gap(&mut self, numbers: &ExportNumbers, sync: &SyncFile<'_>) -> Result<()> {
        let number = self.reservation.as_ref().unwrap().number;
        if number == 0 {
            return Ok(());
        }
        let Some(mut lower) = self.reserve(numbers.candidates().take_while(|&n| n < number))?
        else {
            return Ok(());
        };
        let old = &mut self.reservation.as_mut().unwrap().outputs;
        let replace = (|| -> Result<()> {
            for ((output, original), result) in lower.outputs.iter().zip(&*old).zip(&self.written) {
                let written = result.as_ref().expect("verified output");
                let mut writer = output.file.as_deref().unwrap();
                let (before, hash) = copy_source(&original.path, &mut writer, || Ok(()))?;
                anyhow::ensure!(
                    same_snapshot(&written.target, &before) && hash == written.hash,
                    "Reserved export changed while filling a suffix gap: {}",
                    original.path.display()
                );
                let stamp = writer.metadata()?;
                sync_output(&output.path, writer, sync)?;
                verify_reserved(output, &stamp, written.bytes, &hash)?;
            }
            let cleanup = rollback_outputs(old);
            anyhow::ensure!(
                cleanup.is_empty(),
                "Could not release provisional names: {cleanup:?}"
            );
            Ok(())
        })();
        if let Err(error) = replace {
            let cleanup = rollback_outputs(&mut lower.outputs);
            if !cleanup.is_empty() {
                bail!("{error:#}; could not remove replacement reservations: {cleanup:?}");
            }
            return Err(error);
        }
        self.assign(lower);
        Ok(())
    }

    fn finish(
        mut self,
        numbers: &mut ExportNumbers,
        gap: bool,
        sync: &SyncFile<'_>,
    ) -> GroupReport {
        let Some(reservation) = &self.reservation else {
            return self.report;
        };
        // Drain every outstanding handle, including those after a failure.
        // Member order, never completion order, decides the reported error.
        for result in &mut self.written {
            if let Ok(written) = result
                && let Err(error) = written
                    .sync
                    .recv()
                    .context("Export sync stopped")
                    .and_then(|r| r)
            {
                *result = Err(error);
            }
        }
        let mut failure = None;
        for (index, result) in self.written.iter().enumerate() {
            let file = &mut self.report.files[index];
            let verified = match result {
                Err(error) => Err(format!("{error:#}")),
                Ok(written) => verify_reserved(
                    &reservation.outputs[index],
                    &written.target,
                    written.bytes,
                    &written.hash,
                )
                .and_then(|_| {
                    if let Some(before) = &written.source {
                        anyhow::ensure!(
                            same_snapshot(before, &fs::symlink_metadata(&file.source)?),
                            "Source changed before export verification"
                        );
                    }
                    Ok(written)
                })
                .map_err(|error| format!("{error:#}")),
            };
            match verified {
                Ok(written) => {
                    file.status = FileStatus::Verified;
                    file.bytes = written.bytes;
                    file.blake3 = Some(written.hash.to_hex().to_string());
                    file.output_retained = true;
                }
                Err(mut message) => {
                    if !self.generated {
                        message = format!("{}: {message}", file.source.display());
                    }
                    file.status = FileStatus::Failed;
                    file.error = Some(message.clone());
                    failure.get_or_insert(message);
                }
            }
        }
        if failure.is_none()
            && gap
            && let Err(error) = self.close_gap(numbers, sync)
        {
            failure = Some(format!("{error:#}"));
        }
        let mut reservation = self.reservation.take().unwrap();
        if let Some(error) = failure {
            let cleanup = rollback_outputs(&mut reservation.outputs);
            for file in &mut self.report.files {
                file.output_retained = false;
                if file.status == FileStatus::Verified {
                    file.status = FileStatus::RolledBack;
                }
                if let Some((_, message)) = cleanup
                    .iter()
                    .find(|(failed, _)| Some(failed) == file.destination.as_ref())
                {
                    file.status = FileStatus::CleanupFailed;
                    file.output_retained = true;
                    file.error = Some(message.clone());
                }
            }
            self.report.error = Some(if cleanup.is_empty() {
                error
            } else {
                format!(
                    "{error}; {} output cleanup operations failed: {cleanup:?}",
                    cleanup.len()
                )
            });
        } else {
            numbers.verified(reservation.number);
            self.report.status = GroupStatus::Verified;
        }
        self.report
    }
}

fn verify_reserved(
    output: &ReservedOutput,
    snapshot: &fs::Metadata,
    bytes: u64,
    hash: &blake3::Hash,
) -> Result<()> {
    let path = &output.path;
    let file = crate::fsutil::open_regular(path)?;
    anyhow::ensure!(
        same_snapshot(snapshot, &file.metadata()?),
        "Reserved export changed before verification: {}",
        path.display()
    );
    verify_contents(file, path, bytes, hash)?;
    anyhow::ensure!(
        same_snapshot(snapshot, &output.file.as_ref().unwrap().metadata()?)
            && same_snapshot(snapshot, &fs::symlink_metadata(path)?),
        "Reserved export changed during verification: {}",
        path.display()
    );
    Ok(())
}

#[derive(Default)]
struct Batch<'a> {
    names: HashMap<Name<'a>, ExportNumbers>,
    pending: Vec<Group<'a>>,
    bytes: u64,
    files: usize,
}

impl<'a> Batch<'a> {
    fn drain(&mut self, sync: &SyncFile<'_>, emit: &mut impl FnMut(GroupReport)) {
        let mut gap = false;
        for group in self.pending.drain(..) {
            let numbers = self.names.get_mut(&group.key).unwrap();
            let report = group.finish(numbers, gap, sync);
            gap |= report.status == GroupStatus::Failed;
            emit(report);
        }
        self.files = 0;
        self.bytes = 0;
    }

    fn reserve(&mut self, group: &Group<'a>) -> Result<Option<Reservation>> {
        // Save one descriptor for reading sources and reopening the output
        // to verify it. Drop the spare immediately after reservation. A
        // crowded process can still finish the older groups and retry.
        let _reader_slot = self
            .pending
            .first()
            .and_then(|group| group.reservation.as_ref())
            .and_then(|reserved| reserved.outputs.first())
            .and_then(|output| output.file.as_deref())
            .map(fs::File::try_clone)
            .transpose()?;
        let numbers = self.names.entry(group.key).or_default();
        // A pending JPG+XMP can block just the XMP of a NEF+XMP. If the
        // JPG then fails, a third, standalone NEF must not have taken the
        // earlier pair's name. Settle the batch at a collision unless all
        // possible blockers reserve the exact same set of names. With a
        // single output, a blocked candidate is always blocked in full.
        if group.members.len() > 1 && self.pending.iter().any(|p| p.may_block_part(group)) {
            return group.reserve(numbers.candidates().take(1));
        }
        // Identical groups in this window just probed the same occupied
        // prefix. Recheck external gaps after each drain, and immediately
        // on rollback in close_gap. Never skip a gap for a different pair.
        let start = self
            .pending
            .iter()
            .rev()
            .find(|p| p.same_names(group))
            .and_then(|p| p.reservation.as_ref())
            .map_or(0, |reserved| reserved.number + 1);
        group.reserve(numbers.candidates_from(start))
    }
}

fn needs_drain(reservation: &Result<Option<Reservation>>) -> bool {
    match reservation {
        Ok(None) => true,
        // Draining can free a descriptor or a shorter filename when a
        // provisional suffix exceeds the filesystem's limit. Retry I/O
        // errors once, but always surface a failed reservation cleanup.
        Err(error) => error.is::<std::io::Error>(),
        _ => false,
    }
}

pub(super) fn deliver(plan: &ExportPlan, sync: &SyncFile<'_>, mut emit: impl FnMut(GroupReport)) {
    std::thread::scope(|scope| {
        let (jobs, work) = bounded::<SyncJob>(WINDOW);
        let mut work = (plan.photos.len() > 1).then_some(work);
        let mut workers = 0;
        // Match the number of outstanding files. A shoot of large RAWs
        // may only need one helper.
        let mut grow_pool = |files: usize| {
            while let Some(receiver) = &work
                && workers < files.min(WINDOW)
            {
                let receiver = receiver.clone();
                let worker = std::thread::Builder::new().name("shadowroom-export-sync".into());
                if worker
                    .spawn_scoped(scope, move || {
                        for job in receiver {
                            job.run(sync);
                        }
                    })
                    .is_err()
                {
                    // If no helper started, dropping the last receiver
                    // makes each send fall back to an inline sync.
                    work = None;
                    break;
                }
                workers += 1;
            }
        };
        let mut cache = SidecarCache::default();
        let mut batch = Batch::default();
        let mut since = Instant::now();
        let videos = plan.videos_to();
        let generated = plan.kind == ExportKind::Xmp;
        for photo in &plan.photos {
            let destination = videos
                .filter(|_| crate::videos::is_video(&photo.path))
                .unwrap_or(&plan.destination);
            let mut group = Group::new(photo, destination, generated, &mut cache);
            let size = if generated {
                0
            } else {
                photo.size_bytes.saturating_add(photo.companion_size_bytes)
            };
            if !batch.pending.is_empty()
                && (batch.files + group.members.len() > WINDOW
                    || batch.bytes.saturating_add(size) > BYTE_LIMIT
                    || since.elapsed() >= AGE_LIMIT)
            {
                batch.drain(sync, &mut emit);
            }
            if group.report.error.is_some() {
                batch.drain(sync, &mut emit);
                emit(group.report);
                continue;
            }
            let mut reservation = batch.reserve(&group);
            // Settle any ambiguous collision or retry the last allowed
            // suffix after earlier groups have released their reservations.
            if !batch.pending.is_empty() && needs_drain(&reservation) {
                batch.drain(sync, &mut emit);
                reservation = batch.reserve(&group);
            }
            let reserved = match reservation {
                Ok(Some(reserved)) => reserved,
                result => {
                    batch.drain(sync, &mut emit);
                    group.report.error = Some(match result {
                        Err(error) => format!("{error:#}"),
                        _ if generated => "Too many filename collisions".into(),
                        _ => "Too many filename collisions for export group".into(),
                    });
                    emit(group.report);
                    continue;
                }
            };
            if batch.pending.is_empty() {
                since = Instant::now();
            }
            batch.files += reserved.outputs.len();
            grow_pool(batch.files);
            group.assign(reserved);
            let xml = generated.then(|| xmp(photo));
            let bytes = group.write(xml.as_deref().map(str::as_bytes), &jobs, sync);
            batch.bytes = batch.bytes.saturating_add(bytes);
            let failed = group.written.last().is_some_and(Result::is_err);
            batch.pending.push(group);
            if failed || batch.files >= WINDOW || batch.bytes >= BYTE_LIMIT {
                batch.drain(sync, &mut emit);
            }
        }
        batch.drain(sync, &mut emit);
    });
}

#[cfg(test)]
pub(super) fn single(
    photo: &Photo,
    destination: &Path,
    cache: &mut SidecarCache,
    numbers: &mut ExportNumbers,
    generated: Option<&[u8]>,
) -> GroupReport {
    let mut group = Group::new(photo, destination, generated.is_some(), cache);
    let reservation = group.reserve(numbers.candidates()).unwrap().unwrap();
    group.assign(reservation);
    let (jobs, work) = bounded(1);
    drop(work);
    let sync = |_: &Path, file: &fs::File| Ok(file.sync_all()?);
    group.write(generated, &jobs, &sync);
    group.finish(numbers, false, &sync)
}

#[cfg(test)]
mod tests;
