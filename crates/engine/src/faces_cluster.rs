//! Background grouping of the current scope's unnamed face embeddings.
//!
//! Groups use a representative face as an anchor, rather than joining chains transitively: every
//! member must resemble its group's anchor. No identity is assigned without the user's review.

use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

use crate::activity::{Activity, Cancel};

pub(crate) type Key = (u64, usize);
pub(crate) type Input = Vec<(Key, Arc<[f32]>)>;

#[derive(Default)]
pub(crate) struct Clusters {
    stamp: Option<u64>,
    job: Option<Job>,
    result: Option<(u64, Answer)>,
}

struct Job {
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Answer>,
}

pub(crate) struct Answer {
    pub order: HashMap<Key, usize>,
    pub groups: HashMap<Key, usize>,
    // Keep embeddings alive so their pointer identities cannot be reused while this answer is cached.
    _keep_alive: Input,
}

impl Answer {
    fn empty() -> Self {
        Self { order: HashMap::new(), groups: HashMap::new(), _keep_alive: Vec::new() }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Clusters {
    /// Start a new computation if the input changed. A stale result is never exposed.
    pub fn get(&mut self, stamp: u64, input: Input, threshold: f32, activity: &Activity) -> Option<&Answer> {
        if self.stamp != Some(stamp) {
            self.job = None;
            self.result = None;
            self.stamp = Some(stamp);
            if input.is_empty() {
                self.result = Some((stamp, Answer::empty()));
                return self.result.as_ref().map(|(_, answer)| answer);
            }
            let cancel = Arc::new(AtomicBool::new(false));
            let worker_cancel = Arc::clone(&cancel);
            let task = activity.start("faces", "Grouping unknown faces", Cancel::Flag(Arc::clone(&cancel)));
            task.progress(0, input.len() as u64);
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new()
                .name("face-clusters".into())
                .spawn(move || {
                    let _guard = task;
                    let total = input.len() as u64;
                    if let Some(mut answer) = group(&input, threshold, &worker_cancel, |done| _guard.progress(done, total)) {
                        answer._keep_alive = input;
                        let _ = tx.send(answer);
                    }
                })
                .is_ok()
            {
                self.job = Some(Job { cancel, rx });
            } else {
                self.stamp = None;
            }
        }
        if let Some(job) = &self.job {
            match job.rx.try_recv() {
                Ok(answer) => {
                    self.result = Some((stamp, answer));
                    self.job = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    let cancelled = job.cancel.load(Ordering::Relaxed);
                    self.job = None;
                    if cancelled {
                        // Keep the stamp so cancelling from the activity stack does not immediately restart the same job.
                        self.result = Some((stamp, Answer::empty()));
                    } else {
                        self.stamp = None;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        self.result.as_ref().filter(|(s, _)| *s == stamp).map(|(_, answer)| answer)
    }
}

fn group(input: &Input, threshold: f32, cancel: &AtomicBool, mut on_progress: impl FnMut(u64)) -> Option<Answer> {
    let mut anchors: Vec<usize> = Vec::new();
    let mut members: Vec<Vec<Key>> = Vec::new();
    for (i, (key, embedding)) in input.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if i % 64 == 0 {
            on_progress(i as u64);
        }
        let mut best: Option<(usize, f32)> = None;
        for (group, anchor) in anchors.iter().enumerate() {
            if group % 256 == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let Some((_, candidate)) = input.get(*anchor) else { continue };
            let Some(score) = lcc_faces::matching::cosine(embedding, candidate) else { continue };
            if score >= threshold && best.is_none_or(|(_, previous)| score > previous) {
                best = Some((group, score));
            }
        }
        if let Some((group, _)) = best {
            if let Some(list) = members.get_mut(group) {
                list.push(*key);
            }
        } else {
            anchors.push(i);
            members.push(vec![*key]);
        }
    }
    on_progress(input.len() as u64);
    // Larger groups come first; stable ordering breaks ties by the first face in catalog order.
    members.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.first().cmp(&b.first())));
    let mut order = HashMap::new();
    let mut groups = HashMap::new();
    let mut rank = 0;
    for (group, list) in members.iter().enumerate() {
        for key in list {
            order.insert(*key, rank);
            if list.len() > 1 {
                groups.insert(*key, group);
            }
            rank += 1;
        }
    }
    Some(Answer { order, groups, _keep_alive: Vec::new() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_faces_across_the_entire_input_and_checks_the_anchor() {
        let vector = |x: &[f32]| Arc::<[f32]>::from(x);
        let input = vec![((1, 0), vector(&[1.0, 0.0])), ((2, 0), vector(&[0.0, 1.0])), ((4000, 0), vector(&[1.0, 0.0]))];
        let answer = group(&input, 0.9, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(answer.groups.get(&(1, 0)), answer.groups.get(&(4000, 0)));
        assert!(answer.groups.contains_key(&(1, 0)));
        assert!(!answer.groups.contains_key(&(2, 0)));
    }

    #[test]
    fn empty_input_resolves_immediately_without_spawning_a_job() {
        let activity = Activity::default();
        let mut clusters = Clusters::default();
        let result = clusters.get(1, Vec::new(), 0.9, &activity).expect("empty input resolves immediately");
        assert!(result.groups.is_empty());
        assert!(result.order.is_empty());
        assert!(activity.list().is_empty());
    }

    #[test]
    fn changing_the_input_discards_the_previous_answer() {
        let activity = Activity::default();
        let input = vec![((1, 0), Arc::from([1.0f32])), ((4000, 0), Arc::from([1.0f32]))];
        let mut clusters = Clusters::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(result) = clusters.get(1, input.clone(), 0.9, &activity) {
                assert_eq!(result.groups.len(), 2);
                assert_eq!(result.order.len(), 2);
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let changed = vec![((1, 0), Arc::from([1.0f32]))];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(result) = clusters.get(2, changed.clone(), 0.9, &activity) {
                assert!(result.groups.is_empty());
                assert_eq!(result.order.len(), 1);
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    #[test]
    fn cancelled_work_does_not_publish_a_result() {
        assert!(group(&vec![((1, 0), Arc::from([1.0f32]))], 0.9, &AtomicBool::new(true), |_| {}).is_none());
    }

    #[test]
    fn activity_cancel_stops_clustering_without_restarting_the_same_stamp() {
        let activity = Activity::default();
        // Enough distinct 64-D vectors so the task stays alive long enough to cancel cleanly, or finishes normally if very fast.
        let input: Input = (0..1200)
            .map(|i| {
                let mut v = vec![0.0f32; 64];
                v[i % 64] = 1.0;
                v[(i / 64) % 64] += 0.1 * ((i % 7) as f32 + 1.0);
                ((i as u64, 0), Arc::<[f32]>::from(v))
            })
            .collect();
        let mut clusters = Clusters::default();
        let _ = clusters.get(7, input.clone(), 0.9999, &activity);
        for task in activity.list() {
            assert_eq!(task.kind, "faces");
            assert_eq!(task.label, "Grouping unknown faces");
            assert!(task.cancellable);
            activity.cancel(task.id).expect("task can be cancelled");
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if clusters.get(7, input.clone(), 0.9999, &activity).is_some() {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(activity.list().is_empty());
    }
}
