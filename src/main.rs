// A GUI executable must not allocate a console when opened from Explorer.
#![cfg_attr(windows, windows_subsystem = "windows")]

// Four layers, each using only those below it and the shared modules here
// (`tests/layers.rs` checks): workspace → context → compute → storage.
mod compute;
mod context;
mod storage;
mod workspace;

// Shared by every layer.
mod args;
mod assets;
#[cfg(test)]
mod duckdb_contract;
mod i18n;
#[cfg(test)]
mod perf_probe;
mod sql;
#[cfg(test)]
mod test_support;
mod text;
#[cfg(windows)]
mod windows;

use workspace::{cli, crash, remote, ui};

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::*;

use crate::workspace::app::DuckLocalApp;

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    #[cfg(windows)]
    {
        if args.first().is_some_and(|arg| arg == "__apply-update") {
            let code = ui::update::run_elevated_apply(&args[1..]);
            std::process::exit(code);
        }
        windows::wait_for_update_parent();
    }
    #[cfg(feature = "scroll-bench")]
    if args.first().is_some_and(|arg| arg == "__scroll-bench") {
        #[cfg(windows)]
        windows::attach_cli_console();
        ui::scroll_bench::run();
        return;
    }
    // The guard prints the hotpath report when it drops, so it must drop
    // before `process::exit`, which skips destructors.
    let code = {
        let _hotpath = hotpath::HotpathGuardBuilder::new("ducklocal::cli").build();
        cli::dispatch(&args)
    };
    if let Some(code) = code {
        std::process::exit(code);
    }

    // The window logs to a file too, and leaves a report when it panics.
    crash::init();
    ui::update::clean_up();

    // Resolve the UI language before the first frame: read the app settings
    // here and use the `language` among them; without one, fall back to the
    // system locale. Nothing is persisted until the user explicitly switches
    // language. The history store opens first, since the settings of an older
    // version come from it; app.rs calls both again, harmlessly.
    storage::history::init().ok();
    if let Err(error) = storage::settings::init() {
        tracing::warn!("App settings not read: {error:#}");
    }
    i18n::set_current(storage::settings::initial_language());
    ui::scale::load();

    // Paths named on the command line: data files, folders, patterns, or a
    // database to open instead of the in-memory connection. `-psn_…` is what
    // macOS appends when the app is launched from Finder or the Dock. Lossy,
    // like a drop on the window: `std::env::args` panics on a name that is
    // not UTF-8, and a path that cannot be found is an error the UI reports.
    let paths: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .filter(|arg| !arg.starts_with("-psn_"))
        .collect();

    let application = gpui_kit::application().with_assets(assets::AppAssets);
    // Finder's "Open With" arrives here as file:// URLs — on launch and on
    // every later open — and the callback gets no App context, so the paths
    // are queued for the root view to drain (app.rs).
    application.on_open_urls(|urls| {
        for url in urls {
            crate::workspace::app::queue_finder_open(&url);
        }
    });
    application.run(move |cx| {
        gpui_kit::init(cx);
        ui::init(cx);
        ui::theme::install(ThemeMode::Light, cx);
        // The interface size is the rem base; it must be re-applied after
        // every Theme::change, which resets the theme to stock defaults.
        ui::scale::apply(cx);
        // `ducklocal open` reaches this window from here on.
        remote::serve();

        let window_bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(window_bounds)),
            window_min_size: Some(size(px(960.), px(600.))),
            // Wayland app_id and X11 WM_CLASS: how a Linux desktop matches the
            // window to its launcher and icon. The macOS bundle identifier.
            app_id: Some("com.ducklocal.app".into()),
            ..TitleBar::window_options()
        };
        // The helper wraps the view in the Root that hosts overlays and
        // window chrome. The window opens on a later turn of the loop; an app
        // with no window is no app, so failing to open one still panics.
        let opening = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| DuckLocalApp::new(paths, window, cx))
        });
        cx.spawn(async move |_| {
            opening.await.expect("Failed to open window");
        })
        .detach();
    });
}
