//! Submission summaries of a recorded list, made once rather than
//! rediscovered by every submission-time walk.
//!
//! The summaries contain indices and bounds only: no memory is read or
//! copied here, and steps keep their original order. A refresh bound names
//! its first step, so it holds no extra reference to the resource. All
//! mutable access to the steps invalidates the summaries, including
//! refreshes inserted after a list closes (`host::heap_order` and
//! `HostList::take_coming`). Checking only the vector's length would miss a
//! replacement of the same length.

use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::ops::{Deref, DerefMut};
use crate::address_hash::AddressHash;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) step: usize,
    pub(crate) from: usize,
    pub(crate) to: usize,
}

pub(crate) const BLOCKED: u8 = 1;
pub(crate) const GPU_WRITE: u8 = 2;
pub(crate) const FILL: u8 = 4;
pub(crate) const COPY_OR_RUN: u8 = 8;
pub(crate) const TEXTURE: u8 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrontTouch {
    Refresh(usize, usize, usize),
    Write(usize),
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Description {
    /// Categories needed by submission readers.
    pub(crate) flags: u8,
    pub(crate) refresh: Option<(usize, usize, usize)>,
    pub(crate) front: Option<FrontTouch>,
}

#[derive(Default)]
struct FrontState {
    refresh: Option<usize>,
    written: bool,
}

#[derive(Default)]
pub(crate) struct Summary {
    pub(crate) refreshes: Vec<Span>,
    /// Ordered step indices used by `blocked_with`.
    pub(crate) blocked: Vec<usize>,
    /// Ordered step indices used by `declared_writes`.
    pub(crate) gpu_writes: Vec<usize>,
    /// Ordered step indices used by the beside-fill worker.
    pub(crate) fills: Vec<usize>,
    /// Ordered step indices for the texture prelude checks.
    pub(crate) textures: Vec<usize>,
    /// Per copy, the refresh span before its first write and that write.
    /// Later refreshes are ignored by `front_spans_into` within a part.
    pub(crate) front: Vec<FrontTouch>,
    /// Whether `joinable` can reject without walking the steps.
    pub(crate) has_copy_or_run: bool,
}

pub(crate) struct Steps<T> {
    items: Vec<T>,
    summary: Summary,
    places: HashMap<usize, usize, BuildHasherDefault<AddressHash>>,
    front_places: HashMap<usize, usize, BuildHasherDefault<AddressHash>>,
    front_states: Vec<FrontState>,
    valid: bool,
}

impl<T> Default for Steps<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            summary: Summary::default(),
            places: HashMap::default(),
            front_places: HashMap::default(),
            front_states: Vec::new(),
            valid: false,
        }
    }
}

impl<T> Steps<T> {
    /// Bounds in first-use order and step indices in recording order. The
    /// caller uses the same classifier for the lifetime of these steps.
    pub(crate) fn summarize(&mut self, classify: impl Fn(&T) -> Description) -> (&[T], &Summary) {
        if !self.valid {
            self.summary.refreshes.clear();
            self.summary.blocked.clear();
            self.summary.gpu_writes.clear();
            self.summary.fills.clear();
            self.summary.textures.clear();
            self.summary.front.clear();
            self.summary.has_copy_or_run = false;
            self.places.clear();
            self.front_places.clear();
            self.front_states.clear();
            let mut last = (0, 0);
            for (step, item) in self.items.iter().enumerate() {
                let description = classify(item);
                if description.flags & BLOCKED != 0 {
                    self.summary.blocked.push(step);
                }
                if description.flags & GPU_WRITE != 0 {
                    self.summary.gpu_writes.push(step);
                }
                if description.flags & FILL != 0 {
                    self.summary.fills.push(step);
                }
                if description.flags & TEXTURE != 0 {
                    self.summary.textures.push(step);
                }
                self.summary.has_copy_or_run |= description.flags & COPY_OR_RUN != 0;
                if let Some((key, from, to)) = description.refresh {
                    let at = if last.0 == key && key != 0 {
                        last.1
                    } else {
                        *self.places.entry(key).or_insert_with(|| {
                            self.summary.refreshes.push(Span { step, from, to });
                            self.summary.refreshes.len() - 1
                        })
                    };
                    last = (key, at);
                    let span = &mut self.summary.refreshes[at];
                    (span.from, span.to) = (span.from.min(from), span.to.max(to));
                }
                if let Some(touch) = description.front {
                    let key = match touch {
                        FrontTouch::Refresh(key, ..) | FrontTouch::Write(key) => key,
                    };
                    let at = *self.front_places.entry(key).or_insert_with(|| {
                        self.front_states.push(FrontState::default());
                        self.front_states.len() - 1
                    });
                    let state = &mut self.front_states[at];
                    match touch {
                        FrontTouch::Refresh(key, from, to) if !state.written => {
                            if let Some(event) = state.refresh {
                                let FrontTouch::Refresh(_, first, last) = &mut self.summary.front[event] else {
                                    unreachable!("a front refresh index names a write")
                                };
                                (*first, *last) = ((*first).min(from), (*last).max(to));
                            } else {
                                state.refresh = Some(self.summary.front.len());
                                self.summary.front.push(FrontTouch::Refresh(key, from, to));
                            }
                        }
                        FrontTouch::Write(key) if !state.written => {
                            state.written = true;
                            self.summary.front.push(FrontTouch::Write(key));
                        }
                        FrontTouch::Refresh(..) | FrontTouch::Write(..) => {}
                    }
                }
            }
            self.front_places.clear();
            self.front_states.clear();
            self.valid = true;
        }
        (&self.items, &self.summary)
    }

