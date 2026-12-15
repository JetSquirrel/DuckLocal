//! GPUI state and actions bridge for DuckLocal updates.
//!
//! All non-UI update mechanics (manifest fetch, download, SHA-256 and platform
//! signature/PE verification, unpacking, swapping, elevated apply, and cleanup)
//! live in `crate::workspace::update`. This module holds the GPUI `Global`
//! state, coordinates background tasks and quit/restart hooks, and triggers
//! window refreshes and notifications.

#[cfg(windows)]
use std::path::PathBuf;
#[cfg(not(windows))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use gpui_kit::{App, Global, Subscription};

#[cfg(windows)]
pub(crate) use crate::workspace::update::run_elevated_apply;
pub use crate::workspace::update::{clean_up, is_newer, CURRENT};

#[cfg(not(windows))]
use crate::workspace::update::install_staged;
#[cfg(windows)]
use crate::workspace::update::{
    apply_windows_staged, spawn_windows_relaunch, swap_windows_exe, InstallMode,
    WindowsApplyOutcome,
};
use crate::workspace::update::{
    close_databases_for_restart, fetch_manifest, install_target, package_url, stage, Staged,
    PACKAGE,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    /// Not checked since launch.
    #[default]
    Idle,
    Checking,
    UpToDate,
    /// A newer release this copy cannot install itself: the status bar
    /// links to its package. `url` is `None` on a platform with no package.
    Available {
        tag: String,
        url: Option<String>,
    },
    /// A newer release being downloaded and unpacked.
    Downloading {
        tag: String,
        downloaded: u64,
        total: Option<u64>,
    },
    /// A newer release unpacked and waiting for DuckLocal to quit.
    Ready(String),
    /// Putting the downloaded release in place before restarting.
    Installing(String),
    Failed(String),
}

#[derive(Default)]
struct Update {
    status: Status,
    /// `None` until read from the history store.
    at_launch: Option<bool>,
    /// Installs or relaunches the downloaded release when DuckLocal quits.
    _on_quit: Option<Subscription>,
}

impl Global for Update {}

pub fn status(cx: &App) -> Status {
    cx.try_global::<Update>()
        .map(|update| update.status.clone())
        .unwrap_or_default()
}

/// Whether the check runs at launch: only once someone has turned it on.
pub fn at_launch(cx: &mut App) -> bool {
    *cx.default_global::<Update>()
        .at_launch
        .get_or_insert_with(|| {
            crate::storage::history::get_setting("update_check")
                .ok()
                .flatten()
                .is_some_and(|value| value == "on")
        })
}

/// Turn the launch check on or off and remember the choice. Turning it on
/// checks now, rather than at the next launch.
pub fn toggle_at_launch(cx: &mut App) {
    let on = !at_launch(cx);
    cx.default_global::<Update>().at_launch = Some(on);
    if let Err(error) =
        crate::storage::history::set_setting("update_check", if on { "on" } else { "off" })
    {
        tracing::warn!("update_check not saved: {error:#}");
    }
    if on {
        check(cx);
    }
}

/// The launch half: check if the setting says to.
pub fn on_launch(cx: &mut App) {
    if at_launch(cx) {
        check(cx);
    }
}

/// Ask dl.ducklocal.app for the latest release, off the UI thread, and
/// download a newer one; every window redraws as it goes. A check or
/// download in flight is not started twice, and a downloaded release is not
/// fetched again.
pub fn check(cx: &mut App) {
    if matches!(
        status(cx),
        Status::Checking | Status::Downloading { .. } | Status::Ready(_) | Status::Installing(_)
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
        if !is_newer(&tag, CURRENT) {
            cx.update(|cx| set(Status::UpToDate, cx));
            return;
        }
        let package = PACKAGE.and_then(|name| Some((name, manifest.packages.get(name)?.clone())));
        let (Some((name, package)), Some(target)) = (package, install_target()) else {
            let url = PACKAGE.map(|name| package_url(&tag, name));
            cx.update(|cx| set(Status::Available { tag, url }, cx));
            return;
        };
        let total = Some(package.size);
        cx.update(|cx| {
            set(
                Status::Downloading {
                    tag: tag.clone(),
                    downloaded: 0,
                    total,
                },
                cx,
            );
        });
        let (progress_tx, progress_rx) = smol::channel::unbounded::<u64>();
        let stage_task = {
            let tag = tag.clone();
            smol::unblock(move || {
                let result = stage(&tag, name, &package, target, |downloaded| {
                    let _ = progress_tx.try_send(downloaded);
                });
                drop(progress_tx);
                result
            })
        };
        while let Ok(downloaded) = progress_rx.recv().await {
            cx.update(|cx| {
                set(
                    Status::Downloading {
                        tag: tag.clone(),
                        downloaded,
                        total,
                    },
                    cx,
                );
            });
        }
        let staged = stage_task.await;
        cx.update(|cx| match staged {
            Ok(staged) => {
                *staged_release() = Some(staged);
                ensure_on_quit(cx);
                set(Status::Ready(tag.clone()), cx);
                crate::workspace::ui::notify_update_ready(tag, cx);
            }
            Err(error) => {
                tracing::warn!("update download failed: {error:#}");
                set(Status::Failed(error.to_string()), cx);
            }
        });
    })
    .detach();
}

