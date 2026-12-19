//! Putting the `ducklocal` command on the PATH, and telling AI agents about it.
//!
//! Installing the app does neither: a `.app` bundle, a zip or a tarball puts
//! the executable somewhere no shell looks, and an agent that has never heard
//! of DuckLocal will not go looking. Both are one click from the window, in
//! the "Command line & AI" dialog.
//!
//! Blocking functions; call via `smol::unblock` from UI code. On macOS the
//! install may wait on the system's administrator prompt.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context as _, Result};

use crate::storage::files::same_file;

/// The skill agents load to learn the CLI: `skills/ducklocal` in this
/// repository, compiled in so the app can install the copy that matches it.
/// `SKILL.md` stays short because agents load it whole on every use; the
/// references beside it are read only when a task needs them.
const SKILL_FILES: &[(&str, &str)] = &[
    ("SKILL.md", include_str!("../../skills/ducklocal/SKILL.md")),
    (
        "references/cli.md",
        include_str!("../../skills/ducklocal/references/cli.md"),
    ),
    (
        "references/check.md",
        include_str!("../../skills/ducklocal/references/check.md"),
    ),
    (
        "references/dashboard.md",
        include_str!("../../skills/ducklocal/references/dashboard.md"),
    ),
    (
        "references/dashboard-collab.md",
        include_str!("../../skills/ducklocal/references/dashboard-collab.md"),
    ),
    (
        "references/metrics.md",
        include_str!("../../skills/ducklocal/references/metrics.md"),
    ),
    (
        "references/notebook.md",
        include_str!("../../skills/ducklocal/references/notebook.md"),
    ),
    (
        "references/window.md",
        include_str!("../../skills/ducklocal/references/window.md"),
    ),
];

/// Where the command stands on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandStatus {
    /// `ducklocal` resolves to this copy of the app.
    Installed(PathBuf),
    /// The install location holds something else: another copy of DuckLocal
    /// (an older download, a source build), or a file that is not ours.
    /// macOS and Linux only; Windows adds a folder to Path instead.
    #[cfg_attr(windows, allow(dead_code))]
    Elsewhere(PathBuf),
    NotInstalled,
}

/// What `install_command` did, for the confirmation the window shows.
#[derive(Clone, Debug)]
pub struct Installed {
    pub path: PathBuf,
    /// Linux only: `~/.local/bin` is not on the PATH, so a new shell will not
    /// find the command until it is added.
    pub needs_path: bool,
}

/// This executable, resolved through symlinks. Not on Windows, where
/// canonicalizing yields a `\\?\C:\…` path that has no business in `Path`.
fn executable() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("Cannot locate the DuckLocal executable")?;
    if cfg!(windows) {
        return Ok(exe);
    }
    Ok(exe.canonicalize().unwrap_or(exe))
}

// --- macOS and Linux: a symlink in a directory on the PATH -----------------

/// `/usr/local/bin` on macOS: on the default PATH of every shell, and where
/// `code`, `subl` and the rest put theirs. `~/.local/bin` on Linux: the XDG
/// place for a user's own commands, no root needed.
#[cfg(unix)]
fn link_path() -> Result<PathBuf> {
    if cfg!(target_os = "macos") {
        Ok(PathBuf::from("/usr/local/bin/ducklocal"))
    } else {
        let home = std::env::var_os("HOME").ok_or_else(|| anyhow!("HOME is not set"))?;
        Ok(PathBuf::from(home).join(".local/bin/ducklocal"))
    }
}

#[cfg(unix)]
pub fn command_status() -> CommandStatus {
    let (Ok(link), Ok(exe)) = (link_path(), executable()) else {
        return CommandStatus::NotInstalled;
    };
    if std::fs::symlink_metadata(&link).is_err() {
        return CommandStatus::NotInstalled;
    }
    if same_file(&link, &exe) {
        CommandStatus::Installed(link)
    } else {
        CommandStatus::Elsewhere(link)
    }
}