    /// As with the steps' own `Trim`: keep ordinary room, release a one-off
    /// peak at reset. The summary itself holds no resources to retire.
    pub(crate) fn trim_summary(&mut self) {
        let refreshes_keep = self.summary.refreshes.len().max(64);
        self.summary.refreshes.clear();
        if self.summary.refreshes.capacity() > 4 * refreshes_keep {
            self.summary.refreshes.shrink_to(2 * refreshes_keep);
        }
        for indices in [
            &mut self.summary.blocked,
            &mut self.summary.gpu_writes,
            &mut self.summary.fills,
            &mut self.summary.textures,
        ] {
            let keep = indices.len().max(64);
            indices.clear();
            if indices.capacity() > 4 * keep {
                indices.shrink_to(2 * keep);
            }
        }
        let front_keep = self.summary.front.len().max(64);
        self.summary.front.clear();
        if self.summary.front.capacity() > 4 * front_keep {
            self.summary.front.shrink_to(2 * front_keep);
        }
        self.places.clear();
        if self.places.capacity() > 4 * refreshes_keep {
            self.places.shrink_to(2 * refreshes_keep);
        }
        self.front_places.clear();
        self.front_states.clear();
        if self.front_places.capacity() > 4 * front_keep {
            self.front_places.shrink_to(2 * front_keep);
        }
        if self.front_states.capacity() > 4 * front_keep {
            self.front_states.shrink_to(2 * front_keep);
        }
        self.summary.has_copy_or_run = false;
        self.valid = false;
    }
}

impl<T> Deref for Steps<T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Vec<T> {
        &self.items
    }
}

impl<T> DerefMut for Steps<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        self.valid = false;
        &mut self.items
    }
}

