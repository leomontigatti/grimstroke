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

fn status(dir: &Path) -> String {
    let status = grimstroke(dir, &["status"]).output().unwrap();
    String::from_utf8(status.stdout).unwrap()
}

#[test]
fn run_waits_for_who_holds_the_lock_for_a_moment() {
    let dir = scratch("lock");
    std::fs::create_dir_all(dir.join("state")).unwrap();
    let lock = std::fs::File::create(dir.join("state/agent.lock")).unwrap();
    lock.lock().unwrap();
    // Not paired: it says so once it has the lock, and ends.
    let run = grimstroke(&dir, &["run"]).stdout(Stdio::piped()).spawn();
    let mut run = run.unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let waits = run.try_wait().unwrap().is_none();
    drop(lock);
    let said = run.wait_with_output().unwrap().stdout;
    std::fs::remove_dir_all(dir).unwrap();
    let said = String::from_utf8(said).unwrap();
    assert!(waits && said.contains("not paired"), "{said}");
}

#[test]
fn start_leaves_run_in_the_background() {
    leaves_run_in_the_background("start", |dir| {
        // A closing backslash, which on Windows could escape the quote after it.
        let state = format!("state{}", std::path::MAIN_SEPARATOR);
        let mut start = Command::new(env!("CARGO_BIN_EXE_grimstroke"));
        start.current_dir(dir).args(["--dir", &state, "start"]);
        start
    });
}

/// PowerShell gives `start` a copy of its own output, beside the three standard handles.
#[cfg(windows)]
#[test]
fn start_from_a_powershell_whose_output_is_read_leaves_run_in_the_background() {
    leaves_run_in_the_background("powershell", |dir| {
        let mut powershell = Command::new("powershell");
        powershell.current_dir(dir);
        powershell.env("GRIMSTROKE", env!("CARGO_BIN_EXE_grimstroke"));
        powershell.args([
            "-NoProfile",
            "-Command",
            "& $env:GRIMSTROKE --dir state start",
        ]);
        powershell
    });
}

