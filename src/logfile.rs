//! `agent.log`, and the one before it.

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// The two files together take up to twice this.
const LIMIT: u64 = 5 * 1024 * 1024;

pub struct LogFile {
    path: PathBuf,
    file: File,
    /// None while another process may be the one to start a new file.
    limit: Option<u64>,
}

impl LogFile {
    pub fn open(path: PathBuf) -> io::Result<Self> {
        let file = append(&path)?;
        Ok(Self {
            path,
            file,
            limit: None,
        })
    }

    /// From now on a full file becomes `agent.1.log`, in place of the one before. Only
    /// for the process that holds `agent.lock`: two would push each other's out.
    pub fn keep_small(&mut self) {
        // The holder before can have moved the open one aside.
        if let Ok(file) = append(&self.path) {
            self.file = file;
            self.limit = Some(LIMIT);
        }
    }

    pub fn write_line(&mut self, line: &str) {
        let full = |limit| self.file.metadata().is_ok_and(|m| m.len() >= limit);
        if self.limit.is_some_and(full) {
            // On Windows a program that has it open can refuse this: the same file then
            // goes on, and the next line tries again.
            let _ = std::fs::rename(&self.path, self.path.with_extension("1.log"));
            if let Ok(file) = append(&self.path) {
                self.file = file;
            }
        }
        let _ = writeln!(self.file, "{line}");
    }
}

fn append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_log_moves_aside_and_only_the_last_one_is_kept() {
        let dir = std::env::temp_dir().join(format!("grimstroke-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        let mut log = LogFile::open(dir.join("agent.log")).unwrap();
        // Another process, such as `status`: it writes to the same file and moves nothing.
        let mut other = LogFile::open(dir.join("agent.log")).unwrap();
        log.limit = Some(10);

        log.write_line("first line");
        other.write_line("from another");
        let before = (read("agent.log"), read("agent.1.log"));
        log.write_line("second line");
        let once = (read("agent.log"), read("agent.1.log"));
        log.write_line("third");
        let twice = (read("agent.log"), read("agent.1.log"));
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(before, ("first line\nfrom another\n".into(), String::new()));
        assert_eq!(once, ("second line\n".into(), before.0));
        assert_eq!(twice, ("third\n".into(), once.0));
    }

    #[test]
    fn a_log_moved_aside_while_waiting_for_the_lock_is_kept() {
        let dir = std::env::temp_dir().join(format!("grimstroke-handoff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        let mut holder = LogFile::open(dir.join("agent.log")).unwrap();
        let mut next = LogFile::open(dir.join("agent.log")).unwrap();
        holder.write_line("a full log");
        holder.limit = Some(1);
        holder.write_line("new");

        next.keep_small();
        next.limit = Some(10);
        next.write_line("next");
        let logs = (read("agent.log"), read("agent.1.log"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(logs, ("new\nnext\n".into(), "a full log\n".into()));
    }
}
