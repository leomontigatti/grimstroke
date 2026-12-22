//! The real binary. The directory is never linked, so WhatsApp is not reached.

use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn grimstroke(dir: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_grimstroke"))
        .current_dir(dir)
        .args(["--dir", "state"])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn start_leaves_run_in_the_background() {
    let dir = std::env::temp_dir().join(format!("grimstroke start {}", std::process::id()));
    std::fs::create_dir_all(dir.join("state")).unwrap();
    // A product that never answers: `run` goes on waiting for it.
    let product = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", product.local_addr().unwrap());
    let pairing = format!(r#"{{"url":"{url}","token":"t"}}"#);
    std::fs::write(dir.join("state/product.json"), pairing).unwrap();

    // Its output is a pipe: this comes back only if `run` does not hold it.
    let asked = Instant::now();
    let start = grimstroke(&dir, &["start"]);
    let took = asked.elapsed();
    let said = format!("{start:?}").replace(r#"\""#, "\"");
    let pid = said.split(r#""pid":"#).nth(1).expect(&said);
    let pid: String = pid.chars().take_while(char::is_ascii_digit).collect();

    let until = Instant::now() + Duration::from_secs(20);
    let mut running = false;
    while !running && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
        let status = grimstroke(&dir, &["status"]);
        running = String::from_utf8_lossy(&status.stderr).contains("another grimstroke")
            || String::from_utf8_lossy(&status.stdout).contains("another grimstroke");
    }
    let log = std::fs::read_to_string(dir.join("state/agent.log")).unwrap_or_default();
    let end = if cfg!(windows) {
        Command::new("taskkill").args(["/PID", &pid, "/F"]).output()
    } else {
        Command::new("kill").arg(&pid).output()
    };
    let ended = end.unwrap().status.success();
    // On Windows it may still hold them for a moment.
    let _ = std::fs::remove_dir_all(dir);
    assert!(start.status.success(), "{said}");
    assert!(running, "{log}");
    assert!(ended, "{log}");
    assert!(took < Duration::from_secs(10), "{took:?}");
}

#[test]
fn start_refuses_a_directory_that_is_not_there() {
    let start = grimstroke(&std::env::temp_dir(), &["--dir", "not there", "start"]);
    assert_eq!(start.status.code(), Some(1));
}

#[cfg(windows)]
#[test]
fn the_program_needs_no_runtime_that_windows_lacks() {
    let exe = std::fs::read(env!("CARGO_BIN_EXE_grimstroke")).unwrap();
    let exe = String::from_utf8_lossy(&exe).to_lowercase();
    assert!(!exe.contains("vcruntime140.dll"));
}
