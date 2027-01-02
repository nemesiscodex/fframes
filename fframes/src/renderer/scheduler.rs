use std::sync::Mutex;

/// A frame handed to a worker by the [`FrameScheduler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameClaim {
    /// Identifies the encoded segment the frame belongs to (its first frame).
    pub segment: usize,
    pub frame: usize,
    /// No other frame of this segment will be handed out after this one.
    pub last_in_segment: bool,
}

/// The most segments a timeline is cut into, unless that would make them shorter than
/// `min_segment_frames`. Each segment is a separate encoder run. Fewer, longer segments
/// leave threads idle for longer at the end of a render, while the last ones encode, and
/// the Skia pipeline encodes up to 1.5 segments per thread at once.
const MAX_SEGMENTS: usize = 128;

/// The length of the segments [`FrameScheduler::new`] cuts `total_frames` into: at most
/// `MAX_SEGMENTS` of them, each a multiple of `min_segment_frames`. A last segment shorter
/// than the minimum joins the one before it.
fn uniform_segments(total_frames: usize, min_segment_frames: usize) -> Vec<std::ops::Range<usize>> {
    let length = total_frames
        .div_ceil(MAX_SEGMENTS)
        .next_multiple_of(min_segment_frames)
        .max(min_segment_frames);
    let count = if total_frames % length >= min_segment_frames {
        total_frames.div_ceil(length)
    } else {
        total_frames / length
    }
    .max(1);

    (0..count)
        .map(|index| {
            let end = if index + 1 == count {
                total_frames
            } else {
                (index + 1) * length
            };
            index * length..end
        })
        .collect()
}

/// The segments a timeline is encoded in. They are fixed before rendering starts, never
/// depending on the number of workers or on how fast they go.
///
/// The scheduler hands out frames in its own contiguous numbering (`0..total_frames`, the
/// segments one after the other) and maps them back to the output frames of each segment,
/// so it can render segments that do not touch each other: the ones a render cache does not
/// have (see `segment_cache`).
#[derive(Debug, Clone)]
struct Segments {
    total_frames: usize,
    /// The first scheduler frame of every segment, ascending, the first one 0.
    starts: Vec<usize>,
    /// The first output frame of every segment.
    output_starts: Vec<usize>,
}

impl Segments {
    fn from_ranges(ranges: &[std::ops::Range<usize>]) -> Self {
        let mut starts = Vec::with_capacity(ranges.len());
        let mut total_frames = 0;
        for range in ranges {
            starts.push(total_frames);
            total_frames += range.len();
        }

        Self {
            total_frames,
            starts,
            output_starts: ranges.iter().map(|range| range.start).collect(),
        }
    }

    fn count(&self) -> usize {
        self.starts.len()
    }

    /// The segment `frame` is in.
    fn index(&self, frame: usize) -> usize {
        self.starts
            .partition_point(|start| *start <= frame)
            .saturating_sub(1)
            .min(self.count().saturating_sub(1))
    }

    /// The first frame of segment `index`, the end of the timeline past the last segment.
    fn start(&self, index: usize) -> usize {
        self.starts.get(index).copied().unwrap_or(self.total_frames)
    }

    /// The output frame and segment id of scheduler frame `frame`.
    fn claim(&self, frame: usize, last_in_segment: bool) -> FrameClaim {
        let index = self.index(frame);
        let output_start = self.output_starts[index];
        FrameClaim {
            segment: output_start,
            frame: output_start + frame - self.starts[index],
            last_in_segment,
        }
    }
}

#[derive(Debug)]
struct Slot {
    next: usize,
    /// The start of a segment, or the end of the timeline.
    end: usize,
}

impl Slot {
    fn remaining(&self) -> usize {
        self.end - self.next
    }

    fn claim(&mut self, segments: &Segments) -> Option<FrameClaim> {
        (self.next < self.end).then(|| {
            let frame = self.next;
            self.next += 1;
            let index = segments.index(frame);
            segments.claim(frame, self.next == segments.start(index + 1))
        })
    }

