//! Background-only disk LRU for rebuildable JPEG representations and sidecars.
use anyhow::Result;
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

/// How stale the recency stored in a file may be. A shorter time would write
/// to the disk for every cached photo shown.
const TOUCH_INTERVAL: Duration = Duration::from_secs(3600);

#[derive(Debug)]
pub struct DiskLru {
    dir: PathBuf,
    budget: AtomicU64,
    state: Mutex<Option<Entries>>,
}
#[derive(Debug)]
struct Entry {
    used: SystemTime,
    /// The recency stored as the file's modification time.
    stored: SystemTime,
    size: u64,
}
#[derive(Default, Debug)]
struct Entries {
    files: HashMap<PathBuf, Entry>,
    order: BTreeSet<(SystemTime, PathBuf)>,
    bytes: u64,
}
impl DiskLru {
    pub fn new(dir: PathBuf, bytes: u64) -> Self {
        Self {
            dir,
            budget: AtomicU64::new(bytes),
            state: Mutex::new(None),
        }
    }
    pub fn set_budget(&self, bytes: u64) -> Result<()> {
        self.defer_budget(bytes);
        self.update(&[])
    }
    /// Applies when the cache is next used, without listing the directory now.
    pub fn defer_budget(&self, bytes: u64) {
        self.budget.store(bytes, Ordering::Release);
    }
    /// Marks files that were just read as recently used.
    pub fn touch(&self, paths: &[&Path]) -> Result<()> {
        self.record(paths, false)
    }
    /// Accounts for files that were just written.
    pub fn update(&self, paths: &[&Path]) -> Result<()> {
        self.record(paths, true)
    }
    /// Called only by background cache readers/writers. One directory scan per
    /// cache instance; subsequent touches and eviction are O(log(cache entries)).
    fn record(&self, paths: &[&Path], written: bool) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let mut entries = Entries::default();
            for entry in fs::read_dir(&self.dir)? {
                let entry = entry?;
                let path = entry.path();
                if !matches!(
                    path.extension().and_then(|s| s.to_str()),
                    Some("jpg" | "json")
                ) {
                    continue;
                }
                let meta = entry.metadata()?;
                if !meta.is_file() {
                    continue;
                }
                let time = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                entries.bytes = entries.bytes.saturating_add(meta.len());
                entries.order.insert((time, path.clone()));
                entries.files.insert(
                    path,
                    Entry {
                        used: time,
                        stored: time,
                        size: meta.len(),
                    },
                );
            }
            *guard = Some(entries);
        }
        let entries = guard.as_mut().unwrap();
        for path in paths {
            let time = SystemTime::now();
            if !written
                && let Some(entry) = entries.files.get_mut(*path)
                && time
                    .duration_since(entry.stored)
                    .is_ok_and(|age| age < TOUCH_INTERVAL)
            {
                let mut key = (entry.used, path.to_path_buf());
                entries.order.remove(&key);
                entry.used = time;
                key.0 = time;
                entries.order.insert(key);
                continue;
            }
            if let Some(entry) = entries.files.remove(*path) {
                entries.order.remove(&(entry.used, path.to_path_buf()));
                entries.bytes = entries.bytes.saturating_sub(entry.size);
            }
            if let Ok(meta) = fs::metadata(path) {
                // Persist recency across app/agent restarts without a database.
                if let Ok(file) = fs::File::open(path) {
                    let _ = file.set_modified(time);
                }
                entries.bytes = entries.bytes.saturating_add(meta.len());
                entries.order.insert((time, path.to_path_buf()));
                entries.files.insert(
                    path.to_path_buf(),
                    Entry {
                        used: time,
                        stored: time,
                        size: meta.len(),
                    },
                );
            }
        }
        while entries.bytes > self.budget.load(Ordering::Acquire) {
            let Some((time, path)) = entries.order.first().cloned() else {
                break;
            };
            // Keep failed removals accounted for and report an actionable error.
            match fs::remove_file(&path) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
            entries.order.remove(&(time, path.clone()));
            if let Some(entry) = entries.files.remove(&path) {
                entries.bytes = entries.bytes.saturating_sub(entry.size);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touches_keep_order_without_writing_and_a_deferred_budget_applies_on_use() {
        let dir = tempfile::tempdir().unwrap();
        let old = SystemTime::now() - TOUCH_INTERVAL * 3;
        let paths: Vec<_> = (0..4)
            .map(|i| {
                let path = dir.path().join(format!("{i}.jpg"));
                fs::write(&path, [0; 10]).unwrap();
                let file = fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(old + Duration::from_secs(i)).unwrap();
                path
            })
            .collect();
        let stored = |i: usize| fs::metadata(&paths[i]).unwrap().modified().unwrap();
        let cache = DiskLru::new(dir.path().to_path_buf(), 1000);
        // The first use in hours is worth a write, the next one is not.
        cache.touch(&[&paths[0]]).unwrap();
        let written = stored(0);
        assert!(written > old + TOUCH_INTERVAL);
        cache.touch(&[&paths[1]]).unwrap();
        cache.touch(&[&paths[0]]).unwrap();
        assert_eq!(stored(0), written);
        cache.defer_budget(20);
        assert!(paths.iter().all(|path| path.exists()));
        cache.touch(&[]).unwrap();
        let left: Vec<_> = paths.iter().map(|path| path.exists()).collect();
        assert_eq!(left, [true, true, false, false]);
        cache.touch(&[&paths[1]]).unwrap();
        cache.set_budget(10).unwrap();
        assert!(!paths[0].exists() && paths[1].exists());
        // A larger file at the same path is counted anew.
        fs::write(&paths[1], [0; 11]).unwrap();
        cache.update(&[&paths[1]]).unwrap();
        assert!(!paths[1].exists());
    }
}
