//! What the Import page's filters and session counts read of each capture:
//! narrow arrays parallel to `ImportUi::items`, whose records are hundreds of
//! bytes each. A filter or gap change walks these and no hash map.
use super::ImportMedia;
use shadowroom::{
    ingest::{IngestGroup, TimeGroup},
    kernels::desktop::{self as kernels, SessionCounts},
};
use std::collections::HashMap;

/// The first three are the bits `sr_import_view` reads.
const SHOWN: u8 = 1;
const CHECKED: u8 = 2;
const VIDEO: u8 = 4;
/// In the library already, by the import history alone.
const SEEN: u8 = 8;

const NONE: u32 = u32::MAX;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Default)]
pub(super) struct Captures {
    pub ids: Vec<usize>,
    pub bytes: Vec<u64>,
    flags: Vec<u8>,
    /// Camera clock, in milliseconds.
    times: Vec<i64>,
    /// Every session of the scan, whatever is shown; [`NONE`] before the
    /// sessions are known.
    session: Vec<u32>,
    /// The day of each session, as an index into `days`.
    session_days: Vec<u32>,
    pub days: Vec<String>,
    /// The (day, session) row that lists each session, if any.
    rows: Vec<Option<(usize, usize)>>,
}

impl Captures {
    pub fn push(&mut self, group: &IngestGroup, time: chrono::NaiveDateTime, shown: bool) {
        self.ids.push(group.id);
        self.bytes.push(group.bytes());
        self.flags.push(
            u8::from(shown) * SHOWN
                | u8::from(group.kind == "video") * VIDEO
                | u8::from(group.seen.is_some()) * SEEN,
        );
        self.times.push(milliseconds(time));
        self.session.push(NONE);
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn swap(&mut self, a: usize, b: usize) {
        self.ids.swap(a, b);
        self.bytes.swap(a, b);
        self.flags.swap(a, b);
        self.times.swap(a, b);
        self.session.swap(a, b);
    }
    pub fn set_time(&mut self, index: usize, time: chrono::NaiveDateTime) {
        self.times[index] = milliseconds(time);
    }
    pub fn set_seen(&mut self, index: usize, seen: bool) {
        self.set(index, SEEN, seen);
    }
    pub fn set_checked(&mut self, index: usize, checked: bool) {
        self.set(index, CHECKED, checked);
    }
    pub fn uncheck_all(&mut self) {
        self.flags.iter_mut().for_each(|flags| *flags &= !CHECKED);
    }
    fn set(&mut self, index: usize, bit: u8, on: bool) {
        self.flags[index] = self.flags[index] & !bit | u8::from(on) * bit;
    }
    pub fn checked(&self, index: usize) -> bool {
        self.flags[index] & CHECKED != 0
    }
    pub fn video(&self, index: usize) -> bool {
        self.flags[index] & VIDEO != 0
    }
    /// The timeline row that counts a capture; none while it is hidden.
    pub fn row(&self, index: usize) -> Option<(usize, usize)> {
        let session = self.session[index] as usize;
        (self.flags[index] & SHOWN != 0)
            .then(|| self.rows.get(session).copied().flatten())
            .flatten()
    }

    /// Takes sessions in scan order, as [`shadowroom::ingest::timeline`]
    /// lists them.
    pub fn set_sessions(&mut self, groups: &[TimeGroup], lookup: &HashMap<usize, usize>) {
        self.session.fill(NONE);
        self.session_days.clear();
        self.days.clear();
        let mut days: HashMap<&str, u32> = HashMap::new();
        for (session, group) in groups.iter().enumerate() {
            let next = self.days.len() as u32;
            let day = *days.entry(&group.day).or_insert(next);
            if day == next {
                self.days.push(group.day.clone());
            }
            self.session_days.push(day);
            for index in group.ids.iter().filter_map(|id| lookup.get(id)) {
                self.session[*index] = session as u32;
            }
        }
    }
    /// The sessions of `ingest::timeline_from_times`, straight from the
    /// capture times. False leaves them to that.
    pub fn split_sessions(&mut self, gap_minutes: u32, day_start_hour: u8) -> bool {
        if !shadowroom::kernels::available() {
            return false;
        }
        let boundary = i64::from(day_start_hour) * 3_600_000;
        let day = |&time: &i64| {
            let day = time.div_euclid(DAY_MS) - i64::from(time.rem_euclid(DAY_MS) < boundary);
            day as i32
        };
        let days: Vec<i32> = self.times.iter().map(day).collect();
        let gap = i64::from(gap_minutes.max(1)) * 60_000;
        let Some((session, count)) = kernels::import_sessions(&self.times, &days, gap) else {
            return false;
        };
        let mut session_days = Vec::with_capacity(count);
        let mut names = Vec::new();
        let mut known: HashMap<i32, u32> = HashMap::new();
        for (index, &day) in days.iter().enumerate() {
            if session[index] as usize != session_days.len() {
                continue;
            }
            let next = names.len() as u32;
            let slot = *known.entry(day).or_insert(next);
            if slot == next {
                let Some(date) = chrono::DateTime::from_timestamp_millis(i64::from(day) * DAY_MS)
                else {
                    return false;
                };
                names.push(date.date_naive().to_string());
            }
            session_days.push(slot);
        }
        (self.session, self.session_days, self.days) = (session, session_days, names);
        true
    }

    /// Applies the filters: fills `visible` with the positions left and counts
    /// each session. `exact` are captures that a Deep Check found in the
    /// library, which are as little new as seen ones.
    pub fn show(
        &mut self,
        media: ImportMedia,
        new_only: bool,
        exact: impl Iterator<Item = usize>,
        visible: &mut Vec<usize>,
    ) -> Vec<SessionCounts> {
        // Hidden when any of these bits differs from what the filter wants.
        let (mask, wanted) = match media {
            ImportMedia::All => (0, 0),
            ImportMedia::Photos => (VIDEO, 0),
            ImportMedia::Videos => (VIDEO, VIDEO),
        };
        let mask = mask | u8::from(new_only) * SEEN;
        for flags in &mut self.flags {
            *flags = *flags & !SHOWN | u8::from(*flags & mask == wanted) * SHOWN;
        }
        if new_only {
            exact.for_each(|index| self.flags[index] &= !SHOWN);
        }
        let sessions = self.session_days.len();
        kernels::import_view(&self.flags, &self.times, &self.session, sessions, visible)
            .unwrap_or_else(|| self.count_sessions(visible))
    }
    fn count_sessions(&self, visible: &mut Vec<usize>) -> Vec<SessionCounts> {
        visible.clear();
        visible.reserve(self.flags.len());
        let mut sessions = vec![SessionCounts::default(); self.session_days.len()];
        for (index, &flags) in self.flags.iter().enumerate() {
            if flags & SHOWN == 0 {
                continue;
            }
            visible.push(index);
            let Some(found) = sessions.get_mut(self.session[index] as usize) else {
                continue;
            };
            let time = self.times[index];
            if found.shown == 0 || time < self.times[found.first as usize] {
                found.first = index as u32;
            }
            if found.shown == 0 || time > self.times[found.last as usize] {
                found.last = index as u32;
            }
            found.shown += 1;
            found.checked += u32::from(flags & CHECKED != 0);
            found.videos += u32::from(flags & VIDEO != 0);
        }
        sessions
    }

    pub fn session_day(&self, session: usize) -> usize {
        self.session_days[session] as usize
    }
    /// Where each session is listed now.
    pub fn list_sessions(&mut self, rows: Vec<Option<(usize, usize)>>) {
        self.rows = rows;
    }
}

fn milliseconds(time: chrono::NaiveDateTime) -> i64 {
    time.and_utc().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::super::{ImportMedia, responsive_tests::import_fixture};
    use super::{CHECKED, Captures, SHOWN};
    use crate::desktop::random_numbers;
    use shadowroom::ingest::{self, IngestGroup};
    use std::collections::{HashMap, HashSet};

    /// Reference for the page's days: folds gap-split [`ingest::TimeGroup`]s into a day → session hierarchy.
    ///
    /// `time_of` gives an id's wall-clock capture time, or `None` when the active
    /// filter hides it: hidden ids drop out of every count and time range, and a
    /// session or day left empty disappears. Days keep first-seen order (groups
    /// arrive in time order), and a day split across non-adjacent groups still
    /// gets one header.
    fn timeline_days(
        groups: &[ingest::TimeGroup],
        mut time_of: impl FnMut(usize) -> Option<chrono::NaiveDateTime>,
    ) -> Vec<ingest::TimelineDay> {
        let mut days: Vec<ingest::TimelineDay> = Vec::new();
        let mut by_day: HashMap<&str, usize> = HashMap::new();
        for group in groups {
            let mut session: Option<ingest::TimelineSession> = None;
            for &id in &group.ids {
                let Some(time) = time_of(id) else { continue };
                match &mut session {
                    Some(s) => {
                        s.start = s.start.min(time);
                        s.end = s.end.max(time);
                        s.ids.push(id);
                    }
                    None => {
                        session = Some(ingest::TimelineSession {
                            start: time,
                            end: time,
                            ids: vec![id],
                        });
                    }
                }
            }
            let Some(session) = session else { continue };
            let index = *by_day.entry(group.day.as_str()).or_insert_with(|| {
                days.push(ingest::TimelineDay {
                    day: group.day.clone(),
                    sessions: Vec::new(),
                });
                days.len() - 1
            });
            days[index].sessions.push(session);
        }
        days
    }

    /// Sessions and what a filter leaves of them, against the import
    /// library's own timeline.
    #[test]
    fn sessions_and_filters_match_the_ingest_timeline() {
        let mut random = random_numbers(10);
        let template = &import_fixture().items[0];
        for round in 0..200 {
            let count = [0, 1, 2, 30, 700][round % 5];
            let mut time = 1_764_200_000_000i64 - random(1 << 30) as i64 * 4_000;
            let mut captures = Captures::default();
            let mut lookup = HashMap::new();
            let mut times = Vec::new();
            for i in 0..count {
                // Mostly minutes apart, now and then out of order.
                time += [1_000, 40_000, 900_000, 4_000_000, -600_000][random(5)] * random(9) as i64
                    + random(1_000) as i64;
                let id = count - i;
                let mut group: IngestGroup = template.clone();
                group.id = id;
                group.kind = if random(4) == 0 { "video" } else { "photo" }.into();
                group.primary.size = random(1 << 30) as u64;
                let time = chrono::DateTime::from_timestamp_millis(time)
                    .unwrap()
                    .naive_utc();
                captures.push(&group, time, true);
                captures.set_checked(i, random(3) > 0);
                captures.set_seen(i, random(3) == 0);
                lookup.insert(id, i);
                times.push((id, time));
            }
            let (gap, day_start) = ([0, 1, 15, 60, 500][random(5)], random(24) as u8);
            let groups = ingest::timeline_from_times(times.iter().copied(), gap, day_start);
            let mut direct = captures.clone();
            captures.set_sessions(&groups, &lookup);
            if direct.split_sessions(gap, day_start) {
                assert_eq!(direct.session, captures.session, "round {round}");
                assert_eq!(direct.session_days, captures.session_days);
                assert_eq!(direct.days, captures.days);
            }
            // Captures can arrive before their session is known.
            if count > 2 {
                captures.session[count / 2] = super::NONE;
            }
            let exact: HashSet<usize> = (0..count).filter(|_| random(6) == 0).collect();
            for media in [ImportMedia::All, ImportMedia::Photos, ImportMedia::Videos] {
                for new_only in [false, true] {
                    let mut visible = vec![7; random(4)];
                    let exact_ones = exact.iter().copied();
                    let sessions = captures.show(media, new_only, exact_ones, &mut visible);
                    let mut again = Vec::new();
                    assert_eq!(sessions, captures.count_sessions(&mut again));
                    assert_eq!(visible, again);
                    let expected: Vec<usize> = (0..count)
                        .filter(|&i| {
                            let wanted = match media {
                                ImportMedia::All => true,
                                ImportMedia::Photos => !captures.video(i),
                                ImportMedia::Videos => captures.video(i),
                            };
                            let seen = captures.flags[i] & super::SEEN != 0;
                            wanted && !(new_only && (seen || exact.contains(&i)))
                        })
                        .collect();
                    assert_eq!(visible, expected);
                    let days = timeline_days(&groups, |id| {
                        let i = lookup[&id];
                        let known = captures.session[i] != super::NONE;
                        (known && captures.flags[i] & SHOWN != 0).then(|| times[i].1)
                    });
                    let listed = sessions.iter().filter(|s| s.shown > 0);
                    let ranges: Vec<_> = listed
                        .clone()
                        .map(|s| {
                            let [start, end] = [s.first, s.last].map(|i| times[i as usize].1);
                            (start, end, s.shown as usize, s.checked as usize)
                        })
                        .collect();
                    let mut expected: Vec<_> = days
                        .iter()
                        .flat_map(|day| &day.sessions)
                        .map(|s| {
                            let checked = s
                                .ids
                                .iter()
                                .filter(|id| captures.flags[lookup[id]] & CHECKED != 0);
                            (s.start, s.end, s.ids.len(), checked.count())
                        })
                        .collect();
                    // A day that comes back later is listed with its first part.
                    let mut ranges = ranges;
                    ranges.sort_unstable();
                    expected.sort_unstable();
                    assert_eq!(ranges, expected, "round {round}");
                }
            }
        }
    }
}