    /// Where another worker can take over the frames left: the segment start at or before
    /// their middle, but after the segment of the next frame.
    fn split(&self, segments: &Segments) -> Option<usize> {
        if self.remaining() == 0 {
            return None;
        }
        let first = segments.start(segments.index(self.next) + 1);
        let last = segments.start(segments.index(self.end - 1));
        let middle = self.next + self.remaining() / 2;
        (first <= last).then(|| segments.start(segments.index(middle)).clamp(first, last))
    }
}

/// Distributes the frames of a video between rendering workers.
///
/// The timeline is cut into segments before rendering starts: at most `MAX_SEGMENTS` of the
/// same length, a multiple of `min_segment_frames`. Every segment is encoded separately, and
/// the cuts depend only on the number of frames and `min_segment_frames`, so two renders of
/// the same frames encode to the same bytes, whatever the number of workers and however
/// fast each one goes.
///
/// Workers start with contiguous runs of segments and render them in order, keeping their
/// caches and video decoders sequential. A worker that runs out of frames:
///
/// 1. takes the second half of the segments another worker has not started yet, from the
///    worker with the most frames left;
/// 2. otherwise helps with the frames right after the ones another worker is rendering,
///    in that worker's segment, unless [`Self::keep_segments_together`] is set. The
///    segment writer puts such frames back in order.
///
/// Segments start on multiples of `min_segment_frames` (the GOP). Every segment opens with
/// a keyframe, and there the encoder would have placed one anyway.
#[doc(hidden)]
pub struct FrameScheduler {
    slots: Vec<Mutex<Slot>>,
    workers: usize,
    segments: Segments,
    steal_frames: bool,
}

impl FrameScheduler {
    pub fn new(total_frames: usize, workers: usize, min_segment_frames: usize) -> Self {
        Self::with_max_runs(total_frames, workers, min_segment_frames, workers)
    }

    pub(super) fn with_max_runs(
        total_frames: usize,
        workers: usize,
        min_segment_frames: usize,
        max_runs: usize,
    ) -> Self {
        Self::for_segments(
            &uniform_segments(total_frames, min_segment_frames.max(1)),
            workers,
            max_runs,
            true,
        )
    }

    pub(super) fn for_segments(
        ranges: &[std::ops::Range<usize>],
        workers: usize,
        max_runs: usize,
        balance_uniform_tail: bool,
    ) -> Self {
        let segments = Segments::from_ranges(ranges);
        let count = segments.count();
        let workers = workers.max(1);
        let slots = workers.min(max_runs.max(1));
        // workers without an initial run of segments only help the others
        let runs = slots.min(count);

        // A tail shorter than the minimum is merged into the last segment.
        // Move one segment from the last run to the nearest shorter run.
        // Changing earlier starting points can concentrate expensive
        // scenes on fewer encoder workers.
        let long_tail =
            balance_uniform_tail && count > 1 && ranges[count - 1].len() > ranges[0].len();
        let even = |worker: usize| worker * count / runs;
        let mut first_shift = runs;
        if long_tail {
            let shortest = count / runs;
            while first_shift > 0 && even(first_shift) - even(first_shift - 1) > shortest {
                first_shift -= 1;
            }
        }
        let boundary =
            |worker: usize| even(worker) + usize::from((first_shift..runs).contains(&worker));
        let slots = (0..slots)
            .map(|worker| {
                let (first, last) = if worker < runs {
                    (boundary(worker), boundary(worker + 1))
                } else {
                    (count, count)
                };
                Mutex::new(Slot {
                    next: segments.start(first),
                    end: segments.start(last),
                })
            })
            .collect();

        Self {
            slots,
            workers,
            segments,
            steal_frames: true,
        }
    }

    /// Let workers take over whole unstarted segments only. This avoids repeatedly
    /// seeking a source video to help with one frame at a time. Segment cuts stay fixed.
    #[must_use]
    pub fn keep_segments_together(mut self) -> Self {
        self.steal_frames = false;
        self.workers = self.initial_runs();
        self.slots.truncate(self.workers);
        self
    }

    pub fn workers(&self) -> usize {
        self.workers
    }

    /// Number of segments the video is encoded in.
    pub(super) fn segments(&self) -> usize {
        self.segments.count()
    }

