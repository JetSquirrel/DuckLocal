//! Self-update check, download, verification, and staged replacement from dl.ducklocal.app.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use gpui_kit::{App, Global, Subscription};
use sha2::{Digest, Sha256};

const DOWNLOAD_HOST: &str = "https://dl.ducklocal.app";
const MANIFEST_URL: &str = "https://dl.ducklocal.app/latest/latest.json";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available {
        tag: String,
        url: Option<String>,
    },
    Downloading(String),
    Ready(String),
    Failed(String),
}

#[derive(Default)]
struct Update {
    status: Status,
    at_launch: Option<bool>,
    _on_quit: Option<Subscription>,
}

impl Global for Update {}

#[derive(Clone)]
struct Staged {
    new: PathBuf,
    target: PathBuf,
}

#[derive(serde::Deserialize)]
struct Manifest {
    version: String,
    packages: std::collections::HashMap<String, Package>,
}

#[derive(serde::Deserialize, Clone)]
struct Package {
    sha256: String,
    size: u64,
}

pub fn status(cx: &App) -> Status {
    cx.try_global::<Update>()
        .map(|u| u.status.clone())
        .unwrap_or_default()
}

pub fn at_launch(cx: &mut App) -> bool {
    *cx.default_global::<Update>()
        .at_launch
        .get_or_insert_with(|| {
            crate::history::get_setting("update_check")
                .ok()
                .flatten()
                .is_some_and(|v| v == "on")
        })
}

static AT_LAUNCH_DESIRED: AtomicBool = AtomicBool::new(false);
static AT_LAUNCH_WRITE_LOCK: Mutex<()> = Mutex::new(());

pub fn toggle_at_launch(cx: &mut App) {
    let on = !at_launch(cx);
    cx.default_global::<Update>().at_launch = Some(on);
    AT_LAUNCH_DESIRED.store(on, Ordering::SeqCst);
    cx.background_executor()
        .spawn(async move {
            let _guard = AT_LAUNCH_WRITE_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let value = if AT_LAUNCH_DESIRED.load(Ordering::SeqCst) {
                "on"
            } else {
                "off"
            };
            if let Err(error) = crate::history::set_setting("update_check", value) {
                tracing::warn!("update_check not saved: {error:#}");
            }
        })
        .detach();
    if on {
        check(cx);
    }
}

pub fn on_launch(cx: &mut App) {
    if at_launch(cx) {
        check(cx);
    }
}

pub fn check(cx: &mut App) {
    if matches!(
        status(cx),
        Status::Checking | Status::Downloading(_) | Status::Ready(_)
    ) {
        return;
    }
    set(Status::Checking, cx);
    cx.spawn(async move |cx| {
        let manifest = match smol::unblock(fetch_manifest).await {
            Ok(manifest) => manifest,
            Err(error) => {
                tracing::warn!("update check failed: {error:#}");
                cx.update(|cx| set(Status::Failed(error.to_string()), cx));
                return;
            }
        };
        let tag = manifest.version.clone();
        if !is_valid_version_tag(&tag) {
            tracing::warn!("update manifest returned invalid version tag: {tag:?}");
            cx.update(|cx| {
                set(
                    Status::Failed(format!("invalid release version: {tag}")),
                    cx,
                )
            });
            return;
        }
        if !is_newer(&tag, CURRENT) {
            cx.update(|cx| set(Status::UpToDate, cx));
            return;
        }
        let package = PACKAGE.and_then(|name| Some((name, manifest.packages.get(name)?.clone())));
        let target = smol::unblock(install_target).await;
        let (Some((name, package)), Some(target)) = (package, target) else {
            let url = PACKAGE.map(|name| package_url(&tag, name));
            cx.update(|cx| set(Status::Available { tag, url }, cx));
            return;
        };
        cx.update(|cx| set(Status::Downloading(tag.clone()), cx));
        let staged = {
            let tag = tag.clone();
            smol::unblock(move || stage(&tag, name, &package, target)).await
        };
        cx.update(|cx| match staged {
            Ok(staged) => {
                *staged_release() = Some(staged);
                let on_quit = cx.on_app_quit(|_| {
                    install();
                    async {}
                });
                cx.default_global::<Update>()._on_quit = Some(on_quit);
                set(Status::Ready(tag), cx);
            }
            Err(error) => {
                tracing::warn!("update download failed: {error:#}");
                set(Status::Failed(error.to_string()), cx);
            }
        });
    })
    .detach();
}

pub fn restart(cx: &mut App) {
    if staged_release().is_some() {
        RELAUNCH.store(true, Ordering::Relaxed);
        cx.quit();
    }
}

static RELAUNCH: AtomicBool = AtomicBool::new(false);

