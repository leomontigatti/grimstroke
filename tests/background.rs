//! The real binary. The directory is never linked, so WhatsApp is not reached.

use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("grimstroke {name} {}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// On its state directory, by a relative path.
fn grimstroke(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_grimstroke"));
    command.current_dir(dir).args(["--dir", "state"]).args(args);
    command
}

#[test]
fn start_leaves_run_in_the_background() {
    let dir = scratch("start");
    std::fs::create_dir_all(dir.join("state")).unwrap();
    // A product that never answers: `run` goes on waiting for it.
    let product = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", product.local_addr().unwrap());
    let pairing = format!(r#"{{"url":"{url}","token":"t"}}"#);
    std::fs::write(dir.join("state/product.json"), pairing).unwrap();

    let mut start = grimstroke(&dir, &["start"]);
    let mut start = start.stdout(Stdio::piped()).spawn().unwrap();
    let mut output = BufReader::new(start.stdout.take().unwrap());
    let mut said = String::new();
    output.read_line(&mut said).unwrap();
    // The pipe closes only if `run` does not hold it.
    let (tell, closed) = mpsc::channel();
    std::thread::spawn(move || tell.send(output.read_to_end(&mut Vec::new())));
    let closed = closed.recv_timeout(Duration::from_secs(10));
    let pid = said.split(r#""pid":"#).nth(1).expect(&said);
    let pid: String = pid.chars().take_while(char::is_ascii_digit).collect();

    let until = Instant::now() + Duration::from_secs(20);
    // `run` makes it once it has the lock; asking `status` before would take that.
    while !dir.join("state/journal.sqlite").exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    let status = grimstroke(&dir, &["status"]).output().unwrap();
    let running = String::from_utf8_lossy(&status.stdout).contains("another grimstroke");
    let log = std::fs::read_to_string(dir.join("state/agent.log")).unwrap_or_default();
    let end = if cfg!(windows) {
        Command::new("taskkill").args(["/PID", &pid, "/F"]).output()
    } else {
        Command::new("kill").arg(&pid).output()
    };
    let ended = end.unwrap().status.success();
    // On Windows it may still hold them for a moment.
    let _ = std::fs::remove_dir_all(dir);
    assert!(start.wait().unwrap().success(), "{said}");
    assert!(running, "{log}");
    assert!(ended, "{log}");
    assert!(closed.is_ok(), "run holds the output of start");
}

#[test]
fn start_refuses_a_directory_that_is_not_there() {
    let dir = scratch("missing");
    let start = grimstroke(&dir, &["start"]).output().unwrap();
    assert_eq!(start.status.code(), Some(1));
    assert!(!dir.join("state").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn run_does_not_connect_when_it_might_forget_a_stop() {
    let dir = scratch("spare");
    // No file can be written where a directory is.
    std::fs::create_dir_all(dir.join("state/stop.spare")).unwrap();
    let run = grimstroke(&dir, &["run"]).output().unwrap();
    let said = String::from_utf8_lossy(&run.stdout).into_owned();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(run.status.code(), Some(1));
    assert!(said.contains("stop.spare cannot be written"), "{said}");
}

#[cfg(windows)]
#[test]
fn the_program_does_not_name_the_visual_c_runtime() {
    let exe = std::fs::read(env!("CARGO_BIN_EXE_grimstroke")).unwrap();
    let exe = String::from_utf8_lossy(&exe).to_lowercase();
    assert!(!exe.contains("vcruntime140.dll"));
}