    /// The first frame of each segment, independent of worker assignment.
    pub(super) fn segment_starts(&self) -> impl Iterator<Item = usize> {
        (0..self.segments()).map(|index| self.segments.start(index))
    }

    /// Number of workers with a run of segments of their own.
    pub(super) fn initial_runs(&self) -> usize {
        self.slots.len().min(self.segments.count())
    }

    /// The next frame `worker` should render, or `None` when it has no more work.
    pub fn claim(&self, worker: usize) -> Option<FrameClaim> {
        if self.slots.len() < self.workers {
            // Run splits would open more encoder sessions. Help another run
            // frame by frame after the preferred one ends.
            let (earlier, later) = self.slots.split_at(worker % self.slots.len());
            return later
                .iter()
                .chain(earlier)
                .find_map(|slot| slot.lock().unwrap().claim(&self.segments));
        }
        if let Some(claim) = self.slots[worker].lock().unwrap().claim(&self.segments) {
            return Some(claim);
        }

        loop {
            // the most frames left, preferring segments another worker can take over
            let (victim, (_, remaining)) = self
                .slots
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != worker)
                .map(|(index, slot)| {
                    let slot = slot.lock().unwrap();
                    (
                        index,
                        (slot.split(&self.segments).is_some(), slot.remaining()),
                    )
                })
                .max_by_key(|(_, key)| *key)?;

            if remaining == 0 {
                return None;
            }

            let mut victim_slot = self.slots[victim].lock().unwrap();
            if victim_slot.remaining() == 0 {
                // finished since we measured it
                continue;
            }

            if let Some(start) = victim_slot.split(&self.segments) {
                let mut own = Slot {
                    next: start,
                    end: victim_slot.end,
                };
                victim_slot.end = start;
                drop(victim_slot);

                let claim = own.claim(&self.segments);
                *self.slots[worker].lock().unwrap() = own;
                return claim;
            }

            if !self.steal_frames {
                return None;
            }
            return victim_slot.claim(&self.segments);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FrameScheduler, MAX_SEGMENTS};
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn splits_evenly_and_respects_minimum() {
        let scheduler = FrameScheduler::new(100, 16, 24);
        assert_eq!(scheduler.workers(), 16);
        assert_eq!(scheduler.claim(0).unwrap().frame, 0);
        assert_eq!(scheduler.claim(3).unwrap().frame, 72);

        let tiny = FrameScheduler::new(3, 8, 24);
        let frames: Vec<_> = std::iter::from_fn(|| tiny.claim(5)).collect();
        assert_eq!(frames.len(), 3);
        assert!(frames.iter().all(|claim| claim.segment == 0));
        assert!(frames[2].last_in_segment);
        assert_eq!(tiny.claim(0), None);
    }

    #[test]
    fn a_minimum_of_the_whole_video_makes_one_segment() {
        // EncoderOptions::segment_frames set to the length: one encoder run for the file
        let scheduler = FrameScheduler::new(1200, 8, 1200);
        let frames: Vec<_> = std::iter::from_fn(|| scheduler.claim(0)).collect();
        assert_eq!(frames.len(), 1200);
        assert!(frames.iter().all(|claim| claim.segment == 0));
        assert!(frames[1199].last_in_segment);
        assert_eq!(
            frames.iter().filter(|claim| claim.last_in_segment).count(),
            1
        );
    }

    #[test]
    #[cfg(feature = "cpu_renderer")]
    fn extra_workers_can_share_a_run_then_help_with_the_rest() {
        let scheduler = FrameScheduler::new(8, 3, 4);
        assert_eq!(scheduler.initial_runs(), 2);
        let helper = 2 % scheduler.initial_runs();
        assert_eq!(scheduler.claim(0).unwrap().frame, 0);
        assert_eq!(scheduler.claim(helper).unwrap().frame, 1);
        assert_eq!(scheduler.claim(0).unwrap().frame, 2);
        assert_eq!(scheduler.claim(helper).unwrap().frame, 3);
        assert_eq!(scheduler.claim(helper).unwrap().frame, 4);
    }

