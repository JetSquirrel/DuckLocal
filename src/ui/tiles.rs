//! Opt-in OpenStreetMap Web Mercator raster base-map tile fetcher and cache.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::*;
use image::Frame;

pub(crate) const ATTRIBUTION: &str = "© OpenStreetMap contributors";
const DEFAULT_TEMPLATE: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";
pub(crate) const TILE_SIZE: f64 = 256.;
pub(crate) const MAX_ZOOM: u8 = 19;
const MAX_IN_FLIGHT: usize = 2;
const MAX_QUEUED: usize = 64;
const MAX_READY: usize = 200;
const MAX_FAILED: usize = 256;
const FRESH_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(30);
const MAX_TILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TileKey {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

enum Entry {
    Queued,
    Loading,
    Ready { image: Arc<RenderImage>, used: u64 },
    Failed(Instant),
}

struct Config {
    enabled: bool,
    template: String,
}

impl Config {
    fn load() -> Self {
        let setting = |key| crate::history::get_setting(key).ok().flatten();
        let enabled = setting("map_tiles").is_some_and(|v| v == "on");
        let template = setting("map_tile_url")
            .filter(|url| url.contains("{z}") && url.contains("{x}") && url.contains("{y}"))
            .unwrap_or_else(|| DEFAULT_TEMPLATE.to_string());
        Self { enabled, template }
    }
}

#[derive(Default)]
enum ConfigState {
    #[default]
    Unloaded,
    Loading {
        /// User toggled before the initial async load finished.
        override_enabled: Option<bool>,
    },
    Loaded(Config),
}

impl ConfigState {
    fn is_enabled(&self) -> bool {
        match self {
            Self::Loaded(config) => config.enabled,
            Self::Loading { override_enabled } => override_enabled.unwrap_or(false),
            Self::Unloaded => false,
        }
    }

    fn template(&self) -> &str {
        match self {
            Self::Loaded(config) => &config.template,
            Self::Unloaded | Self::Loading { .. } => DEFAULT_TEMPLATE,
        }
    }
}

#[derive(Default)]
struct Tiles {
    config: ConfigState,
    entries: HashMap<TileKey, Entry>,
    queue: VecDeque<TileKey>,
    in_flight: usize,
    frame: u64,
}

impl Global for Tiles {}

static MAP_TILES_DESIRED: AtomicBool = AtomicBool::new(false);
static MAP_TILES_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn ensure_config_loaded(cx: &mut App) {
    let tiles = cx.default_global::<Tiles>();
    if !matches!(tiles.config, ConfigState::Unloaded) {
        return;
    }
    tiles.config = ConfigState::Loading {
        override_enabled: None,
    };
    let task = cx
        .background_executor()
        .spawn(async move { Config::load() });
    cx.spawn(async move |cx| {
        let loaded = task.await;
        cx.update(|cx| {
            let tiles = cx.default_global::<Tiles>();
            let mut config = loaded;
            let was_enabled = tiles.config.is_enabled();
            if let ConfigState::Loading {
                override_enabled: Some(enabled),
            } = tiles.config
            {
                config.enabled = enabled;
            }
            let now_enabled = config.enabled;
            tiles.config = ConfigState::Loaded(config);
            if now_enabled != was_enabled {
                crate::ui::set_menus(cx);
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

pub(crate) fn enabled(cx: &mut App) -> bool {
    ensure_config_loaded(cx);
    cx.default_global::<Tiles>().config.is_enabled()
}

pub(crate) fn toggle(cx: &mut App) {
    let next = !enabled(cx);
    let tiles = cx.default_global::<Tiles>();
    match &mut tiles.config {
        ConfigState::Loaded(config) => config.enabled = next,
        ConfigState::Loading { override_enabled } => *override_enabled = Some(next),
        ConfigState::Unloaded => {}
    }
    MAP_TILES_DESIRED.store(next, Ordering::SeqCst);
    cx.background_executor()
        .spawn(async move {
            let _guard = MAP_TILES_WRITE_LOCK
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let value = if MAP_TILES_DESIRED.load(Ordering::SeqCst) {
                "on"
            } else {
                "off"
            };
            if let Err(error) = crate::history::set_setting("map_tiles", value) {
                tracing::warn!("map_tiles not saved: {error:#}");
            }
        })
        .detach();
    cx.refresh_windows();
}

/// Ready tiles among `wanted`; missing tiles are queued asynchronously without blocking I/O.
pub(crate) fn visible(
    wanted: &[TileKey],
    window: &mut Window,
    cx: &mut App,
) -> Vec<(TileKey, Arc<RenderImage>)> {
    let now = Instant::now();
    ensure_config_loaded(cx);
    let tiles = cx.default_global::<Tiles>();
    tiles.frame += 1;
    let frame = tiles.frame;
    let mut ready = Vec::new();
    for &key in wanted {
        match tiles.entries.get_mut(&key) {
            Some(Entry::Ready { image, used }) => {
                *used = frame;
                ready.push((key, image.clone()));
            }
            Some(Entry::Queued | Entry::Loading) => {}
            Some(Entry::Failed(at)) if now.duration_since(*at) < RETRY_AFTER => {}
            _ => {
                tiles.entries.insert(key, Entry::Queued);
                tiles.queue.push_back(key);
            }
        }
    }
    while tiles.queue.len() > MAX_QUEUED {
        if let Some(stale) = tiles.queue.pop_front() {
            tiles.entries.remove(&stale);
        }
    }
    evict_failed(tiles, now);
    for image in evict(tiles, frame) {
        cx.drop_image(image, Some(window));
    }
    pump(cx);
    ready
}

fn evict_oldest<K: Ord>(
    entries: &mut HashMap<TileKey, Entry>,
    mut candidates: Vec<(K, TileKey)>,
    excess: usize,
) -> Vec<Entry> {
    if excess == 0 {
        return Vec::new();
    }
    candidates.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    candidates
        .into_iter()
        .take(excess)
        .filter_map(|(_, key)| entries.remove(&key))
        .collect()
}

fn evict_failed(tiles: &mut Tiles, now: Instant) {
    tiles.entries.retain(|_, entry| {
        !matches!(entry, Entry::Failed(at) if now.saturating_duration_since(*at) >= RETRY_AFTER)
    });
    let failed: Vec<_> = tiles
        .entries
        .iter()
        .filter_map(|(&key, entry)| match entry {
            Entry::Failed(at) => Some((*at, key)),
            _ => None,
        })
        .collect();
    let excess = failed.len().saturating_sub(MAX_FAILED);
    evict_oldest(&mut tiles.entries, failed, excess);
}

fn evict(tiles: &mut Tiles, frame: u64) -> Vec<Arc<RenderImage>> {
    let mut ready = Vec::new();
    let mut active = 0;
    for (&key, entry) in &tiles.entries {
        if let Entry::Ready { used, .. } = entry {
            if *used == frame {
                active += 1;
            } else {
                ready.push((*used, key));
            }
        }
    }
    let excess = (ready.len() + active).saturating_sub(MAX_READY);
    evict_oldest(&mut tiles.entries, ready, excess)
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::Ready { image, .. } => Some(image),
            _ => None,
        })
        .collect()
}

fn pump(cx: &mut App) {
    loop {
        let tiles = cx.global_mut::<Tiles>();
        if tiles.in_flight >= MAX_IN_FLIGHT {
            return;
        }
        let Some(key) = tiles.queue.pop_back() else {
            return;
        };
        tiles.entries.insert(key, Entry::Loading);
        tiles.in_flight += 1;
        let template = tiles.config.template().to_string();
        let task = cx
            .background_executor()
            .spawn(async move { load(&template, key) });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                let tiles = cx.global_mut::<Tiles>();
                tiles.in_flight -= 1;
                let frame = tiles.frame;
                match result {
                    Ok(image) => {
                        tiles
                            .entries
                            .insert(key, Entry::Ready { image, used: frame });
                    }
                    Err(error) => {
                        tracing::debug!("map tile {key:?}: {error:#}");
                        let now = Instant::now();
                        tiles.entries.insert(key, Entry::Failed(now));
                        evict_failed(tiles, now);
                    }
                }
                pump(cx);
                cx.refresh_windows();
            });
        })
        .detach();
    }
}

fn load(template: &str, key: TileKey) -> anyhow::Result<Arc<RenderImage>> {
    let path = cache_path(template, key);
    let cached = path.as_ref().and_then(|path| {
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
        let age = SystemTime::now()
            .duration_since(modified)
            .unwrap_or_default();
        Some((std::fs::read(path).ok()?, age < FRESH_FOR))
    });
    let bytes = match cached {
        Some((bytes, true)) => bytes,
        stale => match fetch(template, key) {
            Ok(bytes) => {
                if let Some(path) = &path {
                    store(path, &bytes);
                }
                bytes
            }
            Err(error) => match stale {
                Some((bytes, false)) => bytes,
                _ => return Err(error),
            },
        },
    };
    decode(&bytes)
}

fn fetch(template: &str, key: TileKey) -> anyhow::Result<Vec<u8>> {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .user_agent(concat!(
                "DuckLocal/",
                env!("CARGO_PKG_VERSION"),
                " (+https://ducklocal.app)"
            ))
            .build()
            .into()
    });
    let mut response = agent.get(&tile_url(template, key)).call()?;
    Ok(response
        .body_mut()
        .with_config()
        .limit(MAX_TILE_BYTES)
        .read_to_vec()?)
}