/// Quit, put the downloaded release in place, and open it.
///
/// Guards unsaved in-memory tables and views via `save_database::restart_for_update`
/// before proceeding to [`execute_restart`].
pub fn restart(cx: &mut App) {
    if matches!(status(cx), Status::Installing(_)) {
        return;
    }
    if staged_release().is_some() {
        crate::workspace::ui::save_database::restart_for_update(cx);
    }
}

/// Complete a restart once unsaved work has been saved, discarded, or absent.
#[cfg(windows)]
pub(crate) fn execute_restart(cx: &mut App) {
    if matches!(status(cx), Status::Installing(_)) {
        return;
    }
    let Some(staged) = staged_release().take() else {
        return;
    };
    ensure_on_quit(cx);
    let tag = staged.tag.clone();
    set(Status::Installing(tag.clone()), cx);

    cx.spawn(async move |cx| {
        let staged_for_swap = staged.clone();
        let outcome = smol::unblock(move || apply_windows_staged(&staged_for_swap)).await;
        cx.update(|cx| match outcome {
            Ok(WindowsApplyOutcome::Applied) => {
                *relaunch_target() = Some(staged.target.path.clone());
                // `STAGED` is already cleared, so `on_app_quit` will only close
                // databases and relaunch the swapped binary.
                cx.quit();
            }
            Ok(WindowsApplyOutcome::Cancelled) => {
                *staged_release() = Some(staged);
                set(Status::Ready(tag), cx);
            }
            Err(error) => {
                tracing::warn!("installing the update failed: {error:#}");
                let message = error.to_string();
                *staged_release() = Some(staged);
                set(Status::Failed(message.clone()), cx);
                crate::workspace::ui::notify_update_failed(message, cx);
            }
        });
    })
    .detach();
}

/// Complete a restart once unsaved work has been saved, discarded, or absent.
#[cfg(not(windows))]
pub(crate) fn execute_restart(cx: &mut App) {
    if matches!(status(cx), Status::Installing(_)) {
        return;
    }
    if let Some(tag) = staged_release().as_ref().map(|staged| staged.tag.clone()) {
        ensure_on_quit(cx);
        set(Status::Installing(tag), cx);
        // The quit hook installs it; only this way does it reopen.
        RELAUNCH.store(true, Ordering::Relaxed);
        cx.quit();
    }
}

fn ensure_on_quit(cx: &mut App) {
    if cx.default_global::<Update>()._on_quit.is_none() {
        let on_quit = cx.on_app_quit(|_| {
            install();
            async {}
        });
        cx.default_global::<Update>()._on_quit = Some(on_quit);
    }
}

#[cfg(not(windows))]
static RELAUNCH: AtomicBool = AtomicBool::new(false);

/// The downloaded release, once unpacked; the quit hook or restart flow takes it.
fn staged_release() -> std::sync::MutexGuard<'static, Option<Staged>> {
    static STAGED: Mutex<Option<Staged>> = Mutex::new(None);
    STAGED.lock().unwrap_or_else(|error| error.into_inner())
}

/// On Windows, the already-swapped executable path to relaunch from `on_app_quit`.
#[cfg(windows)]
fn relaunch_target() -> std::sync::MutexGuard<'static, Option<PathBuf>> {
    static TARGET: Mutex<Option<PathBuf>> = Mutex::new(None);
    TARGET.lock().unwrap_or_else(|error| error.into_inner())
}

fn set(status: Status, cx: &mut App) {
    cx.default_global::<Update>().status = status;
    cx.refresh_windows();
}

/// Put the staged release in place, or relaunch the swapped binary on Windows.
/// Runs as DuckLocal quits.
#[cfg(windows)]
fn install() {
    if let Some(target) = relaunch_target().take() {
        close_databases_for_restart();
        if let Err(error) = spawn_windows_relaunch(&target) {
            tracing::warn!("relaunching the updated app failed: {error:#}");
        }
        return;
    }
    let Some(staged) = staged_release().take() else {
        return;
    };
    // Never trigger an unexpected UAC prompt during a normal quit.
    if staged.target.mode != InstallMode::Direct {
        return;
    }
    if let Err(error) = swap_windows_exe(&staged.new, &staged.target.path, std::process::id()) {
        tracing::warn!("installing the update on quit failed: {error:#}");
    }
}

#[cfg(not(windows))]
fn install() {
    let Some(staged) = staged_release().take() else {
        return;
    };
    let relaunch = RELAUNCH.load(Ordering::Relaxed);
    if relaunch {
        close_databases_for_restart();
    }
    if let Err(error) = install_staged(&staged, relaunch) {
        tracing::warn!("installing the update failed: {error:#}");
    }
}

#[cfg(test)]
mod tests {
    /// The promise on the network page: nothing asks for an update at launch
    /// until someone turns it on.
    #[gpui_kit::test]
    fn no_check_at_launch_until_turned_on(cx: &mut gpui_kit::TestAppContext) {
        let _guard = crate::compute::db::connection_guard();
        crate::storage::history::with_test_history(|| {
            assert!(!cx.update(super::at_launch));
            cx.update(super::on_launch);
            assert_eq!(cx.update(|cx| super::status(cx)), super::Status::Idle);
        });
    }
}