    #[test]
    fn keeping_segments_together_skips_idle_workers_and_steals_only_whole_segments() {
        let short = FrameScheduler::new(3, 8, 24).keep_segments_together();
        assert_eq!(short.workers(), 1);

        // Worker 1 keeps its first segment even when worker 0 finishes early.
        // The final partial GOP belongs to the last segment, as in a normal render.
        let scheduler = FrameScheduler::new(98, 2, 24).keep_segments_together();
        let first = scheduler.claim(1).unwrap();
        assert_eq!(first.frame, 48);
        let mut claims: Vec<_> = std::iter::from_fn(|| scheduler.claim(0)).collect();
        assert!(claims.iter().map(|c| c.frame).eq((0..48).chain(72..98)));
        claims.push(first);
        claims.extend(std::iter::from_fn(|| scheduler.claim(1)));
        claims.sort_unstable_by_key(|c| c.frame);

        let reference = FrameScheduler::new(98, 1, 24);
        assert!(
            claims
                .into_iter()
                .eq(std::iter::from_fn(|| reference.claim(0)))
        );
    }

    #[test]
    fn capped_runs_with_video_sources_keep_one_decoder_worker_per_run() {
        let scheduler = FrameScheduler::with_max_runs(98, 8, 24, 2).keep_segments_together();
        assert_eq!(scheduler.workers(), 2);
        assert_eq!(scheduler.claim(1).unwrap().frame, 48);
        let other = std::iter::from_fn(|| scheduler.claim(0)).map(|claim| claim.frame);
        assert!(other.eq((0..48).chain(72..98)));
        let rest = std::iter::from_fn(|| scheduler.claim(1)).map(|claim| claim.frame);
        assert!(rest.eq(49..72));
    }