fn staged_release() -> std::sync::MutexGuard<'static, Option<Staged>> {
    static STAGED: Mutex<Option<Staged>> = Mutex::new(None);
    STAGED.lock().unwrap_or_else(|e| e.into_inner())
}

fn set(status: Status, cx: &mut App) {
    cx.default_global::<Update>().status = status;
    cx.refresh_windows();
}

const PACKAGE: Option<&str> = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("ducklocal-macos-arm64.dmg")
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("ducklocal-linux-x86_64.tar.gz")
} else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
    Some("ducklocal-windows-x86_64.zip")
} else {
    None
};

fn package_url(tag: &str, name: &str) -> String {
    format!("{DOWNLOAD_HOST}/{tag}/{name}")
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .user_agent(concat!(
                "DuckLocal/",
                env!("CARGO_PKG_VERSION"),
                " (+https://ducklocal.app)"
            ))
            .build()
            .into()
    })
}

fn fetch_manifest() -> anyhow::Result<Manifest> {
    let body = agent()
        .get(MANIFEST_URL)
        .call()?
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()?;
    Ok(serde_json::from_str(&body)?)
}

fn install_target() -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        return None;
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let target = if cfg!(target_os = "macos") {
        exe.ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"))?
            .to_path_buf()
    } else {
        exe
    };
    let probe = target.parent()?.join(".ducklocal-update-probe");
    std::fs::File::create(&probe).ok()?;
    let _ = std::fs::remove_file(&probe);
    Some(target)
}

/// Strict semver tag whitelist (`^v?[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$`).
pub(crate) fn is_valid_version_tag(tag: &str) -> bool {
    let rest = tag.strip_prefix('v').unwrap_or(tag);
    let (core, pre) = rest
        .split_once('-')
        .map_or((rest, None), |(c, p)| (c, Some(p)));
    let mut parts = core.split('.');
    let valid_core = (0..3).all(|_| {
        parts
            .next()
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    }) && parts.next().is_none();
    valid_core
        && pre.is_none_or(|pre| {
            pre.split('.').all(|id| {
                !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        })
}

fn updates_dir() -> anyhow::Result<PathBuf> {
    updates_dir_with(std::env::var_os("DUCKLOCAL_CACHE_DIR").as_deref())
}

fn updates_dir_with(cache_override: Option<&std::ffi::OsStr>) -> anyhow::Result<PathBuf> {
    let base = match cache_override.filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => directories::ProjectDirs::from("", "", "DuckLocal")
            .ok_or_else(|| anyhow::anyhow!("no cache directory"))?
            .cache_dir()
            .to_path_buf(),
    };
    Ok(base.join("updates"))
}

fn stage(tag: &str, name: &str, package: &Package, target: PathBuf) -> anyhow::Result<Staged> {
    anyhow::ensure!(
        is_valid_version_tag(tag),
        "invalid release version tag: {tag:?}"
    );
    let dir = updates_dir()?.join(tag);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(name);
    download(&package_url(tag, name), package, &file)?;
    let new = unpack(&file, &dir)?;
    verify(&new, &target)?;
    Ok(Staged { new, target })
}

fn download(url: &str, package: &Package, path: &Path) -> anyhow::Result<()> {
    let mut response = agent().get(url).call()?;
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(package.size + 1)
        .reader();
    let mut out = std::fs::File::create(path)?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        out.write_all(&buffer[..read])?;
        size += read as u64;
    }
    out.sync_all()?;
    anyhow::ensure!(
        size == package.size,
        "the download is {size} bytes, not {}",
        package.size
    );
    let digest = format!("{:x}", hasher.finalize());
    anyhow::ensure!(
        digest.eq_ignore_ascii_case(&package.sha256),
        "the download does not match its checksum"
    );
    Ok(())
}

fn unpack(file: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    if cfg!(target_os = "macos") {
        let mount = dir.join("mount");
        std::fs::create_dir_all(&mount)?;
        run(std::process::Command::new("hdiutil")
            .args([
                "attach",
                "-nobrowse",
                "-readonly",
                "-noautoopen",
                "-mountpoint",
            ])
            .arg(&mount)
            .arg(file))?;
        let app = dir.join("DuckLocal.app");
        let copied = run(std::process::Command::new("ditto")
            .arg(mount.join("DuckLocal.app"))
            .arg(&app));
        let _ = run(std::process::Command::new("hdiutil")
            .args(["detach", "-force"])
            .arg(&mount));
        copied?;
        Ok(app)
    } else {
        let out = dir.join("unpacked");
        std::fs::create_dir_all(&out)?;
        run(std::process::Command::new("tar")
            .arg("-xf")
            .arg(file)
            .arg("-C")
            .arg(&out))?;
        let (folder, exe) = if cfg!(windows) {
            ("ducklocal-windows-x86_64", "ducklocal.exe")
        } else {
            ("ducklocal-linux-x86_64", "ducklocal")
        };
        let exe = out.join(folder).join(exe);
        anyhow::ensure!(exe.is_file(), "the package holds no {}", exe.display());
        Ok(exe)
    }
}