#[cfg(unix)]
pub fn install_command() -> Result<Installed> {
    let exe = executable()?;
    let text = exe.to_string_lossy();
    // Opened straight from the disk image or a quarantined download, macOS
    // runs the app from a randomized read-only copy; a link to that breaks
    // the moment the image is ejected.
    if text.contains("/AppTranslocation/") || text.starts_with("/Volumes/") {
        bail!(crate::i18n::tr("setup.error.move_to_applications"));
    }
    let link = link_path()?;
    match link_directly(&exe, &link) {
        Ok(()) => {}
        #[cfg(target_os = "macos")]
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            link_as_administrator(&exe, &link)?
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!(crate::i18n::trf(
                "setup.error.not_ours",
                &[&link.display().to_string()]
            ));
        }
        Err(e) => return Err(e).context(format!("Cannot create {}", link.display())),
    }
    let dir = link.parent().map(Path::to_path_buf).unwrap_or_default();
    let needs_path = !cfg!(target_os = "macos") && !on_path(&dir);
    Ok(Installed {
        path: link,
        needs_path,
    })
}

#[cfg(unix)]
fn link_directly(exe: &Path, link: &Path) -> std::io::Result<()> {
    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::os::unix::fs::symlink(exe, link) {
        Err(error)
            if error.kind() == std::io::ErrorKind::AlreadyExists
                && std::fs::read_link(link).is_ok()
                && same_file(link, exe) =>
        {
            Ok(())
        }
        result => result,
    }
}

/// `/usr/local/bin` belongs to root on a Mac without Homebrew there: ask for
/// the administrator password through the system's own prompt, the way other
/// editors install their commands. The paths travel as arguments, never
/// spliced into the script, so no quoting can break it.
#[cfg(target_os = "macos")]
fn link_as_administrator(exe: &Path, link: &Path) -> Result<()> {
    let dir = link.parent().unwrap_or(Path::new("/usr/local/bin"));
    let output = std::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "do shell script \"mkdir -p \" & quoted form of (item 3 of argv) & \
             \" && /usr/bin/perl -e 'symlink($ARGV[0], $ARGV[1]) or die $!' -- \" & quoted form of (item 1 of argv) & \" \" & \
             quoted form of (item 2 of argv) with prompt \"DuckLocal wants to add \
             the ducklocal command to your terminal.\" with administrator privileges",
            "-e",
            "end run",
        ])
        .arg(exe)
        .arg(link)
        .arg(dir)
        .output()
        .context("Cannot run osascript")?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // -128 is the user pressing Cancel on the password prompt.
    if stderr.contains("-128") {
        bail!(crate::i18n::tr("setup.error.cancelled"));
    }
    bail!("{}", stderr.trim())
}

#[cfg(unix)]
fn on_path(dir: &Path) -> bool {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|entry| same_file(&entry, dir)))
        .unwrap_or(false)
}

// --- Windows: the app's folder on the user's Path --------------------------

#[cfg(windows)]
pub fn command_status() -> CommandStatus {
    let Ok(exe) = executable() else {
        return CommandStatus::NotInstalled;
    };
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    match user_path() {
        Ok(Some(path))
            if path
                .split(';')
                .filter(|entry| !entry.is_empty())
                .any(|entry| same_file(Path::new(entry), &dir)) =>
        {
            CommandStatus::Installed(exe)
        }
        _ => CommandStatus::NotInstalled,
    }
}

/// The user-scope `Path`, read from the registry rather than this process's
/// environment, which does not see a change made after it started.
#[cfg(windows)]
fn user_path() -> Result<Option<String>> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    };

    let subkey: Vec<u16> = "Environment\0".encode_utf16().collect();
    let value: Vec<u16> = "Path\0".encode_utf16().collect();
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;

    let mut bytes: u32 = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        bail!("RegGetValueW failed with Windows error {status}");
    }
    if bytes == 0 {
        return Ok(Some(String::new()));
    }

    for _ in 0..3 {
        let len_u16 = (bytes as usize).div_ceil(2);
        let mut buf = vec![0u16; len_u16];
        let mut written = (buf.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                flags,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut written,
            )
        };
        if status == ERROR_MORE_DATA {
            bytes = written;
            continue;
        }
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            bail!("RegGetValueW failed with Windows error {status}");
        }
        let units = (written as usize) / 2;
        let slice = &buf[..units.min(buf.len())];
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        return Ok(Some(String::from_utf16_lossy(&slice[..end])));
    }
    bail!("RegGetValueW kept reporting ERROR_MORE_DATA")
}

