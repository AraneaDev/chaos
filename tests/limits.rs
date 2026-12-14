//! Ends real processes.

use chaos::limits::stop_tree;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

mod common;

/// Starts Python in a group of its own, and waits until it has written `ready` in `folder`.
fn python(folder: &Path, code: &str) -> Child {
    let child = Command::new(common::python())
        .args(["-c", code])
        .current_dir(folder)
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while !folder.join("ready").exists() {
        assert!(Instant::now() < end, "it does not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    child
}

/// Whether it still does something, so not when it only waits to be asked how it ended.
fn runs(pid: u32) -> bool {
    let state = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let state = String::from_utf8(state.stdout).unwrap();
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

fn numbers(file: &Path) -> Vec<u32> {
    let text = fs::read_to_string(file).unwrap();
    text.split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect()
}

#[test]
fn stop_tree_reaches_processes_that_changed_group() {
    let tmp = tempfile::tempdir().unwrap();
    // A child with a session of its own, whose child has one as well, and one in the group.
    let mut child = python(
        tmp.path(),
        "import os, subprocess, time\n\
         inner = 'import os, subprocess, sys, time\\n'\\\n    \
         'p = subprocess.Popen([\"sleep\", \"600\"], start_new_session=True)\\n'\\\n    \
         'open(\"inner\", \"w\").write(str(p.pid))\\ntime.sleep(600)'\n\
         import sys\n\
         a = subprocess.Popen([sys.executable, '-c', inner], start_new_session=True)\n\
         b = subprocess.Popen(['sleep', '600'])\n\
         while not os.path.exists('inner') or not open('inner').read():\n    time.sleep(0.01)\n\
         open('pids', 'w').write(f'{a.pid} {b.pid}')\n\
         open('ready', 'w')\ntime.sleep(600)\n",
    );
    let mut pids = numbers(&tmp.path().join("pids"));
    pids.extend(numbers(&tmp.path().join("inner")));
    assert!(pids.iter().all(|&pid| runs(pid)));

    stop_tree(child.id());
    assert_eq!(pids.len(), 3);
    assert!(!pids.iter().any(|&pid| runs(pid)));
    assert!(child.try_wait().unwrap().is_some());
}

#[test]
fn process_that_starts_others_while_it_is_stopped_leaves_none() {
    let tmp = tempfile::tempdir().unwrap();
    // Each writes its id before it starts the next one, at most 150 in all.
    let mut child = python(
        tmp.path(),
        "import os, time\n\
         log = os.open('pids', os.O_WRONLY | os.O_CREAT | os.O_APPEND)\n\
         open('ready', 'w')\n\
         for number in range(150):\n    \
         if os.fork() == 0:\n        os.setsid()\n        \
         os.write(log, f'{os.getpid()}\\n'.encode())\n        \
         time.sleep(20)\n        os._exit(0)\n    time.sleep(0.002)\n\
         time.sleep(20)\n",
    );
    std::thread::sleep(Duration::from_millis(60));
    stop_tree(child.id());
    child.wait().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let pids = numbers(&tmp.path().join("pids"));
    assert!(pids.len() > 2 && pids.len() < 150, "{}", pids.len());
    let left: Vec<_> = pids.into_iter().filter(|&pid| runs(pid)).collect();
    assert_eq!(left, [0; 0]);
}

#[test]
fn others_are_left_alone() {
    let mut other = Command::new("sleep").arg("600").spawn().unwrap();
    let mut mine = Command::new("sleep")
        .arg("600")
        .process_group(0)
        .spawn()
        .unwrap();
    stop_tree(mine.id());
    stop_tree(0);
    stop_tree(1);
    stop_tree(std::process::id());
    mine.wait().unwrap();
    assert!(runs(other.id()));
    other.kill().unwrap();
    other.wait().unwrap();
}
