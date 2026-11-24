#![cfg(windows)]
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// Exercise the installed helper protocol without a live topology or any physical desktop effects.
#[test]
fn watchdog_arms_and_exits_when_orphan_has_no_journal() {
    let directory = tempfile::tempdir().unwrap();
    let journal = directory.path().join("missing-state.json");
    for clean in [true, false] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_desk-service"))
            .arg("--recover-display")
            .arg(&journal)
            .arg(uuid::Uuid::new_v4().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ack = [0u8; 1];
        child.stdout.take().unwrap().read_exact(&mut ack).unwrap();
        assert_eq!(ack, *b"R");
        let mut pipe = child.stdin.take().unwrap();
        if clean {
            pipe.write_all(b"D").unwrap();
        }
        drop(pipe);
        let until = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() && Instant::now() < until {
            thread::sleep(Duration::from_millis(20));
        }
        if child.try_wait().unwrap().is_none() {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("watchdog did not exit");
        }
        assert!(child.wait().unwrap().success());
    }
}
