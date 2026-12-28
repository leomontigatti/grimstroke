//! `scripts/test-lock.sh` and the Stop hook that calls it, on a throwaway lock and a made-up
//! memory reading, never the machine's own. Linux only: nothing on Windows calls them.
#![cfg(target_os = "linux")]

use std::io::{BufRead as _, BufReader, Read as _};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::time::Duration;

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/test-lock.sh");
const HOOK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/.agents/hooks/stop-clippy.sh");
const PLENTY_KB: u32 = 8_000_000;
const SCARCE_KB: u32 = 1_000_000;

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = format!("grimstroke test-lock {name} {}", std::process::id());
        let dir = std::env::temp_dir().join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let scratch = Self(dir);
        scratch.set_available(PLENTY_KB);
        scratch
    }

    /// What a queued command prints. It is there only once `allow` ran, so a command that
    /// did not wait fails.
    fn permit(&self) -> String {
        self.0.join("permit").to_str().unwrap().to_owned()
    }

    fn allow(&self) {
        // Time for a command that does not wait to run, and fail.
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(self.permit(), "permit").unwrap();
    }

    fn set_available(&self, kb: u32) {
        let reading = format!("MemTotal: 16000000 kB\nMemAvailable: {kb} kB\n");
        // In one step: the script may be reading it.
        std::fs::write(self.0.join("next"), reading).unwrap();
        std::fs::rename(self.0.join("next"), self.0.join("meminfo")).unwrap();
    }

    /// Only these variables: the suite itself runs under the lock, and in CI, and both
    /// mark the environment.
    fn command(&self, program: &str, wait_seconds: u32) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TEST_LOCK_FILE", self.0.join("lock"))
            .env("TEST_LOCK_MEMINFO", self.0.join("meminfo"))
            .env("TEST_LOCK_WAIT_SECONDS", wait_seconds.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn locked(&self, wait_seconds: u32, command: &[&str]) -> Command {
        let mut locked = self.command("sh", wait_seconds);
        locked.arg(SCRIPT).args(command);
        locked
    }

    /// A run that holds the lock until its input closes.
    fn hold(&self) -> Child {
        self.hold_with("echo holding; cat")
    }

    /// A run of a shell command that says `holding` once it is ready, in a process group of
    /// its own.
    fn hold_with(&self, command: &str) -> Child {
        let mut holder = self.locked(10, &["sh", "-c", command]);
        holder.stdin(Stdio::piped()).process_group(0);
        let mut holder = holder.spawn().unwrap();
        let mut said = String::new();
        let mut stdout = BufReader::new(holder.stdout.take().unwrap());
        stdout.read_line(&mut said).unwrap();
        assert_eq!(said, "holding\n");
        holder
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn outcome(command: &mut Command) -> (Option<i32>, String) {
    let output = command.output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    (output.status.code(), stdout)
}

/// The first line it says while it waits. Hold the pipe: the script goes on writing to it.
fn first_line(run: &mut Child) -> (String, BufReader<ChildStderr>) {
    let mut stderr = BufReader::new(run.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    (line, stderr)
}

fn stdout_at_end(mut run: Child) -> (Option<i32>, String) {
    let mut stdout = String::new();
    let mut pipe = run.stdout.take().unwrap();
    pipe.read_to_string(&mut stdout).unwrap();
    (run.wait().unwrap().code(), stdout)
}

fn end(mut holder: Child) {
    drop(holder.stdin.take());
    holder.wait().unwrap();
}

#[test]
fn a_run_waits_for_the_one_that_holds_the_lock_and_says_so() {
    let scratch = Scratch::new("queue");
    let holder = scratch.hold();
    let mut second = scratch.locked(10, &["cat", &scratch.permit()]);
    let mut second = second.spawn().unwrap();
    let (said, _stderr) = first_line(&mut second);
    scratch.allow();
    end(holder);
    assert!(said.contains("waiting up to 10s"), "{said}");
    assert_eq!(stdout_at_end(second), (Some(0), "permit".into()));
}

#[test]
fn a_run_gives_up_with_75_while_the_lock_stays_held() {
    let scratch = Scratch::new("held");
    let holder = scratch.hold();
    let second = outcome(&mut scratch.locked(1, &["echo", "built"]));
    end(holder);
    assert_eq!(second, (Some(75), String::new()));
}

#[test]
fn a_locked_run_inside_a_locked_one_does_not_wait_for_it() {
    let scratch = Scratch::new("nested");
    let nested = ["sh", SCRIPT, "sh", "-c", "echo built; exit 3"];
    let outer = outcome(&mut scratch.locked(1, &nested));
    assert_eq!(outer, (Some(3), "built\n".into()));
}

#[test]
fn what_an_ended_run_left_behind_waits_like_any_other() {
    let scratch = Scratch::new("leftover");
    let (_, ended) = outcome(&mut scratch.locked(1, &["printenv", "STACK_LOCK_HELD"]));
    assert!(ended.trim().parse::<u32>().is_ok(), "{ended}");
    let holder = scratch.hold();
    let mut leftover = scratch.locked(1, &["echo", "built"]);
    let leftover = outcome(leftover.env("STACK_LOCK_HELD", ended.trim()));
    end(holder);
    assert_eq!(leftover, (Some(75), String::new()));
}

/// Sends TERM to a run whose command ends at once and leaves a child cleaning up, which a
/// second TERM cuts short. `target` gives what `kill` signals from the script's process id.
/// Gives what the next run in the queue then reads, and the exit code of the first.
fn terminated(name: &str, target: impl Fn(u32) -> String) -> ((Option<i32>, String), Option<i32>) {
    let scratch = Scratch::new(name);
    let log = scratch.0.join("log");
    std::fs::write(&log, "").unwrap();
    let cleanup = "trap - TERM; sleep 1; echo cleaned >>\"$LOG\"; exit";
    // Its wait has an end: a stopped suite cannot clean it up.
    let wait = "for _ in $(seq 300); do sleep 0.1; done";
    let child = format!("trap '{cleanup}' TERM; echo holding; {wait}");
    let command = format!("LOG='{}'; ({child}) & wait", log.display());
    let mut first = scratch.hold_with(&command);
    let mut second = scratch.locked(10, &["cat", log.to_str().unwrap()]);
    let mut second = second.spawn().unwrap();
    let (said, _stderr) = first_line(&mut second);

    let mut kill = Command::new("kill");
    kill.args(["-s", "TERM", "--", &target(first.id())]);
    assert!(kill.status().unwrap().success());
    let second = stdout_at_end(second);
    let first = first.wait().unwrap().code();
    assert!(said.contains("waiting up to"), "{said}");
    (second, first)
}

#[test]
fn a_term_to_the_script_alone_ends_what_the_command_started_before_the_lock_is_freed() {
    let ended = terminated("term alone", |script| script.to_string());
    assert_eq!(ended, ((Some(0), "cleaned\n".into()), Some(143)));
}

#[test]
fn a_term_to_the_group_reaches_what_the_command_started_once_and_the_lock_waits_for_it() {
    let ended = terminated("term group", |script| format!("-{script}"));
    assert_eq!(ended, ((Some(0), "cleaned\n".into()), Some(143)));
}

#[test]
fn a_run_with_no_memory_reading_says_so_and_starts() {
    let scratch = Scratch::new("no reading");
    std::fs::write(scratch.0.join("meminfo"), "MemTotal: 16000000 kB\n").unwrap();
    let mut run = scratch.locked(1, &["echo", "built"]).spawn().unwrap();
    let (said, _stderr) = first_line(&mut run);
    assert!(said.contains("without the memory check"), "{said}");
    assert_eq!(stdout_at_end(run), (Some(0), "built\n".into()));
}

#[test]
fn a_run_waits_for_free_memory_and_says_so() {
    let scratch = Scratch::new("memory");
    scratch.set_available(SCARCE_KB);
    let mut run = scratch.locked(10, &["cat", &scratch.permit()]);
    let mut run = run.spawn().unwrap();
    let (said, _stderr) = first_line(&mut run);
    scratch.allow();
    scratch.set_available(PLENTY_KB);
    assert!(said.contains("memory"), "{said}");
    assert_eq!(stdout_at_end(run), (Some(0), "permit".into()));
}

#[test]
fn a_run_gives_up_with_75_while_memory_stays_short() {
    let scratch = Scratch::new("short");
    scratch.set_available(SCARCE_KB);
    let run = outcome(&mut scratch.locked(1, &["echo", "built"]));
    assert_eq!(run, (Some(75), String::new()));
}

#[test]
fn ci_waits_for_neither_the_lock_nor_memory() {
    let scratch = Scratch::new("ci");
    let holder = scratch.hold();
    scratch.set_available(SCARCE_KB);
    let run = outcome(scratch.locked(1, &["echo", "built"]).env("CI", "true"));
    end(holder);
    assert_eq!(run, (Some(0), "built\n".into()));
}

/// A repository with a changed `.rs` file, and a `cargo` that always fails as clippy does.
fn stop_hook(scratch: &Scratch) -> Command {
    let project = scratch.0.join("project");
    std::fs::create_dir_all(project.join("scripts")).unwrap();
    std::fs::copy(SCRIPT, project.join("scripts/test-lock.sh")).unwrap();
    std::fs::write(project.join("changed.rs"), "").unwrap();
    let git = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&project)
        .status();
    assert!(git.unwrap().success());

    let bin = scratch.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("cargo"), "#!/bin/sh\nexit 101\n").unwrap();
    std::fs::set_permissions(bin.join("cargo"), PermissionsExt::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap();

    let mut hook = scratch.command(HOOK, 1);
    hook.env("CLAUDE_PROJECT_DIR", &project)
        .env("PATH", format!("{}:{path}", Path::new(&bin).display()));
    hook
}

#[test]
fn the_stop_hook_blocks_on_a_clippy_failure_and_not_when_clippy_did_not_run() {
    let scratch = Scratch::new("hook");
    let failed = stop_hook(&scratch).output().unwrap().status.code();
    assert_eq!(failed, Some(2));

    let holder = scratch.hold();
    let gave_up = outcome(&mut stop_hook(&scratch));
    end(holder);
    let no_such_dir = scratch.0.join("missing/lock");
    let broken = outcome(stop_hook(&scratch).env("TEST_LOCK_FILE", no_such_dir));
    for (code, stdout) in [gave_up, broken] {
        assert_eq!(code, Some(0));
        let said: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert!(said["systemMessage"].is_string(), "{said}");
    }
}