fn verify(new: &Path, target: &Path) -> anyhow::Result<()> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    run(std::process::Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(new))?;
    let team = |app: &Path| -> anyhow::Result<String> {
        let output = std::process::Command::new("codesign")
            .args(["-dv", "--verbose=2"])
            .arg(app)
            .output()?;
        team_identifier(&String::from_utf8_lossy(&output.stderr))
            .ok_or_else(|| anyhow::anyhow!("{} has no signing team", app.display()))
    };
    let (new_team, current_team) = (team(new)?, team(target)?);
    anyhow::ensure!(
        new_team == current_team,
        "the new app is signed by {new_team}, not {current_team}"
    );
    Ok(())
}

fn team_identifier(description: &str) -> Option<String> {
    description
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))
        .map(str::trim)
        .filter(|team| !team.is_empty() && *team != "not set")
        .map(str::to_string)
}

fn run(command: &mut std::process::Command) -> anyhow::Result<()> {
    let output = command.output()?;
    anyhow::ensure!(
        output.status.success(),
        "{:?} failed: {}",
        command.get_program(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn install() {
    let Some(staged) = staged_release().take() else {
        return;
    };
    if let Err(error) = install_staged(&staged, RELAUNCH.load(Ordering::Relaxed)) {
        tracing::warn!("installing the update failed: {error:#}");
    }
}

#[cfg(target_os = "macos")]
fn install_staged(staged: &Staged, relaunch: bool) -> anyhow::Result<()> {
    const SCRIPT: &str = r#"
pid=$1; new=$2; app=$3; relaunch=$4
while kill -0 "$pid" 2>/dev/null; do sleep 0.2; done
old="$app.old-$$"
if mv "$app" "$old"; then
  if mv "$new" "$app"; then rm -rf "$old"; else mv "$old" "$app"; fi
fi
if [ "$relaunch" = 1 ]; then open "$app"; fi
"#;
    std::process::Command::new("/bin/sh")
        .args(["-c", SCRIPT, "ducklocal-update"])
        .arg(std::process::id().to_string())
        .arg(&staged.new)
        .arg(&staged.target)
        .arg(if relaunch { "1" } else { "0" })
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn install_staged(staged: &Staged, relaunch: bool) -> anyhow::Result<()> {
    let target = &staged.target;
    let incoming = target.with_extension("update");
    std::fs::copy(&staged.new, &incoming)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&incoming, std::fs::Permissions::from_mode(0o755))?;
    }
    if cfg!(windows) {
        replace_executable_with_rollback(&incoming, target, &old_executable(target))?;
    } else {
        std::fs::rename(&incoming, target)?;
    }
    if relaunch {
        std::process::Command::new(target).spawn()?;
    }
    Ok(())
}

#[cfg(any(not(target_os = "macos"), test))]
fn replace_executable_with_rollback(
    incoming: &Path,
    target: &Path,
    old: &Path,
) -> anyhow::Result<()> {
    let _ = std::fs::remove_file(old);
    std::fs::rename(target, old)?;
    if let Err(error) = std::fs::rename(incoming, target) {
        if let Err(rollback_error) = std::fs::rename(old, target) {
            tracing::warn!(
                "restoring {} from {} failed: {rollback_error:#}",
                target.display(),
                old.display()
            );
        }
        return Err(error.into());
    }
    Ok(())
}

fn old_executable(target: &Path) -> PathBuf {
    target.with_extension("old")
}

pub fn clean_up() {
    if let Ok(dir) = updates_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
    if cfg!(windows) {
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::fs::remove_file(old_executable(&exe));
        }
    }
}

pub fn is_newer(tag: &str, current: &str) -> bool {
    fn parts(version: &str) -> Vec<u64> {
        let v = version.trim().trim_start_matches(['v', 'V']);
        let v = v.split(['-', '+']).next().unwrap_or(v);
        v.split('.')
            .map(|p| {
                let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().unwrap_or(0)
            })
            .collect()
    }
    let (mut tag, mut current) = (parts(tag), parts(current));
    let len = tag.len().max(current.len());
    tag.resize(len, 0);
    current.resize(len, 0);
    tag > current
}

#[cfg(test)]
mod tests {
    use super::{
        is_newer, is_valid_version_tag, package_url, replace_executable_with_rollback, stage,
        team_identifier, updates_dir_with, Manifest, Package,
    };
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn versions_compare_by_number_not_by_text() {
        assert!(is_newer("v0.3.0", "0.2.0"));
        assert!(is_newer("v0.10.0", "0.9.9"));
        assert!(is_newer("1.0", "0.99.1"));
        assert!(!is_newer("v0.2.0", "0.2.0"));
        assert!(!is_newer("0.2", "0.2.0"));
        assert!(!is_newer("v0.1.9", "0.2.0"));
        assert!(!is_newer("v0.2.0-beta.1", "0.2.0"));
    }

    #[test]
    fn valid_semver_tags_pass_and_traversal_tags_are_rejected() {
        for valid in [
            "v0.3.0",
            "0.3.0",
            "v1.12.34",
            "v0.2.0-beta.1",
            "1.0.0-rc-2.alpha",
        ] {
            assert!(is_valid_version_tag(valid), "expected valid: {valid}");
        }
        for invalid in [
            "",
            "v999/../../../../../target",
            "v999\\..\\..\\target",
            "../v0.3.0",
            "/v0.3.0",
            "C:\\Windows\\System32",
            "v0.3",
            "v0.3.0.1",
            "v0.3.0-",
            "v0.3.0-..",
            "v0.3.0-a..b",
            "v0.3.0-.beta",
            "v0.3.0-beta.",
            "v0.3.0 ",
            "V0.3.0",
            "v0.3.0\0",
        ] {
            assert!(
                !is_valid_version_tag(invalid),
                "expected invalid: {invalid}"
            );
        }
    }

    #[test]
    fn stage_refuses_traversal_tag_before_touching_filesystem() {
        let dir =
            std::env::temp_dir().join(format!("ducklocal_update_traversal_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pkg = Package {
            sha256: "00".into(),
            size: 0,
        };
        let err = stage(
            "v999/../../../../../nonexistent_target",
            "ducklocal.zip",
            &pkg,
            dir.join("ducklocal.exe"),
        );
        assert!(err.is_err());
        assert!(dir.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_executable_swap_rolls_back_when_incoming_rename_fails() {
        let dir =
            std::env::temp_dir().join(format!("ducklocal_update_rollback_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("ducklocal.exe");
        let old = dir.join("ducklocal.old");
        let missing_incoming = dir.join("ducklocal.update");
        std::fs::write(&target, b"original-binary").unwrap();

        let err = replace_executable_with_rollback(&missing_incoming, &target, &old);
        assert!(err.is_err());
        assert!(target.exists(), "original executable must be restored");
        assert_eq!(std::fs::read(&target).unwrap(), b"original-binary");
        assert!(!old.exists(), "rollback moves .old back to target");

        // Happy path: incoming exists and replaces target while keeping old.
        std::fs::write(&missing_incoming, b"new-binary").unwrap();
        replace_executable_with_rollback(&missing_incoming, &target, &old).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new-binary");
        assert_eq!(std::fs::read(&old).unwrap(), b"original-binary");
        assert!(!missing_incoming.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn updates_dir_honors_cache_dir_override() {
        let dir = updates_dir_with(Some(OsStr::new("/custom/cache"))).unwrap();
        assert_eq!(dir, PathBuf::from("/custom/cache").join("updates"));
        // Empty override falls back to ProjectDirs.
        let fallback = updates_dir_with(Some(OsStr::new(""))).unwrap();
        assert!(fallback.ends_with("updates"));
        assert_ne!(fallback, PathBuf::from("updates"));
    }

    #[test]
    fn the_manifest_reads_as_the_mirror_script_writes_it() {
        let manifest: Manifest = serde_json::from_str(
            r#"{"version":"v0.3.0","packages":{
                "ducklocal-macos-arm64.dmg":{"sha256":"ab12","size":42}}}"#,
        )
        .unwrap();
        assert_eq!(manifest.version, "v0.3.0");
        let package = &manifest.packages["ducklocal-macos-arm64.dmg"];
        assert_eq!((package.sha256.as_str(), package.size), ("ab12", 42));
    }

    #[test]
    fn packages_download_from_their_release_not_latest() {
        assert_eq!(
            package_url("v0.3.0", "ducklocal-macos-arm64.dmg"),
            "https://dl.ducklocal.app/v0.3.0/ducklocal-macos-arm64.dmg"
        );
    }

    #[test]
    fn only_a_real_team_signs() {
        let signed = "Identifier=app.ducklocal\nTeamIdentifier=ABCDE12345\nSealed Resources";
        assert_eq!(team_identifier(signed).as_deref(), Some("ABCDE12345"));
        assert_eq!(team_identifier("TeamIdentifier=not set\n"), None);
        assert_eq!(team_identifier("Signature=adhoc\n"), None);
    }
}
