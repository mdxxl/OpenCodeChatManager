use crate::discovery::Cli;
use crate::language::{tr, trf};
use crate::{err, Result};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, HWND, INVALID_HANDLE_VALUE, LPARAM};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};

#[derive(Debug)]
pub struct OpenCodeRunning;

impl fmt::Display for OpenCodeRunning {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(tr(
            "OpenCode ещё работает. Завершите задачи, затем закройте процессы и повторите операцию.",
            "OpenCode is still running. Finish any tasks, then close its processes and try again.",
        ))
    }
}

impl std::error::Error for OpenCodeRunning {}

pub fn require_closed(executable: &Path) -> Result<()> {
    if !targets(&executable.canonicalize()?)?.is_empty() {
        return Err(OpenCodeRunning.into());
    }
    Ok(())
}

pub fn close(cli: &Cli, force: bool) -> Result<bool> {
    let executable = cli.executable.canonicalize()?;
    let active = targets(&executable)?;
    if active.is_empty() {
        return Ok(true);
    }
    if force {
        terminate(&active, &executable);
    } else {
        let handles: Vec<_> = active
            .into_iter()
            .filter_map(|id| open_target(id, &executable, 0).map(|handle| (id, handle)))
            .collect();
        let windows: HashSet<_> = handles.iter().map(|(id, _)| *id).collect();
        unsafe {
            EnumWindows(
                Some(close_window),
                &windows as *const HashSet<u32> as LPARAM,
            );
        }
        drop(handles);
        if wait_for_exit(&executable, Duration::from_secs(1))? {
            return Ok(true);
        }
        cli.stop_service();
    }
    wait_for_exit(&executable, Duration::from_secs(2))
}

fn wait_for_exit(executable: &Path, timeout: Duration) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        if targets(executable)?.is_empty() {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn terminate(ids: &[u32], executable: &Path) {
    for &id in ids {
        if let Some(process) = open_target(id, executable, PROCESS_TERMINATE) {
            unsafe { TerminateProcess(process.as_raw_handle(), 1) };
        }
    }
}

unsafe extern "system" fn close_window(window: HWND, context: LPARAM) -> i32 {
    let targets = &*(context as *const HashSet<u32>);
    let mut pid = 0;
    GetWindowThreadProcessId(window, &mut pid);
    if targets.contains(&pid) && IsWindowVisible(window) != 0 {
        PostMessageW(window, WM_CLOSE, 0, 0);
    }
    1
}

fn targets(executable: &Path) -> Result<Vec<u32>> {
    let scan = || -> io::Result<Vec<u32>> {
        let current = std::process::id();
        let session = session_id(current).ok_or_else(io::Error::last_os_error)?;
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut next = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
        let mut ids = Vec::new();
        let chosen_name = executable.file_name().unwrap_or_default();
        while next != 0 {
            let id = entry.th32ProcessID;
            let name_len = entry
                .szExeFile
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = OsString::from_wide(&entry.szExeFile[..name_len]);
            let known = known_name(&name.to_string_lossy());
            if id != current
                && (known || name.eq_ignore_ascii_case(chosen_name))
                && session_id(id) == Some(session)
                && (known || open_target(id, executable, 0).is_some())
            {
                ids.push(id);
            }
            next = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
            return Err(error);
        }
        Ok(ids)
    };
    scan().map_err(|error| {
        err(trf!(
            "Не удалось проверить процессы OpenCode. {error}",
            "Could not check for running OpenCode processes. {error}"
        ))
    })
}

fn session_id(id: u32) -> Option<u32> {
    let mut session = 0;
    (unsafe { ProcessIdToSessionId(id, &mut session) } != 0).then_some(session)
}

fn known_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "opencode.exe"
            | "opencode-cli.exe"
            | "opencode-desktop.exe"
            | "opencode desktop.exe"
            | "opencode-windows-x64.exe"
            | "opencode-windows-x64-baseline.exe"
            | "opencode-windows-arm64.exe"
    )
}

fn open_target(id: u32, executable: &Path, access: u32) -> Option<OwnedHandle> {
    let current = std::process::id();
    if id == current || session_id(id)? != session_id(current)? {
        return None;
    }
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | access, 0, id) };
    if raw.is_null() {
        return None;
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut buffer = vec![0u16; 32768];
    let mut len = buffer.len() as u32;
    if unsafe { QueryFullProcessImageNameW(raw, 0, buffer.as_mut_ptr(), &mut len) } == 0 {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&buffer[..len as usize]));
    let name = path.file_name()?.to_string_lossy();
    (known_name(&name) || path.canonicalize().is_ok_and(|path| path == executable))
        .then_some(handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    struct Fixture(Child);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn force_closes_the_selected_executable_only() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let launch = |folder: &str| -> Result<_> {
            let folder = directory.path().join(folder);
            fs::create_dir(&folder)?;
            let exe = folder.join("manager-process-test.exe");
            fs::copy(std::env::current_exe()?, &exe)?;
            let process = Command::new(&exe)
                .args(["--ignored", "--exact", "processes::tests::hold_fixture"])
                .env("OPENCODE_MANAGER_TEST_HOLD", "1")
                .stdout(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()?;
            Ok((exe.canonicalize()?, Fixture(process)))
        };
        let (selected, mut target) = launch("selected")?;
        let (_, mut unrelated) = launch("unrelated")?;
        let candidates = targets(&selected)?;
        assert!(candidates.contains(&target.0.id()));
        assert!(!candidates.contains(&unrelated.0.id()));
        terminate(&[target.0.id(), unrelated.0.id()], &selected);
        let deadline = Instant::now() + Duration::from_secs(3);
        while target.0.try_wait()?.is_none() {
            assert!(Instant::now() < deadline, "test process is still running");
            thread::sleep(Duration::from_millis(20));
        }
        assert!(unrelated.0.try_wait()?.is_none());
        Ok(())
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn hold_fixture() {
        if std::env::var_os("OPENCODE_MANAGER_TEST_HOLD").is_some() {
            thread::sleep(Duration::from_secs(20));
        }
    }
}