#[cfg(windows)]
pub fn install_command() -> Result<Installed> {
    let exe = executable()?;
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow!("The executable has no folder"))?
        .to_string_lossy()
        .into_owned();
    // Appended to the user's Path, not the machine's: no administrator
    // needed, and new terminals see it. The folder travels in the
    // environment, never spliced into the script, so no quoting can break it.
    if dir.contains(';') {
        bail!("A directory containing ';' cannot be added to Path");
    }
    powershell(
        r#"
        $ErrorActionPreference = 'Stop'
        $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
        try {
            $path = $key.GetValue('Path', $null, 'DoNotExpandEnvironmentNames')
            $kind = if ($null -eq $path) { 'String' } else { $key.GetValueKind('Path') }
            if ($kind -notin 'String','ExpandString') { throw 'Unexpected registry type for user Path' }
            $dir = $env:DUCKLOCAL_DIR.TrimEnd('\')
            foreach ($entry in ($path -split ';')) {
                $value = if ($kind -eq 'ExpandString') { [Environment]::ExpandEnvironmentVariables($entry) } else { $entry }
                if ($value.Trim('"').TrimEnd('\') -ieq $dir) { return }
            }
            $separator = if ($path -and !$path.EndsWith(';')) { ';' } else { '' }
            $key.SetValue('Path', "$path$separator$env:DUCKLOCAL_DIR", $kind)
        } finally { $key.Close() }
    "#,
        Some(&dir),
    )?;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };
    let environment: Vec<u16> = "Environment".encode_utf16().chain(Some(0)).collect();
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            environment.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            1000,
            std::ptr::null_mut(),
        );
    }
    Ok(Installed {
        path: exe,
        needs_path: false,
    })
}

#[cfg(windows)]
fn powershell(script: &str, dir: Option<&str>) -> Result<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = std::process::Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW);
    if let Some(dir) = dir {
        command.env("DUCKLOCAL_DIR", dir);
    }
    let output = command.output().context("Cannot run PowerShell")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Whether to point the user at the dialog on this launch: once ever, and
/// only while the command is not installed. Marks the offer as made.
pub fn offer_once() -> bool {
    const SETTING: &str = "setup_offered";
    if crate::storage::history::get_setting(SETTING)
        .ok()
        .flatten()
        .is_some()
    {
        return false;
    }
    if matches!(command_status(), CommandStatus::Installed(_)) {
        return false;
    }
    crate::storage::history::set_setting(SETTING, "1").is_ok()
}

// --- AI agents -------------------------------------------------------------

/// `~/.claude/skills/ducklocal`: a user-level skill, so Claude Code finds it
/// in every project, not only the one it was copied into.
fn claude_skill_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or_else(|| anyhow!("Cannot find the home folder"))?;
    Ok(PathBuf::from(home).join(".claude/skills/ducklocal"))
}

/// Whether the skill is installed, and whether it is this version's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillStatus {
    Current(PathBuf),
    Outdated(PathBuf),
    NotInstalled,
}

pub fn claude_skill_status() -> SkillStatus {
    let Ok(dir) = claude_skill_dir() else {
        return SkillStatus::NotInstalled;
    };
    skill_status_at(dir)
}

fn skill_status_at(dir: PathBuf) -> SkillStatus {
    if !dir.join("SKILL.md").is_file() {
        return SkillStatus::NotInstalled;
    }
    let current = SKILL_FILES.iter().all(|(path, text)| {
        std::fs::read_to_string(dir.join(path)).is_ok_and(|installed| installed == *text)
    });
    if current {
        SkillStatus::Current(dir)
    } else {
        SkillStatus::Outdated(dir)
    }
}