pub(crate) fn tile_url(template: &str, key: TileKey) -> String {
    template
        .replace("{z}", &key.z.to_string())
        .replace("{x}", &key.x.to_string())
        .replace("{y}", &key.y.to_string())
}

fn cache_path(template: &str, key: TileKey) -> Option<PathBuf> {
    let base = cache_dir_with(std::env::var_os("DUCKLOCAL_CACHE_DIR").as_deref())?;
    Some(cache_path_in(&base, template, key))
}

fn cache_dir_with(cache_override: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(dir) = cache_override.filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    directories::ProjectDirs::from("", "", "DuckLocal").map(|dirs| dirs.cache_dir().to_path_buf())
}

fn cache_path_in(base: &Path, template: &str, key: TileKey) -> PathBuf {
    base.join("tiles")
        .join(format!("{:016x}", fnv1a(template.as_bytes())))
        .join(key.z.to_string())
        .join(key.x.to_string())
        .join(key.y.to_string())
}

fn store(path: &Path, bytes: &[u8]) {
    let Some(parent) = path.parent() else { return };
    let temporary = path.with_extension(format!("part{}", std::process::id()));
    let written = std::fs::create_dir_all(parent)
        .and_then(|_| std::fs::write(&temporary, bytes))
        .and_then(|_| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn decode(bytes: &[u8]) -> anyhow::Result<Arc<RenderImage>> {
    let mut pixels = image::load_from_memory(bytes)?.into_rgba8();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([Frame::new(pixels)])))
}