impl<'a, T> IntoIterator for &'a Steps<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Entry = Option<(usize, usize, usize)>;

    fn classify(entry: &Entry) -> Description {
        Description {
            refresh: *entry,
            front: entry.map(|(key, from, to)| FrontTouch::Refresh(key, from, to)),
            ..Default::default()
        }
    }

    fn spans(steps: &mut Steps<Entry>) -> Vec<Span> {
        steps.summarize(classify).1.refreshes.to_vec()
    }

    // Independent whole-list scan, including the first index and its order.
    fn reference(steps: &[Entry]) -> Vec<Span> {
        let mut keys = Vec::new();
        let mut found: Vec<Span> = Vec::new();
        for (step, &entry) in steps.iter().enumerate() {
            if let Some((key, from, to)) = entry {
                if let Some(at) = keys.iter().position(|&k| k == key) {
                    found[at].from = found[at].from.min(from);
                    found[at].to = found[at].to.max(to);
                } else {
                    keys.push(key);
                    found.push(Span { step, from, to });
                }
            }
        }
        found
    }

    #[test]
    fn bounds_keep_first_use_order_and_empty_ranges() {
        let mut steps = Steps::default();
        steps.extend([None, Some((7, 40, 50)), Some((0, 8, 8)), Some((7, 1, 5)), Some((3, 10, 20))]);
        assert_eq!(spans(&mut steps), [
            Span { step: 1, from: 1, to: 50 },
            Span { step: 2, from: 8, to: 8 },
            Span { step: 4, from: 10, to: 20 },
        ]);
        let (_, cached) = steps.summarize(|_| panic!("a read of valid bounds must not scan steps"));
        assert_eq!(cached.refreshes.len(), 3);
    }

    #[test]
    fn late_insertions_replacements_and_reset_rebuild_bounds() {
        let mut steps = Steps::default();
        steps.extend([Some((1, 10, 20)), Some((2, 30, 40))]);
        assert_eq!(spans(&mut steps), reference(&steps));
        let _ = steps.summarize(|_| panic!("unchanged steps were scanned again"));
        // Heap-order refreshes inserted ahead of already closed steps.
        steps.splice(0..0, [Some((2, 1, 5))]);
        assert_eq!(spans(&mut steps), reference(&steps));
        // Same length, different identity and bounds.
        steps[0] = Some((3, 60, 70));
        assert_eq!(spans(&mut steps), reference(&steps));
        steps.drain(..1);
        assert_eq!(spans(&mut steps), reference(&steps));
        steps.trim_summary();
        steps.clear();
        steps.extend([Some((9, 100, 110)), None, Some((9, 90, 95))]);
        assert_eq!(spans(&mut steps), [Span { step: 0, from: 90, to: 110 }]);
    }

    #[test]
    fn summary_indices_keep_order_and_rebuild_after_mutation() {
        type Item = (u8, Option<(usize, usize, usize)>, Option<FrontTouch>);
        let classify = |item: &Item| Description { flags: item.0, refresh: item.1, front: item.2 };
        let mut steps = Steps::default();
        steps.extend([
            (BLOCKED | FILL, None, None),
            (0, Some((7, 10, 20)), Some(FrontTouch::Refresh(7, 10, 20))),
            (0, Some((7, 15, 30)), Some(FrontTouch::Refresh(7, 15, 30))),
            (GPU_WRITE, None, Some(FrontTouch::Write(7))),
            (0, Some((7, 100, 120)), Some(FrontTouch::Refresh(7, 100, 120))),
            (BLOCKED | COPY_OR_RUN, None, None),
            (BLOCKED | TEXTURE, None, None),
            (GPU_WRITE, None, Some(FrontTouch::Write(8))),
        ]);
        let (_, summary) = steps.summarize(classify);
        assert_eq!(summary.blocked, [0, 5, 6]);
        assert_eq!(summary.fills, [0]);
        assert_eq!(summary.gpu_writes, [3, 7]);
        assert_eq!(summary.textures, [6]);
        assert!(summary.has_copy_or_run);
        assert_eq!(summary.refreshes, [Span { step: 1, from: 10, to: 120 }]);
        assert_eq!(summary.front, [
            FrontTouch::Refresh(7, 10, 30),
            FrontTouch::Write(7),
            FrontTouch::Write(8),
        ]);

        steps[5].0 = 0;
        let (_, summary) = steps.summarize(classify);
        assert_eq!(summary.blocked, [0, 6]);
        assert!(!summary.has_copy_or_run);
    }

    #[test]
    fn cached_bounds_match_full_scans_through_mixed_mutations() {
        let mut steps = Steps::default();
        let mut seed = 0x1357_2468_u64;
        for round in 0..4000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let key = (seed as usize >> 8) % 31;
            let from = (seed as usize >> 16) % 4096;
            let entry = Some((key, from, from + round % 256));
            match seed % 7 {
                0 => steps.splice(0..0, [entry]).for_each(drop),
                1 if !steps.is_empty() => steps[0] = entry,
                2 if !steps.is_empty() => { steps.pop(); }
                3 => { steps.reverse(); }
                4 => steps.push(None),
                5 if steps.len() > 128 => { steps.trim_summary(); steps.clear(); }
                _ => steps.push(entry),
            }
            assert_eq!(spans(&mut steps), reference(&steps), "round {round}");
            let _ = steps.summarize(|_| panic!("unchanged steps were scanned again"));
        }
    }

    #[test]
    #[ignore = "a measurement, not a check"]
    fn refresh_bounds_preparation_cost() {
        use std::hint::black_box;
        use std::time::Instant;

        type FastMap<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<AddressHash>>;

        // Synthetic only: 64 lists, about 22,000 refreshes, 4,096 copies.
        // Model the two refresh scans at submission: the write-watch range
        // gather and the ordered front-span gather. This excludes refreshes,
        // GPU work, and all title execution.
        let mut lists: Vec<Steps<Entry>> = (0..64).map(|list| {
            let mut steps = Steps::default();
            for i in 0..512 {
                // Refreshes usually arrive in short runs for one copy, as
                // Batch::copy_spans' last-key fast path expects.
                steps.push((i % 3 != 0).then_some((list * 64 + i / 8, i * 4, i * 4 + 128)));
            }
            steps
        }).collect();
        let mut found = FastMap::<usize, (usize, usize)>::default();
        let gather = |lists: &mut [Steps<Entry>], cached, found: &mut FastMap<usize, (usize, usize)>| {
            found.clear();
            let mut note = |key, from, to| {
                let span = found.entry(key).or_insert((from, to));
                (span.0, span.1) = (span.0.min(from), span.1.max(to));
            };
            for list in lists {
                if cached {
                    let (steps, summary) = list.summarize(classify);
                    for span in &summary.refreshes {
                        let (key, _, _) = steps[span.step].expect("a refresh's index");
                        note(key, span.from, span.to);
                    }
                } else {
                    for &(key, from, to) in list.iter().flatten() {
                        note(key, from, to);
                    }
                }
            }
        };
        let gather_front = |lists: &mut [Steps<Entry>], cached, found: &mut FastMap<usize, (usize, usize)>| {
            found.clear();
            let mut note = |key, from, to| {
                let span = found.entry(key).or_insert((from, to));
                (span.0, span.1) = (span.0.min(from), span.1.max(to));
            };
            for list in lists {
                if cached {
                    let (_, summary) = list.summarize(classify);
                    for touch in &summary.front {
                        if let FrontTouch::Refresh(key, from, to) = *touch {
                            note(key, from, to);
                        }
                    }
                } else {
                    for &(key, from, to) in list.iter().flatten() {
                        note(key, from, to);
                    }
                }
            }
        };
        let mut front = FastMap::<usize, (usize, usize)>::default();
        let mut expected = FastMap::<usize, (usize, usize)>::default();
        let mut expected_front = FastMap::<usize, (usize, usize)>::default();
        gather(&mut lists, false, &mut expected);
        gather_front(&mut lists, false, &mut expected_front);
        gather(&mut lists, true, &mut found);
        gather_front(&mut lists, true, &mut front);
        assert_eq!(found, expected);
        assert_eq!(front, expected_front);

        const REPEATS: usize = 100;
        let mut measured: [Vec<f64>; 4] = Default::default();
        for round in 0..9 {
            // Alternate order so one mode is not always measured first.
            for cached in [round % 2 == 0, round % 2 != 0] {
                let began = Instant::now();
                for _ in 0..REPEATS {
                    gather(black_box(&mut lists), cached, &mut found);
                    black_box(&found);
                    gather_front(black_box(&mut lists), cached, &mut front);
                    black_box(&front);
                }
                measured[usize::from(cached)].push(began.elapsed().as_secs_f64() * 1e6 / REPEATS as f64);
            }
            let began = Instant::now();
            for _ in 0..REPEATS {
                for list in &mut lists {
                    // Same data, but rebuilding as at each new recording.
                    let _ = &mut **list;
                    black_box(list.summarize(classify));
                }
            }
            measured[2].push(began.elapsed().as_secs_f64() * 1e6 / REPEATS as f64);

            let began = Instant::now();
            for _ in 0..REPEATS {
                for list in &mut lists {
                    let _ = &mut **list;
                }
                gather(black_box(&mut lists), true, &mut found);
                black_box(&found);
                gather_front(black_box(&mut lists), true, &mut front);
                black_box(&front);
            }
            measured[3].push(began.elapsed().as_secs_f64() * 1e6 / REPEATS as f64);
        }
        let [scan, cached, build, rebuilt] = measured.map(|mut times| {
            times.sort_by(f64::total_cmp);
            times[times.len() / 2]
        });
        println!("synthetic refresh queries, median us per 64 lists: two full scans {scan:.1}, two cached gathers {cached:.1}, recording summary build {build:.1}, rebuild plus gathers {rebuilt:.1}");
    }
}
