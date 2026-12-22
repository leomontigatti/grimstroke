//! The real binary, in a directory that is neither paired nor linked: it reaches
//! no network.

use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn start_leaves_run_in_the_background() {
    let dir = std::env::temp_dir().join(format!("grimstroke start {}", std::process::id()));
    std::fs::create_dir_all(dir.join("state")).unwrap();
    let start = Command::new(env!("CARGO_BIN_EXE_grimstroke"))
        .current_dir(&dir)
        .args(["--dir", "state", "start"])
        .output()
        .unwrap();
    assert!(start.status.success(), "{start:?}");
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let log = std::fs::read_to_string(dir.join("state/agent.log")).unwrap_or_default();
        // It got as far as an unpaired `run` does.
        if log.contains("not paired; run pair first") {
            break;
        }
        assert!(Instant::now() < until, "{log}");
        std::thread::sleep(Duration::from_millis(50));
    }
    // On Windows it may still hold them for a moment.
    let _ = std::fs::remove_dir_all(dir);
}
