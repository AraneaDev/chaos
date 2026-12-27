//! Tests that end in every way. `on` stands for a switch as Chaos writes it. `TOKEN` is of the build.

fn on(n: u64) -> bool {
    ::chaos_rt::on(TOKEN << 32 | n)
}

mod a {
    #[test]
    fn t() {
        assert!(!super::on(1));
    }
    #[test]
    fn t2() {
        assert!(!super::on(2));
    }
}

mod ends {
    use std::io::Write;
    use std::process::{Command, exit};

    #[test]
    fn asserts() {
        assert!(super::on(1), "test result: ok. 1 passed");
    }
    #[test]
    fn exits_with_0() {
        exit(0);
    }
    #[test]
    fn exits_with_1() {
        exit(1);
    }
    #[test]
    fn aborts() {
        std::process::abort();
    }
    #[test]
    fn goes_ever_deeper() {
        fn deeper(n: u64) -> u64 {
            std::hint::black_box(if n == u64::MAX { 0 } else { deeper(n + 1) + 1 })
        }
        deeper(0);
    }
    #[test]
    fn never_ends() {
        loop {
            std::hint::black_box(0);
        }
    }
    #[test]
    #[should_panic]
    fn should_panic_and_does_not() {}
    #[test]
    #[should_panic]
    fn should_panic_and_does() {
        panic!();
    }
    #[test]
    fn a_thread_that_nobody_waits_for_panics() {
        std::thread::spawn(|| panic!("alone"));
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    #[test]
    #[ignore = "it is slow"]
    fn is_ignored() {}
    #[test]
    #[ignore]
    #[should_panic]
    fn is_ignored_and_should_panic() {}

    /// Goes around the harness, which only holds back what `print!` writes.
    fn say(text: &str) {
        std::io::stdout().write_all(text.as_bytes()).unwrap();
    }
    #[test]
    fn says_it_passed() {
        say("test result: ok. 1 passed");
        exit(0);
    }
    #[test]
    fn says_all_of_it() {
        say("ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 0.00s\n\n");
        exit(0);
    }
    #[test]
    fn says_a_lot() {
        say(&"a line\n".repeat(30_000));
    }
    #[test]
    fn logs_all_the_time() {
        std::thread::spawn(|| loop {
            std::io::stderr().write_all(b"a line of a log\n").unwrap();
        });
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    #[test]
    fn leaves_a_child_that_prints_all_the_time() {
        let script = "while :; do echo a line; done";
        Command::new("sh").args(["-c", script]).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    #[test]
    fn runs_another_test_program() {
        let arguments = std::env::var("INNER").unwrap();
        let mut inner = Command::new(std::env::current_exe().unwrap());
        inner.args(arguments.split(' ')).env("INNER", "");
        assert!(inner.status().unwrap().success());
        if on_the_way_out() {
            exit(0);
        }
    }
    fn on_the_way_out() -> bool {
        super::on(1)
    }
}

mod uses {
    use std::process::{Command, exit};

    #[test]
    fn memory() {
        let mut all: Vec<[u8; 4096]> = Vec::new();
        while super::on(3) {
            all.push([0u8; 4096]);
        }
    }
    #[test]
    fn a_hundred_megabytes() {
        let all = vec![1u8; 100 << 20];
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(all[7], 1);
    }
    #[test]
    fn large_stacks() {
        let wait = || std::thread::sleep(std::time::Duration::from_millis(200));
        let large = || std::thread::Builder::new().stack_size(64 << 20).spawn(wait);
        let threads: Vec<_> = (0..16).map(|_| large().unwrap()).collect();
        threads.into_iter().for_each(|thread| thread.join().unwrap());
    }
    #[test]
    fn a_child_that_waits() {
        let script = "sleep 600 & echo $$ $! > \"$PIDS\"; wait";
        Command::new("sh").args(["-c", script]).status().unwrap();
        exit(0);
    }
    /// Nothing leads from this test to the child, but for the environment.
    #[test]
    fn a_child_in_a_session_of_its_own() {
        let script = "setsid sleep 600 & echo $! > \"$PIDS\"";
        Command::new("sh").args(["-c", script]).status().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    #[test]
    fn what_cargo_gives() {
        assert_eq!(std::env::var("GIVEN").unwrap(), "by cargo");
        assert_eq!(std::env::var("BY_THE_RUNNER").unwrap(), "yes");
        let here = std::env::current_dir().unwrap();
        assert!(here.join("next_to_the_manifest").exists());
        assert_eq!(std::env::var_os("PWD").unwrap(), here.as_os_str());
    }
}