/// With a product that never answers: `run` goes on waiting for it.
fn paired(name: &str) -> (PathBuf, std::net::TcpListener) {
    let dir = scratch(name);
    std::fs::create_dir_all(dir.join("state")).unwrap();
    let product = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", product.local_addr().unwrap());
    let pairing = format!(r#"{{"url":"{url}","token":"t"}}"#);
    std::fs::write(dir.join("state/product.json"), pairing).unwrap();
    (dir, product)
}

/// The process id `start` tells.
fn pid(said: &str) -> String {
    let pid = said.split(r#""pid":"#).nth(1).expect(said);
    pid.chars().take_while(char::is_ascii_digit).collect()
}

/// What `status` says once it tells of a `run`, or in the end.
fn status_of_run(dir: &Path) -> String {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let told = status(dir);
        if told.contains(r#""running":true"#) || Instant::now() >= until {
            return told;
        }
    }
}

fn kill(pid: &str) -> bool {
    let end = if cfg!(windows) {
        Command::new("taskkill").args(["/PID", pid, "/F"]).output()
    } else {
        Command::new("kill").arg(pid).output()
    };
    end.unwrap().status.success()
}

#[test]
fn a_second_start_says_that_it_is_already_running_and_starts_nothing() {
    let (dir, _product) = paired("second");
    let first = grimstroke(&dir, &["start"]).output().unwrap();
    let first = pid(&String::from_utf8(first.stdout).unwrap());
    let before = status_of_run(&dir);
    let second = grimstroke(&dir, &["start"]).output().unwrap();
    // A `run` that it started would give up after 2 s, and say so.
    std::thread::sleep(Duration::from_secs(3));
    let after = status(&dir);
    let log = std::fs::read_to_string(dir.join("state/agent.log")).unwrap();
    let ended = kill(&first);
    let _ = std::fs::remove_dir_all(dir);
    let said = String::from_utf8(second.stdout).unwrap();
    assert!(before.contains(r#""running":true"#), "{before}{log}");
    assert_eq!(second.status.code(), Some(1), "{said}");
    assert!(said.contains("already running"), "{said}");
    assert!(!log.contains("another grimstroke process"), "{log}");
    assert!(after.contains(r#""running":true"#) && ended, "{after}");
}

#[test]
fn start_waits_for_who_holds_the_lock_for_a_moment() {
    let (dir, _product) = paired("moment");
    let lock = std::fs::File::create(dir.join("state/agent.lock")).unwrap();
    lock.lock().unwrap();
    // Left by a `run` that was killed.
    std::fs::write(dir.join("state/run.json"), "{}").unwrap();
    let start = grimstroke(&dir, &["start"]).stdout(Stdio::piped()).spawn();
    let mut start = start.unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let waits = start.try_wait().unwrap().is_none();
    drop(lock);
    let start = start.wait_with_output().unwrap();
    let said = String::from_utf8(start.stdout).unwrap();
    let run = pid(&said);
    let told = status_of_run(&dir);
    let ended = kill(&run);
    let _ = std::fs::remove_dir_all(dir);
    assert!(waits && start.status.success(), "{said}");
    assert!(told.contains(r#""running":true"#) && ended, "{told}");
}

#[test]
fn start_does_not_take_another_command_for_a_run() {
    let (dir, _product) = paired("other");
    let lock = std::fs::File::create(dir.join("state/agent.lock")).unwrap();
    lock.lock().unwrap();
    let start = grimstroke(&dir, &["start"]).output().unwrap();
    drop(lock);
    let _ = std::fs::remove_dir_all(dir);
    let said = String::from_utf8(start.stdout).unwrap();
    assert_eq!(start.status.code(), Some(1), "{said}");
    assert!(
        said.contains("another grimstroke process") && !said.contains("already running"),
        "{said}"
    );
}

/// While it disconnects it still holds the lock, and `start` would take it for running.
#[cfg(unix)]
#[test]
fn a_run_told_to_stop_no_longer_says_that_it_runs() {
    let (dir, _product) = paired("stopped");
    let run = grimstroke(&dir, &["run"]).stdout(Stdio::null()).spawn();
    let mut run = run.unwrap();
    let told = status_of_run(&dir);
    let stop = Command::new("kill")
        .args(["-INT", &run.id().to_string()])
        .status();
    run.wait().unwrap();
    let left = dir.join("state/run.json").exists();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(told.contains(r#""running":true"#) && stop.unwrap().success());
    assert!(!left);
}

fn leaves_run_in_the_background(name: &str, start: impl Fn(&Path) -> Command) {
    let (dir, _product) = paired(name);

    let mut start = start(&dir);
    let mut start = start.stdout(Stdio::piped()).spawn().unwrap();
    let mut output = BufReader::new(start.stdout.take().unwrap());
    let mut said = String::new();
    output.read_line(&mut said).unwrap();
    // The pipe closes only if `run` does not hold it.
    let (tell, closed) = mpsc::channel();
    std::thread::spawn(move || tell.send(output.read_to_end(&mut Vec::new())));
    let closed = closed.recv_timeout(Duration::from_secs(10));
    let pid = pid(&said);

    // From the start: asking takes the lock for a moment, and `run` has to wait for it.
    let told = status_of_run(&dir);
    let log = std::fs::read_to_string(dir.join("state/agent.log")).unwrap_or_default();
    let ended = kill(&pid);
    // What `run` left behind says it is there. The lock can outlive it for a moment.
    let until = Instant::now() + Duration::from_secs(20);
    let mut after = told.clone();
    while after.contains(r#""running":true"#) && Instant::now() < until {
        after = status(&dir);
    }
    // On Windows it may still hold them for a moment.
    let _ = std::fs::remove_dir_all(dir);
    assert!(start.wait().unwrap().success(), "{said}");
    for state in [
        r#""running":true"#,
        r#""whatsapp":"unlinked""#,
        r#""product_connected":false"#,
        r#""to_hand_over":0"#,
    ] {
        assert!(told.contains(state), "{told}{log}");
    }
    assert!(after.contains(r#""running":false"#), "{after}");
    assert!(ended, "{log}");
    assert!(matches!(closed, Ok(Ok(_))), "run holds the output of start");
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