pub(crate) fn zoom_for(scale: f64) -> u8 {
    let level = (scale * 360. / TILE_SIZE).log2().ceil();
    level.clamp(0., MAX_ZOOM as f64) as u8
}

pub(crate) fn covering(extent: (f64, f64, f64, f64), z: u8) -> Vec<TileKey> {
    let n = 1u32 << z;
    let per_tile = 360. / n as f64;
    let (x0, x1, y0, y1) = extent;
    let column = |x: f64| (((x + 180.) / per_tile).floor().max(0.) as u32).min(n - 1);
    let row = |y: f64| (((180. - y) / per_tile).floor().max(0.) as u32).min(n - 1);
    let (c0, c1) = (column(x0.max(-180.)), column(x1.min(180.)));
    let (r0, r1) = (row(y1.min(180.)), row(y0.max(-180.)));
    (r0..=r1)
        .flat_map(|y| (c0..=c1).map(move |x| TileKey { z, x, y }))
        .collect()
}

pub(crate) fn extent_of(key: TileKey) -> (f64, f64, f64, f64) {
    let per_tile = 360. / (1u32 << key.z) as f64;
    let x0 = key.x as f64 * per_tile - 180.;
    let y1 = 180. - key.y as f64 * per_tile;
    (x0, x0 + per_tile, y1 - per_tile, y1)
}

