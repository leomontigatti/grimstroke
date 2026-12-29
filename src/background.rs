//! `run` in the background, without a window, and at each sign-in to Windows. It is
//! the user's own setting: nothing here needs an administrator.

#[cfg(any(windows, test))]
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// Starts `run` on its own and gives its process id: it outlives this process and
/// says all in `agent.log`.
pub fn start(dir: &Path) -> io::Result<u32> {
    let exe = std::env::current_exe()?;
    #[cfg(windows)]
    return windows::start(&exe, &command_line(&exe, dir, "run"));
    #[cfg(unix)]
    {
        let mut run = Command::new(exe);
        run.arg("--dir").arg(dir).arg("run");
        run.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std::os::unix::process::CommandExt::process_group(&mut run, 0);
        run.spawn().map(|run| run.id())
    }
}

/// How Windows is told to run a command on a directory. No path there holds a quote.
#[cfg(any(windows, test))]
fn command_line(exe: &Path, dir: &Path, command: &str) -> OsString {
    let mut line = OsString::from("\"");
    line.push(exe);
    line.push(r#"" --dir ""#);
    line.push(dir);
    // Backslashes before the closing quote would escape it.
    let bytes = dir.as_os_str().as_encoded_bytes();
    let closing = bytes.iter().rev().take_while(|&&b| b == b'\\').count();
    line.push("\\".repeat(closing));
    line.push(format!("\" {command}"));
    line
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
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::process::CommandExt as _;
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{CloseHandle, FALSE};
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
    };

    /// Every user has it; the one below comes with its first value.
    const PARENT: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion";
    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    /// Windows ignores a longer line.
    const MAX_LINE: usize = 260;

    /// Without a window, and with no handle of this process: whoever reads the output of
    /// a handle it was given would wait for as long as `run` lives. `Command` hands on
    /// every inheritable one, those this process does not know of too.
    pub fn start(exe: &Path, line: &OsStr) -> io::Result<u32> {
        let exe: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
        let mut line: Vec<u16> = line.encode_wide().chain([0]).collect();
        // It names no standard handles, so `run` gets those of its own hidden console, or
        // none where grimstroke.manifest leaves it without one.
        // Naming some takes inheritance: without it `run` would get only their numbers,
        // and write its log lines to whichever file it opens under one of them.
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut run = PROCESS_INFORMATION::default();
        // SAFETY: both strings end in a zero, and all that is pointed to outlives the call.
        let started = unsafe {
            CreateProcessW(
                exe.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                FALSE,
                CREATE_NO_WINDOW,
                null(),
                null(),
                &startup,
                &mut run,
            )
        };
        if started == FALSE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so both are open and this process's to close.
        unsafe {
            CloseHandle(run.hThread);
            CloseHandle(run.hProcess);
        }
        Ok(run.dwProcessId)
    }

    /// What it printed; nothing when it failed, for whatever reason.
    fn reg(args: &[&str]) -> Result<Option<String>, String> {
        let mut reg = Command::new("reg");
        reg.args(args).stdin(Stdio::null());
        // Without a console to hand on (grimstroke.manifest), it would open one of its own.
        reg.creation_flags(CREATE_NO_WINDOW);
        let done = reg.output();
        let done = done.map_err(|e| format!("reg: {:?}", e.kind()))?;
        let printed = String::from_utf8_lossy(&done.stdout).into_owned();
        Ok(done.status.success().then_some(printed))
    }

    fn accepted(printed: Option<String>) -> Result<(), String> {
        printed.map(|_| ()).ok_or("Windows refused it".into())
    }

    pub fn add(name: &str, dir: &Path) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| format!("{:?}", e.kind()))?;
        let line = command_line(&exe, dir, "start");
        let Some(line) = line.to_str() else {
            return Err("the path is not plain text".into());
        };
        if line.encode_utf16().count() > MAX_LINE {
            return Err("the paths are too long for Windows; use shorter folders".into());
        }
        accepted(reg(&[
            "add", KEY, "/v", name, "/t", "REG_SZ", "/d", line, "/f",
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
    fn the_line_quotes_spaces_and_doubles_closing_backslashes() {
        let line = |exe: &str, dir: &str| command_line(exe.as_ref(), dir.as_ref(), "start");
        assert_eq!(
            line(r"C:\My Apps\grimstroke.exe", r"C:\My State"),
            r#""C:\My Apps\grimstroke.exe" --dir "C:\My State" start"#
        );
        assert_eq!(line("g.exe", r"D:\"), r#""g.exe" --dir "D:\\" start"#);
        assert_eq!(line("g.exe", r"D:\\"), r#""g.exe" --dir "D:\\\\" start"#);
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