/// Write the skill this build carries. Only its own files are written, so
/// anything else a user keeps in that folder survives an update.
pub fn install_claude_skill() -> Result<PathBuf> {
    install_skill_into(&claude_skill_dir()?)
}

fn install_skill_into(dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir.join("references"))
        .with_context(|| format!("Cannot create {}", dir.display()))?;
    for (path, text) in SKILL_FILES {
        std::fs::write(dir.join(path), text)?;
    }
    Ok(dir.to_path_buf())
}

/// A brief to paste into any other agent: what the command is, where it is,
/// and the habits that keep its answers honest. The full path goes in too,
/// so it works even before the command is on the PATH.
pub fn agent_prompt() -> String {
    let command = match command_status() {
        CommandStatus::Installed(_) => "ducklocal".to_string(),
        _ => executable()
            .map(|exe| format!("\"{}\"", exe.display()))
            .unwrap_or_else(|_| "ducklocal".to_string()),
    };
    format!(
        "DuckLocal is installed on this machine. Its command, {command}, runs DuckDB SQL \
         over local CSV, TSV, Parquet, JSON and Excel files and databases, and prints JSON.\n\
         \n\
         - Start with `{command} --help` for the options.\n\
         - See what there is to query, with columns, before writing SQL: \
         `{command} schema ./data/` (or `--database file.duckdb`).\n\
         - Profile what you will chart or summarize: `{command} schema data.csv --stats`.\n\
         - To chart, map or build a dashboard, make it in DuckLocal: write a `.dash` spec \
         (bar, line, scatter, heatmap, map, shapes, table, card…), validate it with \
         `{command} check FILE`, which also documents the blocks, then show it to me with \
         `{command} open FILE`.\n\
         - To see what I have open in the DuckLocal window: `{command} open --state`.\n\
         - Compute totals in SQL, not from sample rows; check `truncated` in the output.\n\
         - Use `--format md` for a table to show me, JSON when you parse it.\n\
         - It opens data read-only by default. Answer from the values it returns, \
         and say which query produced them.\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_skill_installs_its_files_and_keeps_others() {
        let dir = std::env::temp_dir().join(format!("ducklocal_skill_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.md"), "mine").unwrap();
        std::fs::write(dir.join("SKILL.md"), "an older skill").unwrap();

        install_skill_into(&dir).unwrap();
        for (path, text) in SKILL_FILES {
            assert_eq!(std::fs::read_to_string(dir.join(path)).unwrap(), *text);
        }
        assert!(matches!(
            skill_status_at(dir.clone()),
            SkillStatus::Current(_)
        ));
        std::fs::remove_file(dir.join("references/dashboard.md")).unwrap();
        assert!(matches!(
            skill_status_at(dir.clone()),
            SkillStatus::Outdated(_)
        ));
        assert_eq!(
            std::fs::read_to_string(dir.join("notes.md")).unwrap(),
            "mine"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_prompt_names_a_command_that_runs() {
        let prompt = agent_prompt();
        assert!(prompt.contains("--help"));
        assert!(prompt.contains("schema ./data/"));
        assert!(prompt.contains("--stats"));
        assert!(prompt.contains("open --state"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_this_executable_counts_as_installed() {
        let dir = std::env::temp_dir().join(format!("ducklocal_link_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let link = dir.join("bin/ducklocal");
        link_directly(&executable().unwrap(), &link).unwrap();
        assert!(same_file(&link, &executable().unwrap()));
        // Installing twice is idempotent; a real file in the slot is preserved.
        link_directly(&executable().unwrap(), &link).unwrap();
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, b"existing").unwrap();
        assert!(link_directly(&executable().unwrap(), &link).is_err());
        assert_eq!(std::fs::read(&link).unwrap(), b"existing");
        std::fs::remove_dir_all(&dir).ok();
    }
}
