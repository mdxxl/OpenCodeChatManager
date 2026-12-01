use crate::language::{tr, trf};
use crate::{err, Result};
use std::collections::HashSet;
use std::env;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

pub struct Cli {
    pub executable: PathBuf,
    pub version: String,
}

impl Cli {
    pub fn v2_or_newer(&self) -> bool {
        self.version
            .split('.')
            .next()
            .and_then(|part| part.parse::<u32>().ok())
            >= Some(2)
    }

    pub fn database(&self) -> Result<PathBuf> {
        let output = run(&self.executable, &["debug", "paths", "db"], 10).or_else(|error| {
            if self.v2_or_newer() {
                Err(error)
            } else {
                run(&self.executable, &["db", "path"], 10)
            }
        })?;
        let path = PathBuf::from(output.trim());
        if !path.is_absolute() {
            return Err(err(trf!(
                "OpenCode не вернул путь к локальной базе: {}",
                "OpenCode did not return a local database path: {}",
                output.trim()
            )));
        }
        Ok(path)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        if !is_session_id(id) {
            return Err(err(tr("Некорректный ID сессии.", "Invalid session ID.")));
        }
        let mut args = vec!["session", "delete"];
        if self.v2_or_newer() {
            args.push("--standalone");
        }
        args.push(id);
        run(&self.executable, &args, 45).map(drop)
    }

    pub fn stop_service(&self) {
        if self.v2_or_newer() {
            // Some installs only have a standalone client. Verify closure by process state.
            let _ = run(&self.executable, &["service", "stop"], 8);
        }
    }
}

pub fn is_session_id(id: &str) -> bool {
    id.strip_prefix("ses_").is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

pub fn find_opencode(selected: Option<PathBuf>) -> Result<Cli> {
    if let Some(path) = selected {
        return validate(path);
    }
    let mut candidates: Vec<_> = env::var_os("OPENCODE_MANAGER_EXECUTABLE")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    if let Some(app_data) = env::var_os("APPDATA") {
        let directory = PathBuf::from(app_data).join("ai.opencode.desktop/cli");
        if let Ok(entries) = directory.read_dir() {
            let mut versions: Vec<_> = entries
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name();
                    let numbers: Vec<u32> = name
                        .to_str()?
                        .split('-')
                        .next()?
                        .split('.')
                        .map(str::parse)
                        .collect::<std::result::Result<_, _>>()
                        .ok()?;
                    (numbers.len() == 3).then(|| (numbers, entry.path().join("opencode-cli.exe")))
                })
                .collect();
            versions.sort_by(|left, right| right.cmp(left));
            candidates.extend(versions.into_iter().map(|(_, path)| path));
        }
    }
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path).filter(|path| path.is_absolute()) {
            candidates
                .extend(["opencode.exe", "opencode-cli.exe"].map(|name| directory.join(name)));
        }
    }
    for (variable, paths) in [
        ("LOCALAPPDATA", &[
            "Programs/opencode/opencode.exe", "Programs/OpenCode/opencode-cli.exe",
            "Programs/OpenCode/resources/opencode-cli.exe", "Microsoft/WinGet/Links/opencode.exe",
            "pnpm/opencode.exe", "opencode/opencode.exe",
        ][..]),
        ("APPDATA", &[
            "npm/node_modules/opencode-ai/node_modules/opencode-windows-x64/bin/opencode.exe",
            "npm/node_modules/opencode-ai/node_modules/opencode-windows-x64-baseline/bin/opencode.exe",
            "npm/node_modules/opencode-ai/node_modules/opencode-windows-arm64/bin/opencode.exe",
        ][..]),
        ("USERPROFILE", &[
            ".opencode/bin/opencode.exe", ".bun/bin/opencode.exe", "scoop/shims/opencode.exe",
            "scoop/apps/opencode/current/opencode.exe", ".local/bin/opencode.exe",
        ][..]),
        ("ProgramFiles", &["OpenCode/opencode.exe", "OpenCode/resources/opencode-cli.exe"][..]),
    ] {
        if let Some(root) = env::var_os(variable).map(PathBuf::from) {
            candidates.extend(paths.iter().map(|path| root.join(path)));
        }
    }
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|path| path.is_file() && seen.insert(path.to_string_lossy().to_lowercase()))
        .find_map(|path| validate(path).ok())
        .ok_or_else(|| err(tr(
            "OpenCode CLI не найден. Установите OpenCode или выберите его EXE в разделе «Подключение».",
            "OpenCode CLI was not found. Install OpenCode or select its EXE under Connection.",
        )))
}

fn validate(executable: PathBuf) -> Result<Cli> {
    if !executable.is_absolute()
        || !executable.is_file()
        || !executable
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(err(tr(
            "Выберите EXE-файл OpenCode CLI.",
            "Select the OpenCode CLI EXE.",
        )));
    }
    let output = run(&executable, &["--version"], 8)?;
    let version = output
        .lines()
        .rev()
        .map(str::trim)
        .find_map(|line| {
            let version = line.strip_prefix("opencode ").unwrap_or(line);
            let version = version.strip_prefix('v').unwrap_or(version);
            let mut numbers = version.splitn(3, '.');
            numbers.next()?.parse::<u32>().ok()?;
            numbers.next()?.parse::<u32>().ok()?;
            numbers
                .next()?
                .split(['-', '+'])
                .next()?
                .parse::<u32>()
                .ok()?;
            Some(version.to_owned())
        })
        .ok_or_else(|| {
            err(tr(
                "Не удалось определить версию OpenCode.",
                "Could not identify the OpenCode version.",
            ))
        })?;
    Ok(Cli {
        executable,
        version,
    })
}

fn run(exe: &Path, args: &[&str], timeout: u64) -> Result<String> {
    let mut child = Command::new(exe)
        .creation_flags(CREATE_NO_WINDOW)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let read = |mut pipe: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes)?;
            Ok::<_, std::io::Error>(
                String::from_utf8_lossy(&bytes)
                    .trim_start_matches('\u{feff}')
                    .to_owned(),
            )
        })
    };
    let out = read(Box::new(child.stdout.take().expect("piped stdout")));
    let errors = read(Box::new(child.stderr.take().expect("piped stderr")));
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if out.is_finished() && errors.is_finished() => {
                let stdout = out.join().map_err(|_| err("OpenCode stdout"))??;
                let stderr = errors.join().map_err(|_| err("OpenCode stderr"))??;
                if status.success() {
                    return Ok(stdout);
                }
                let detail: String = stderr.trim().chars().take(1000).collect();
                return Err(err(trf!(
                    "OpenCode завершился с кодом {status}. {detail}",
                    "OpenCode exited with status {status}. {detail}"
                )));
            }
            Ok(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                result?;
                return Err(err(tr(
                    "Истекло время ожидания OpenCode.",
                    "OpenCode timed out.",
                )));
            }
        }
    }
}