#[cfg(test)]
mod tests {
    use super::{
        cache_dir_with, cache_path_in, covering, evict_failed, extent_of, tile_url, zoom_for,
        Entry, TileKey, Tiles, DEFAULT_TEMPLATE, MAX_FAILED, MAX_ZOOM, RETRY_AFTER,
    };
    use std::ffi::OsStr;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    #[test]
    fn the_world_is_one_tile_at_zoom_zero() {
        assert_eq!(
            covering((-180., 180., -180., 180.), 0),
            vec![TileKey { z: 0, x: 0, y: 0 }]
        );
        assert_eq!(
            extent_of(TileKey { z: 0, x: 0, y: 0 }),
            (-180., 180., -180., 180.)
        );
    }

    #[test]
    fn tiles_count_rows_from_the_top() {
        // Amsterdam, 4.9°E 52.37°N, is tile 131/84 at zoom 8.
        let y = crate::ui::geo::project_lat(52.37);
        let keys = covering((4.9, 4.9, y, y), 8);
        assert_eq!(
            keys,
            vec![TileKey {
                z: 8,
                x: 131,
                y: 84
            }]
        );
        let (x0, x1, y0, y1) = extent_of(keys[0]);
        assert!(x0 <= 4.9 && 4.9 < x1 && y0 <= y && y < y1);
    }

    #[test]
    fn a_view_past_the_edge_of_the_world_is_clipped() {
        let keys = covering((-500., 500., -500., 500.), 1);
        assert_eq!(keys.len(), 4);
    }

    #[test]
    fn zoom_follows_the_scale_and_never_enlarges_a_tile() {
        // One tile across 360 degrees at 256 px is zoom 0 exactly.
        assert_eq!(zoom_for(256. / 360.), 0);
        // A little more detail than zoom 0 gives needs zoom 1.
        assert_eq!(zoom_for(300. / 360.), 1);
        assert_eq!(zoom_for(1e12), MAX_ZOOM);
        assert_eq!(zoom_for(1e-6), 0);
    }

    #[test]
    fn a_tile_url_fills_the_template() {
        assert_eq!(
            tile_url(
                DEFAULT_TEMPLATE,
                TileKey {
                    z: 8,
                    x: 131,
                    y: 84
                }
            ),
            "https://tile.openstreetmap.org/8/131/84.png"
        );
    }

    #[test]
    fn failed_tile_entries_expire_and_stay_capped() {
        let mut tiles = Tiles::default();
        let now = Instant::now();
        // Insert an expired entry and more fresh entries than MAX_FAILED.
        let expired_key = TileKey { z: 1, x: 0, y: 0 };
        if let Some(old) = now.checked_sub(RETRY_AFTER + Duration::from_secs(1)) {
            tiles.entries.insert(expired_key, Entry::Failed(old));
        }
        let total = MAX_FAILED + 20;
        for i in 0..total {
            let key = TileKey {
                z: 10,
                x: i as u32,
                y: 0,
            };
            // Older timestamps for smaller `i` so eviction drops the oldest first.
            let at = now
                .checked_sub(Duration::from_millis((total - i) as u64))
                .unwrap_or(now);
            tiles.entries.insert(key, Entry::Failed(at));
        }

        evict_failed(&mut tiles, now);
        assert!(!tiles.entries.contains_key(&expired_key));
        assert_eq!(tiles.entries.len(), MAX_FAILED);
        // Oldest entries (0..20) were evicted; newest (total - 1) remain.
        assert!(!tiles.entries.contains_key(&TileKey { z: 10, x: 0, y: 0 }));
        assert!(tiles.entries.contains_key(&TileKey {
            z: 10,
            x: (total - 1) as u32,
            y: 0
        }));
    }

    #[test]
    fn tile_cache_honors_cache_dir_override() {
        let base = cache_dir_with(Some(OsStr::new("/tmp/ducklocal-cache"))).unwrap();
        assert_eq!(base, PathBuf::from("/tmp/ducklocal-cache"));
        let path = cache_path_in(&base, DEFAULT_TEMPLATE, TileKey { z: 4, x: 1, y: 2 });
        assert!(path.starts_with(PathBuf::from("/tmp/ducklocal-cache").join("tiles")));
        assert!(path.ends_with(PathBuf::from("4").join("1").join("2")));
    }
}
