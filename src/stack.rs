//! Threads with a stack that is large enough for a parser and a walk over its tree.

/// No thread with a stack large enough could be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoStack;

impl std::fmt::Display for NoStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cannot start a thread with enough stack to read the file"
        )
    }
}

impl std::error::Error for NoStack {}

/// Runs `work` on a thread with `bytes` of stack and returns what it returns.
pub(crate) fn on_stack<R: Send>(
    bytes: usize,
    work: impl FnOnce() -> R + Send,
) -> Result<R, NoStack> {
    std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .stack_size(bytes)
            .spawn_scoped(scope, work)
            .map_err(|_| NoStack)?;
        Ok(handle
            .join()
            .unwrap_or_else(|payload| std::panic::resume_unwind(payload)))
    })
}
