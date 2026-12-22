//! `run` in the background, without a window, and at each sign-in to Windows. It is
//! the user's own setting: nothing here needs an administrator.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// Starts `run` on its own: it outlives this process and says all in `agent.log`.
pub fn start(dir: &Path) -> io::Result<()> {
    let mut run = Command::new(std::env::current_exe()?);
    run.arg("--dir").arg(dir).arg("run");
    run.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut run, CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut run, 0);
    run.spawn().map(|_| ())
}

/// What Windows runs at sign-in.
#[cfg(any(windows, test))]
fn line(exe: &str, dir: &str) -> String {
    // A backslash before the closing quote would escape it.
    let end = if dir.ends_with('\\') { "\\" } else { "" };
    format!(r#""{exe}" --dir "{dir}{end}" start"#)
}

#[cfg(windows)]
pub fn at_sign_in(dir: &Path, on: bool) -> Result<(), String> {
    windows::set("grimstroke", dir, on)
}

#[cfg(not(windows))]
pub fn at_sign_in(_: &Path, _: bool) -> Result<(), String> {
    Err("only on Windows".into())
}

#[cfg(windows)]
mod windows {
    use super::*;

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    /// Windows ignores a longer line.
    const MAX_LINE: usize = 260;

    fn reg(args: &[&str]) -> Result<Option<String>, String> {
        let done = Command::new("reg").args(args).stdin(Stdio::null()).output();
        let done = done.map_err(|e| format!("reg: {:?}", e.kind()))?;
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        Ok(done.status.success().then_some(said))
    }

    pub fn get(name: &str) -> Result<Option<String>, String> {
        reg(&["query", KEY, "/v", name])
    }

    pub fn set(name: &str, dir: &Path, on: bool) -> Result<(), String> {
        let done = if on {
            let exe = std::env::current_exe().map_err(|e| format!("{:?}", e.kind()))?;
            let (Some(exe), Some(dir)) = (exe.to_str(), dir.to_str()) else {
                return Err("the path is not plain text".into());
            };
            let line = line(exe, dir);
            if line.encode_utf16().count() > MAX_LINE {
                return Err("the paths are too long for Windows; use shorter folders".into());
            }
            reg(&["add", KEY, "/v", name, "/t", "REG_SZ", "/d", &line, "/f"])?
        } else if get(name)?.is_none() {
            return Ok(());
        } else {
            reg(&["delete", KEY, "/v", name, "/f"])?
        };
        done.map(|_| ()).ok_or("Windows refused the change".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_survives_spaces_and_a_closing_backslash() {
        assert_eq!(
            line(r"C:\My Apps\grimstroke.exe", r"C:\My State"),
            r#""C:\My Apps\grimstroke.exe" --dir "C:\My State" start"#
        );
        assert_eq!(line("g.exe", r"D:\"), r#""g.exe" --dir "D:\\" start"#);
    }

    #[cfg(windows)]
    #[test]
    fn windows_keeps_the_line_until_it_is_turned_off() {
        let name = format!("grimstroke-test-{}", std::process::id());
        let dir = Path::new(r"C:\My State");
        windows::set(&name, dir, true).unwrap();
        let kept = windows::get(&name).unwrap().unwrap();
        windows::set(&name, dir, false).unwrap();
        assert!(kept.contains(r#"" --dir "C:\My State" start"#), "{kept}");
        assert_eq!(windows::get(&name).unwrap(), None);
        // Off already.
        windows::set(&name, dir, false).unwrap();
    }
}
