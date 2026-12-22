//! `run` in the background, without a window, and at each sign-in to Windows. It is
//! the user's own setting: nothing here needs an administrator.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// Starts `run` on its own and gives its process id: it outlives this process and
/// says all in `agent.log`.
pub fn start(dir: &Path) -> io::Result<u32> {
    let mut run = Command::new(std::env::current_exe()?);
    run.arg("--dir").arg(dir).arg("run");
    run.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut run, CREATE_NO_WINDOW);
        windows::share_no_std_handle();
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut run, 0);
    run.spawn().map(|run| run.id())
}

/// What Windows runs at sign-in.
#[cfg(any(windows, test))]
fn sign_in_line(exe: &str, dir: &str) -> String {
    // A backslash before the closing quote would escape it.
    let end = if dir.ends_with('\\') { "\\" } else { "" };
    format!(r#""{exe}" --dir "{dir}{end}" start"#)
}

#[cfg(windows)]
pub fn set_autostart(dir: &Path, on: bool) -> Result<(), String> {
    const NAME: &str = "grimstroke";
    if on {
        windows::add(NAME, dir)
    } else {
        windows::delete(NAME)
    }
}

#[cfg(not(windows))]
pub fn set_autostart(_: &Path, _: bool) -> Result<(), String> {
    Err("only on Windows".into())
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::io::{AsRawHandle as _, RawHandle};

    /// Every user has it; the one below comes with its first value.
    const PARENT: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion";
    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    /// Windows ignores a longer line.
    const MAX_LINE: usize = 260;

    unsafe extern "system" {
        fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
    }

    /// A child gets every handle that can be inherited, so whoever reads this
    /// process's output would wait for as long as the child lives.
    pub fn share_no_std_handle() {
        const HANDLE_FLAG_INHERIT: u32 = 1;
        for handle in [
            io::stdin().as_raw_handle(),
            io::stdout().as_raw_handle(),
            io::stderr().as_raw_handle(),
        ] {
            // SAFETY: it only changes a flag, and fails on what is not a handle.
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }

    /// What it printed; nothing when it failed, for whatever reason.
    fn reg(args: &[&str]) -> Result<Option<String>, String> {
        let done = Command::new("reg").args(args).stdin(Stdio::null()).output();
        let done = done.map_err(|e| format!("reg: {:?}", e.kind()))?;
        let printed = String::from_utf8_lossy(&done.stdout).into_owned();
        Ok(done.status.success().then_some(printed))
    }

    fn accepted(printed: Option<String>) -> Result<(), String> {
        printed.map(|_| ()).ok_or("Windows refused it".into())
    }

    pub fn add(name: &str, dir: &Path) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| format!("{:?}", e.kind()))?;
        let (Some(exe), Some(dir)) = (exe.to_str(), dir.to_str()) else {
            return Err("the path is not plain text".into());
        };
        let line = sign_in_line(exe, dir);
        if line.encode_utf16().count() > MAX_LINE {
            return Err("the paths are too long for Windows; use shorter folders".into());
        }
        accepted(reg(&[
            "add", KEY, "/v", name, "/t", "REG_SZ", "/d", &line, "/f",
        ])?)
    }

    pub fn delete(name: &str) -> Result<(), String> {
        if reg(&["query", KEY, "/v", name])?.is_some() {
            return accepted(reg(&["delete", KEY, "/v", name, "/f"])?);
        }
        // `reg` fails alike for a value that is not there and for a refusal.
        let keys = reg(&["query", PARENT])?.ok_or("Windows refused it")?;
        let has_run = keys
            .lines()
            .any(|key| key.trim().to_lowercase().ends_with(r"\currentversion\run"));
        if has_run {
            return accepted(reg(&["query", KEY])?);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_quotes_spaces_and_doubles_a_closing_backslash() {
        assert_eq!(
            sign_in_line(r"C:\My Apps\grimstroke.exe", r"C:\My State"),
            r#""C:\My Apps\grimstroke.exe" --dir "C:\My State" start"#
        );
        assert_eq!(
            sign_in_line("g.exe", r"D:\"),
            r#""g.exe" --dir "D:\\" start"#
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_keeps_the_line_until_it_is_deleted() {
        let name = format!("grimstroke-test-{}", std::process::id());
        let kept = || {
            let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
            let query = Command::new("reg")
                .args(["query", key, "/v", &name])
                .output();
            String::from_utf8_lossy(&query.unwrap().stdout).into_owned()
        };
        windows::add(&name, Path::new(r"C:\My State")).unwrap();
        let added = kept();
        windows::delete(&name).unwrap();
        assert!(added.contains(r#"" --dir "C:\My State" start"#), "{added}");
        assert!(!kept().contains(&name));
        // Not there any more.
        windows::delete(&name).unwrap();
    }
}
