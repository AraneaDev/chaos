//! A vitest config in a folder above the package of the audited file. When it lists projects
//! and that package is in one of them, the tests of all its projects count.

use super::Context;
use super::lane::left_running;
use crate::schedule::Failure;
use crate::schedule::bounds::Halt;
use crate::typescript::runner::Runner;
use crate::typescript::scripts::ScriptStart;
use crate::typescript::session::{Options, Session, SessionError};
use crate::typescript::workspace::is_part;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// How long one config gets to load, at most.
const LOOK_TIME: Duration = Duration::from_secs(60);

/// The runner to use: `ctx.runner`, or the one from the nearest folder above whose config lists
/// the package. Only vitest can tell what a config lists, so it loads each of them in the copy.
/// Tells in `notes` which config it is when there was a choice, and whose tests do not run.
pub(super) async fn choose(
    ctx: &Context<'_>,
    stop: &CancellationToken,
    notes: &mut Vec<String>,
) -> Result<Runner, Failure> {
    let shown = |path: &Path| {
        let top = &ctx.project.copy_root;
        path.strip_prefix(top).unwrap_or(path).display().to_string()
    };
    let mut runner = ctx.runner.clone();
    let package = shown(&runner.package_root);
    for above in std::mem::take(&mut runner.above) {
        let config = shown(&above.config);
        let higher = Runner {
            package_root: above.folder,
            config: Some(above.config),
            // That is how the package itself starts vitest, with its own config.
            script: ScriptStart::default(),
            ..runner.clone()
        };
        match lists(ctx, &higher, stop).await? {
            Ok(false) => {}
            Ok(true) => {
                notes.push(format!(
                    "The tests ran with the vitest config {config}, because {package} is in one of \
                     the projects that it lists. The tests of its other projects count too. Set \
                     `runner_config` to use another config."
                ));
                runner = higher;
                break;
            }
            Err(why) => notes.push(format!(
                "The vitest config {config} is not used, so if it lists the package {package}, \
                 tests of its other projects did not run. {why}"
            )),
        }
    }
    if is_part(&runner.package_root, &ctx.project.copy_root) {
        let package = shown(&runner.package_root);
        let with = match &runner.config {
            Some(config) => format!("with the config {}", shown(config)),
            None => "without a config".to_string(),
        };
        notes.push(format!(
            "Only the tests of the package {package} ran, {with}. Those of other packages in the \
             workspace did not, also when they use this file."
        ));
    }
    Ok(runner)
}

/// Whether the config of `runner` lists projects and the package of the audited file is in one.
/// The inner error says why nobody knows.
async fn lists(
    ctx: &Context<'_>,
    runner: &Runner,
    stop: &CancellationToken,
) -> Result<Result<bool, String>, Failure> {
    let left = ctx.deadline.saturating_duration_since(Instant::now());
    let limit = LOOK_TIME.min(left / 4);
    let ends = stop.child_token();
    let looked = async {
        let package = ctx.sandbox.path_of(&ctx.runner.package_root);
        let options = Options::default();
        let (project, sandbox) = (ctx.project, ctx.sandbox);
        let source = ctx.instrumented;
        let mut session = Session::start(project, runner, sandbox, source, options, &ends).await?;
        let is_listed = session.lists(&package.canonicalize()?, &ends).await;
        session.close().await?;
        is_listed
    };
    let mut looked = std::pin::pin!(looked);
    let answer = match tokio::time::timeout(limit, &mut looked).await {
        Ok(answer) => answer,
        Err(_) => {
            // It ends its process before it answers.
            ends.cancel();
            looked.await
        }
    };
    if stop.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    match answer.map_err(left_running) {
        Ok(is_listed) => Ok(Ok(is_listed)),
        Err(Ok(SessionError::Stopped { .. })) => Ok(Err(format!(
            "It took longer than {} s to load.",
            limit.as_secs()
        ))),
        Err(Ok(error)) => Ok(Err(error.to_string())),
        Err(Err(Halt::Failed(failure))) => Err(failure),
        Err(Err(_)) => Err(Failure::Cancelled),
    }
}
