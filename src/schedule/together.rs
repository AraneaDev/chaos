//! What it takes to test mutants side by side, in every language: copies of the project, and
//! futures that go on at the same time.

use super::Failure;
use super::bounds::Bounds;
use crate::project::Project;
use crate::python::session::Signal;
use crate::sandbox::Sandbox;
use std::pin::Pin;
use std::task::Poll;

/// Disk space that extra copies leave free.
const FREE_SPACE: u64 = 512 * 1024 * 1024;

pub const FIRST_RUN_TOOK_LONG: &str = "running the tests once took more than a tenth of the time \
     limit, so there was no time to see whether they can run side by side";
/// Why there is one worker when this signal stopped the tests that ran in all of them.
pub fn stopped_beside(signal: Signal) -> &'static str {
    match signal {
        Signal::Number(libc::SIGTERM) => {
            "the tests were stopped by signal 15 (SIGTERM) when they ran side by side, which \
             often means that the machine was short of memory"
        }
        Signal::Number(_) => {
            "the tests were stopped by signal 9 (SIGKILL) when they ran side by side, which \
             often means that the machine was short of memory"
        }
        Signal::Unknown => {
            "the tests ended when they ran side by side and it is not known how, which can mean \
             that the machine was short of memory"
        }
    }
}

pub const TESTS_CLASH: &str = "the tests fail or take too long when they run side by side";
pub const NO_MEMORY_BESIDE: &str =
    "there was not enough memory to run the tests side by side without a change";
pub const NO_TIME_BESIDE: &str = "there was no time to see whether the tests can run side by side";

/// How many more copies like `sandbox` fit on the disk.
pub fn fitting_copies(sandbox: &Sandbox) -> usize {
    that_fit(sandbox.free_space().unwrap_or(0), sandbox.made().bytes)
}

fn that_fit(free: u64, bytes: u64) -> usize {
    let room = free.saturating_sub(FREE_SPACE).checked_div(bytes);
    room.map_or(usize::MAX, |count| {
        usize::try_from(count).unwrap_or(usize::MAX)
    })
}

/// Makes copies of the project until one fails. They must be equal to `first`.
pub async fn copies(
    bounds: &Bounds<'_>,
    project: &Project,
    exclude: &[String],
    first: &Sandbox,
    count: usize,
) -> Result<Vec<Sandbox>, Failure> {
    let (project, exclude) = (project.clone(), exclude.to_vec());
    let cache = first.cache().to_path_buf();
    let stop = bounds.stop.clone();
    let end = std::time::Instant::now() + bounds.left();
    let copying = move || -> Vec<Sandbox> {
        // A copy of a large project takes a while, and the time limit covers it too.
        let copies = (0..count).map_while(|_| {
            let go_on = !stop.is_cancelled() && std::time::Instant::now() < end;
            go_on.then(|| Sandbox::create_in(&project, &exclude, &cache).ok())?
        });
        copies.collect()
    };
    let sandboxes = match tokio::task::spawn_blocking(copying).await {
        Ok(sandboxes) => sandboxes,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    };
    match sandboxes.iter().find_map(|s| first.changed_between(s)) {
        Some(path) => Err(Failure::ProjectChanged { path }),
        None => Ok(sandboxes),
    }
}

/// Runs futures side by side, in the order of the list.
pub async fn join_all<F: Future>(running: Vec<Pin<Box<F>>>) -> Vec<F::Output> {
    let wrapped = running
        .into_iter()
        .map(|future| Box::pin(async { Ok::<_, std::convert::Infallible>(future.await) }));
    match try_join_all(wrapped.collect()).await {
        Ok(all) => all,
        Err(never) => match never {},
    }
}

/// As `join_all`, up to the first error. The others are then dropped halfway, which stops
/// their jobs.
pub async fn try_join_all<T, E, F: Future<Output = Result<T, E>>>(
    mut running: Vec<Pin<Box<F>>>,
) -> Result<Vec<T>, E> {
    let mut done: Vec<Option<T>> = running.iter().map(|_| None).collect();
    std::future::poll_fn(move |context| {
        for (future, slot) in running.iter_mut().zip(&mut done) {
            if slot.is_none()
                && let Poll::Ready(result) = future.as_mut().poll(context)
            {
                match result {
                    Ok(value) => *slot = Some(value),
                    Err(error) => return Poll::Ready(Err(error)),
                }
            }
        }
        if done.iter().all(Option::is_some) {
            Poll::Ready(Ok(done.iter_mut().filter_map(Option::take).collect()))
        } else {
            Poll::Pending
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_space_limits_the_copies() {
        let mb = 1024 * 1024;
        assert_eq!(that_fit(2048 * mb, 500 * mb), 3);
        assert_eq!(that_fit(600 * mb, 500 * mb), 0);
        assert_eq!(that_fit(0, 1), 0);
        // Where the file system can copy without using space.
        assert_eq!(that_fit(0, 0), usize::MAX);
    }
}
