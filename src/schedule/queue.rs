//! The mutants that wait for a test, how they are handed out to the lanes that work side by side,
//! and what two rounds of tests say together about one.

use super::signals::MOST_RERUNS;
use super::together::try_join_all;
use crate::mutant::Outcome;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

/// A mutant that has to be tested.
pub struct Task {
    pub id: u32,
    /// How often its runs can still be done again after a signal, in all lanes together.
    pub reruns_left: AtomicUsize,
}

impl Task {
    pub fn new(id: u32) -> Task {
        Task {
            id,
            reruns_left: AtomicUsize::new(MOST_RERUNS),
        }
    }
}

/// Hands out `tasks` in order. `stays(number)` is asked before each: a lane for which it is false
/// stops. The first error stops all lanes.
///
/// At least one lane has to stay. When none does, tasks are left over and nothing here says so.
///
/// `step` gives the lane back. As an `AsyncFn(&mut L, T)` it would not have to, but then the
/// compiler cannot see that the audit is `Send`, which the MCP server needs. Write the closure in the
/// call itself: the compiler does not infer the types of one that was put in a variable first.
pub async fn drain<'l, L, T, E, F>(
    lanes: &'l mut [L],
    tasks: Vec<T>,
    stays: impl Fn(usize) -> bool,
    step: impl Fn(&'l mut L, T) -> F,
) -> Result<(), E>
where
    F: Future<Output = Result<&'l mut L, E>>,
{
    let queue = Mutex::new(VecDeque::from(tasks));
    let work = async |number: usize, mut lane: &'l mut L| -> Result<(), E> {
        while stays(number) {
            let Some(task) = queue.lock().unwrap().pop_front() else {
                break;
            };
            lane = step(lane, task).await?;
        }
        Ok(())
    };
    let lanes = lanes.iter_mut().enumerate();
    let all = lanes.map(|(number, lane)| Box::pin(work(number, lane)));
    try_join_all(all.collect()).await?;
    Ok(())
}

/// The outcome of a mutant that was tested with some tests, which did not notice it, and then with
/// others.
pub fn both(before: Outcome, now: Outcome) -> Outcome {
    match (before, now) {
        (Outcome::Survived { tests_run: some }, Outcome::Survived { tests_run: others }) => {
            Outcome::Survived {
                tests_run: some + others,
            }
        }
        // The first tests still say nothing.
        (before, Outcome::Survived { .. }) => before,
        (_, now) => now,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::task::yield_now;

    #[tokio::test]
    async fn tasks_go_out_in_order() {
        let begun = Mutex::new(Vec::new());
        let mut lanes = [vec![], vec![]];
        let all = drain(
            &mut lanes,
            vec![1, 2, 3, 4, 5],
            |_| true,
            async |done, task| {
                begun.lock().unwrap().push(task);
                yield_now().await;
                done.push(task);
                Ok::<_, ()>(done)
            },
        );
        assert_eq!(all.await, Ok(()));
        assert_eq!(begun.into_inner().unwrap(), [1, 2, 3, 4, 5]);
        assert_eq!(lanes, [vec![1, 3, 5], vec![2, 4]]);
    }

    #[tokio::test]
    async fn a_lane_that_may_not_stay_stops_after_its_task() {
        let is_short = AtomicBool::new(false);
        let stays = |number| number == 0 || !is_short.load(Ordering::Relaxed);
        let mut lanes = [vec![], vec![]];
        let all = drain(&mut lanes, vec![1, 2, 3, 4], stays, async |done, task| {
            if task == 2 {
                is_short.store(true, Ordering::Relaxed);
            }
            yield_now().await;
            done.push(task);
            Ok::<_, ()>(done)
        });
        assert_eq!(all.await, Ok(()));
        assert_eq!(lanes, [vec![1, 3, 4], vec![2]]);
    }

    #[tokio::test]
    async fn an_error_stops_the_others() {
        let begun = Mutex::new(Vec::new());
        let mut lanes = [vec![], vec![]];
        let all = drain(
            &mut lanes,
            vec![1, 2, 3],
            |_| true,
            async |done, task| {
                begun.lock().unwrap().push(task);
                yield_now().await;
                if task == 1 {
                    return Err("it broke");
                }
                yield_now().await;
                done.push(task);
                Ok(done)
            },
        );
        assert_eq!(all.await, Err("it broke"));
        assert_eq!(begun.into_inner().unwrap(), [1, 2]);
        assert!(lanes.iter().all(Vec::is_empty), "{lanes:?}");
    }
}
