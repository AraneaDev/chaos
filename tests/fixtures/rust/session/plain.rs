//! A test program without a harness.
use std::io::Write;

fn main() {
    let mut runs = std::fs::File::options().append(true).create(true).open(std::env::var("RUNS").unwrap()).unwrap();
    writeln!(runs, "{:?}", std::env::args().skip(1).collect::<Vec<_>>()).unwrap();
    assert!(!::chaos_rt::on(TOKEN << 32 | 6));
}