    #[test]
    fn shared_runs_preserve_every_claim_under_concurrent_load() {
        let sequential = FrameScheduler::new(2401, 1, 24);
        let expected: Vec<_> = std::iter::from_fn(|| sequential.claim(0)).collect();
        let scheduler = FrameScheduler::with_max_runs(expected.len(), 9, 24, 3);
        let mut actual = vec![scheduler.claim(0).unwrap(), scheduler.claim(3).unwrap()];
        assert_eq!(actual[1].frame, actual[0].frame + 1);
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..scheduler.workers())
                .map(|worker| {
                    let scheduler = &scheduler;
                    scope.spawn(move || {
                        std::iter::from_fn(|| scheduler.claim(worker)).collect::<Vec<_>>()
                    })
                })
                .collect();
            for thread in threads {
                actual.extend(thread.join().unwrap());
            }
        });
        actual.sort_unstable_by_key(|claim| claim.frame);
        assert_eq!(actual, expected);
    }

    #[test]
    fn the_run_with_a_long_last_segment_does_not_get_an_extra_segment() {
        // Nine 24-frame segments and one 44-frame segment across nine runs.
        // Starting the 44-frame segment on its own caps each run at 48 frames.
        for workers in [9, 18] {
            let scheduler = FrameScheduler::with_max_runs(260, workers, 24, 9);
            let lengths: Vec<_> = scheduler
                .slots
                .iter()
                .map(|slot| slot.lock().unwrap().remaining())
                .collect();
            assert_eq!(lengths, [24, 24, 24, 24, 24, 24, 24, 48, 44]);
            assert_eq!(scheduler.claim(8).unwrap().segment, 216);
        }
    }

    #[test]
    fn balancing_an_extended_segment_changes_only_trailing_runs() {
        for count in 2..MAX_SEGMENTS {
            for runs in 1..=count {
                let scheduler = FrameScheduler::new(count * 24 + 11, runs, 24);
                let mut end = 0;
                let mut shifted = false;
                for (worker, slot) in scheduler.slots.iter().enumerate() {
                    let slot = slot.lock().unwrap();
                    assert_eq!(slot.next, end);
                    let original = worker * count / runs * 24;
                    if !shifted && slot.next != original {
                        shifted = true;
                        let previous = (worker - 1) * count / runs;
                        assert_eq!(original / 24 - previous, count / runs);
                    }
                    assert_eq!(slot.next, original + usize::from(shifted) * 24);
                    if worker + 1 == runs {
                        assert_eq!(slot.remaining(), count / runs * 24 + 11);
                    } else {
                        assert!(slot.remaining() <= count.div_ceil(runs) * 24);
                    }
                    end = slot.end;
                }
                assert_eq!(end, count * 24 + 11);
            }
        }
    }

    #[test]
    fn uniform_layout_is_unchanged() {
        // the layout plain renders had before segments could be listed: 7597 frames at
        // 24 fps cut into 72 frame segments; a tail shorter than 24 joins the last one
        let segments = super::uniform_segments(7597, 24);
        assert_eq!(segments.len(), 106);
        assert!(segments[..105].iter().all(|range| range.len() == 72));
        assert_eq!(segments[105], 7560..7597);
        assert_eq!(
            super::uniform_segments(100, 24),
            vec![0..24, 24..48, 48..72, 72..100]
        );
        assert_eq!(super::uniform_segments(3, 24), vec![0..3]);
    }

    #[test]
    fn listed_segments_with_gaps_render_only_their_frames() {
        let listed = [0..5, 20..27, 27..28, 90..100];
        for workers in [1, 2, 3, 8] {
            let scheduler = FrameScheduler::new(0, workers, 1);
            assert_eq!(scheduler.claim(0), None);

            let scheduler = FrameScheduler::for_segments(&listed, workers, workers, false);
            let mut segments: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
            let mut last = BTreeMap::new();
            let mut done = vec![false; workers];
            while done.iter().any(|done| !done) {
                for (worker, done) in done.iter_mut().enumerate() {
                    match scheduler.claim(worker) {
                        Some(claim) => {
                            segments.entry(claim.segment).or_default().push(claim.frame);
                            if claim.last_in_segment {
                                assert!(last.insert(claim.segment, claim.frame).is_none());
                            }
                        }
                        None => *done = true,
                    }
                }
            }

            let expected: BTreeMap<usize, Vec<usize>> = listed
                .iter()
                .map(|range| (range.start, range.clone().collect()))
                .collect();
            for frames in segments.values_mut() {
                frames.sort_unstable();
            }
            assert_eq!(segments, expected, "{workers} workers");
            for range in &listed {
                assert_eq!(last[&range.start], range.end - 1);
            }
        }

        let none = FrameScheduler::for_segments(&[], 4, 4, false);
        assert_eq!(none.claim(2), None);
    }

    #[test]
    fn every_frame_is_claimed_once_and_segments_are_contiguous() {
        for (total, workers, min) in [(1000, 4, 10), (97, 16, 24), (48, 3, 24), (5000, 16, 24)] {
            let scheduler = FrameScheduler::new(total, workers, min);
            let mut segments: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
            let mut last_flags: BTreeMap<usize, usize> = BTreeMap::new();
            let mut done = vec![false; workers];

            // workers progress at different speeds
            let mut round = 0;
            while done.iter().any(|done| !done) {
                round += 1;
                for (worker, done) in done.iter_mut().enumerate() {
                    if *done || round % (worker % 3 + 1) != 0 {
                        continue;
                    }
                    match scheduler.claim(worker) {
                        Some(claim) => {
                            segments.entry(claim.segment).or_default().push(claim.frame);
                            if claim.last_in_segment {
                                assert!(last_flags.insert(claim.segment, claim.frame).is_none());
                            }
                        }
                        None => *done = true,
                    }
                }
            }
            assert!(segments.len() <= MAX_SEGMENTS);

            let mut all = BTreeSet::new();
            for (start, frames) in &segments {
                let mut sorted = frames.clone();
                sorted.sort_unstable();
                assert_eq!(sorted[0], *start);
                assert_eq!(start % min, 0, "segment {start} does not start on the GOP");
                assert!(sorted.windows(2).all(|w| w[1] == w[0] + 1));
                assert_eq!(last_flags[start], *sorted.last().unwrap());
                assert!(sorted.len() >= min.min(total));
                for frame in frames {
                    assert!(all.insert(*frame), "frame {frame} claimed twice");
                }
            }
            assert_eq!(all.len(), total);
        }
    }
}
