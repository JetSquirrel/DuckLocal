//! UI string internationalization (zh / en), hand-rolled with no extra
//! dependencies.
//!
//! Every user-visible string lives in the `STRINGS` table below as
//! `(key, zh, en)`. Keys describe stable intent (`dialog.export.title`),
//! never a source-language sentence; each locale gets a full-sentence
//! template with sequential `{}` placeholders for dynamic values.
//!
//! Usage in views: `i18n::tr("sidebar.tab.schema")` for plain strings,
//! `i18n::trf("status_bar.last_query", &[&elapsed, &rows, &cols])` for
//! templates (extra `{}` placeholders are left untouched).
//!
//! Language switching (for the title_bar language-toggle UI):
//! call [`set_current`], then `cx.refresh_windows()` so every view re-renders
//! in the new language without per-view subscriptions, and run
//! `storage::settings::save_current_language()` in the background to persist
//! the choice (a blocking write to the settings file).
//! This module keeps no store of its own: it is shared, below every layer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Language {
    Zh = 0,
    En = 1,
}

impl Language {
    pub fn code(&self) -> &'static str {
        match self {
            Language::Zh => "zh",
            Language::En => "en",
        }
    }

    /// Unknown codes fall back to Chinese, the app's original language.
    pub fn from_code(code: &str) -> Language {
        match code {
            "en" => Language::En,
            _ => Language::Zh,
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(Language::Zh as u8);

/// What joins the parts of a list in running text: `, ` in English, the
/// full-width `，` in Chinese. The interface writes lists as text, never
/// with a middle dot.
pub fn sep() -> &'static str {
    match current() {
        Language::Zh => "，",
        Language::En => ", ",
    }
}

/// `a` and `b` as one line. In English a part that is its own sentence
/// ("Click to filter …") follows a full stop, not a comma.
pub fn join(a: &str, b: &str) -> String {
    join_in(current(), a, b)
}

fn join_in(language: Language, a: &str, b: &str) -> String {
    let a = a.trim_end_matches(['.', ',', '，', '。']);
    let between = match language {
        Language::En if b.starts_with(char::is_uppercase) => ". ",
        Language::En => ", ",
        Language::Zh => "，",
    };
    format!("{a}{between}{b}")
}

/// `parts` as one line, joined as [`join`] joins two; `None` when empty.
pub fn join_all<S: AsRef<str>>(parts: &[S]) -> Option<String> {
    let mut parts = parts.iter().map(AsRef::as_ref);
    let first = parts.next()?.to_string();
    Some(parts.fold(first, |line, part| join(&line, part)))
}

pub fn current() -> Language {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Language::En,
        _ => Language::Zh,
    }
}

pub fn set_current(lang: Language) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

/// Best-effort system locale detection: LC_ALL / LANG containing "zh"
/// (`zh_CN.UTF-8`, `zh-Hans`, …) means Chinese, anything else English.
/// On Windows, when neither variable is set, falls back to the user's UI
/// language via `GetUserDefaultUILanguage`.
pub fn detect_system_language() -> Language {
    if let Some(locale) = std::env::var("LC_ALL")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var("LANG").ok().filter(|value| !value.is_empty()))
    {
        return if locale.to_lowercase().contains("zh") {
            Language::Zh
        } else {
            Language::En
        };
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
        }
        // Primary language identifier (low 10 bits); 0x04 is LANG_CHINESE.
        let lang_id = unsafe { GetUserDefaultUILanguage() };
        if (lang_id & 0x3ff) == 0x04 {
            return Language::Zh;
        }
    }
    Language::En
}

static TABLE: LazyLock<HashMap<&'static str, (&'static str, &'static str)>> = LazyLock::new(|| {
    STRINGS
        .iter()
        .map(|&(key, zh, en)| (key, (zh, en)))
        .collect()
});

/// Translate `key` in the current language, falling back to the key itself.
/// Never panics on a missing key.
pub fn tr(key: &'static str) -> &'static str {
    translate(current(), key)
}

fn translate(lang: Language, key: &'static str) -> &'static str {
    TABLE
        .get(key)
        .map(|&(zh, en)| match lang {
            Language::Zh => zh,
            Language::En => en,
        })
        .unwrap_or(key)
}

/// Translate `key` and substitute sequential `{}` placeholders with `args`
/// in order. Leftover `{}` placeholders stay as-is; extra args are ignored.
pub fn trf(key: &'static str, args: &[&str]) -> String {
    format_template(tr(key), args)
}

/// [`trf`] in a given language rather than the UI's: the CLI speaks English
/// whatever the window does.
pub fn trf_in(lang: Language, key: &'static str, args: &[&str]) -> String {
    format_template(translate(lang, key), args)
}

fn format_template(template: &str, args: &[&str]) -> String {
    let extra: usize = args.iter().map(|arg| arg.len()).sum();
    let mut out = String::with_capacity(template.len() + extra);
    let mut rest = template;
    for arg in args {
        match rest.split_once("{}") {
            Some((before, after)) => {
                out.push_str(before);
                out.push_str(arg);
                rest = after;
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

/// `(key, zh, en)` for every user-visible string, grouped by source file.
static STRINGS: &[(&str, &str, &str)] = &[
    // ── Common ──────────────────────────────────────────────────────────
    ("common.cancel", "取消", "Cancel"),

    // ── src/workspace/ui/sidebar.rs ───────────────────────────────────────────────
    ("sidebar.tab.schema", "表结构", "Schema"),
    ("sidebar.tab.metrics", "指标", "Metrics"),
    ("sidebar.tab.history", "查询历史", "History"),
    ("sidebar.tab.extensions", "扩展", "Extensions"),
    ("sidebar.extensions.refresh", "刷新扩展列表", "Refresh extensions"),
    ("sidebar.extensions.loading", "正在读取扩展…", "Reading extensions…"),
    ("sidebar.extensions.status.loaded", "已加载", "Loaded"),
    ("sidebar.extensions.status.installed", "已安装", "Installed"),
    ("sidebar.extensions.status.available", "未安装", "Not installed"),
    ("sidebar.extensions.origin.builtin", "内置", "built in"),
    ("sidebar.extensions.install", "安装", "Install"),
    (
        "sidebar.extensions.install.tooltip",
        "从 DuckDB 的扩展服务器下载",
        "Downloads it from DuckDB's extension server",
    ),
    (
        "sidebar.extensions.install.large_tooltip",
        "从 DuckDB 的扩展服务器下载，约 700 MB，可能需要几分钟。首次加载时还会从社区仓库下载与显卡驱动匹配的 CUDA 后端",
        "Downloads it from DuckDB's extension server: about 700 MB, which can take minutes. The first Load also downloads the CUDA backend for your driver from the community repository",
    ),
    (
        "notify.network.tiles_on",
        "在线底图已开启：地图会向 {} 请求所查看区域的地图瓦片，不会发送你的数据。",
        "Online base map on: maps now ask {} for the tiles of the area you view. Your rows are not sent.",
    ),
    (
        "notify.network.update_check_on",
        "每次启动时会向 dl.ducklocal.app 查询新版本，并下载较新的版本。",
        "DuckLocal will now ask dl.ducklocal.app for a new version at each launch, and download any it finds.",
    ),
    (
        "sidebar.extensions.install.community_tooltip",
        "从 DuckDB 社区扩展仓库下载。社区扩展由第三方编写，DuckDB 只签名、不审查代码",
        "Downloads it from DuckDB's community repository. Community extensions are third-party code that DuckDB signs but does not review",
    ),
    ("sidebar.extensions.community", "社区", "Community"),
    (
        "sidebar.extensions.community_placeholder",
        "按名字安装社区扩展",
        "Community extension name",
    ),
    (
        "sidebar.extensions.bad_name",
        "{} 不是扩展名：只能用小写字母、数字和下划线",
        "{} is not an extension name: use lowercase letters, digits and _",
    ),
    ("sidebar.extensions.load", "加载", "Load"),
    ("sidebar.extensions.update", "更新", "Update"),
    ("sidebar.extensions.installed_notice", "已安装 {}", "Installed {}"),
    ("sidebar.extensions.loaded_notice", "已加载 {}", "Loaded {}"),
    ("sidebar.extensions.updated_notice", "已更新 {}", "Updated {}"),
    ("sidebar.extensions.failed", "{} 操作失败：{}", "{} failed: {}"),
    ("sidebar.extensions.load_automatically", "自动加载", "Load automatically"),
    (
        "sidebar.extensions.load_automatically.tooltip",
        "每次打开数据库时都加载这个扩展。加载过一次的扩展会自动勾选。",
        "Load this extension each time DuckLocal opens a database. Loading it once ticks this for you.",
    ),
    (
        "sidebar.extensions.unsigned",
        "允许未签名扩展",
        "Allow unsigned extensions",
    ),
    (
        "sidebar.extensions.unsigned.tooltip",
        "允许加载 DuckDB 没有签名的扩展，例如自己编译的扩展。打开前会先询问。",
        "Load extensions DuckDB has not signed, such as ones you built yourself. Asks before turning on.",
    ),
    (
        "sidebar.extensions.unsigned.off_failed",
        "未能关闭“允许未签名扩展”：{}",
        "Could not turn off unsigned extensions: {}",
    ),
    (
        "dialog.unsigned_extensions.title",
        "允许未签名扩展？",
        "Allow unsigned extensions?",
    ),
    (
        "dialog.unsigned_extensions.risk",
        "未签名扩展没有经过 DuckDB 验证，无法确认它的来源，也无法确认它是否被改动过。扩展以你的权限运行，可以读取、修改和发送你能访问的任何文件。请只加载你自己编译的或信任的扩展。",
        "DuckDB cannot tell where an unsigned extension came from or whether it was changed. An extension runs with your permissions: it can read, change and send any file you can. Load only ones you built or trust.",
    ),
    (
        "dialog.unsigned_extensions.reopens",
        "当前数据库会重新打开，临时表、S3 凭证和用 SET 修改的设置会丢失。此选项会一直生效，直到你在“扩展”页取消勾选。",
        "The current database is opened again, which drops temporary tables, S3 credentials and anything changed with SET. This stays on until you untick it on the Extensions page.",
    ),
    (
        "dialog.unsigned_extensions.allow",
        "允许并重新打开",
        "Allow and reopen",
    ),
    (
        "notify.extensions.unsigned_allowed",
        "已允许未签名扩展，请重新加载扩展。",
        "Unsigned extensions are allowed. Load the extension again.",
    ),
    ("sidebar.refresh_schema", "刷新 Schema", "Refresh schema"),
    ("sidebar.collapse", "收起侧栏", "Hide sidebar"),
    ("sidebar.expand", "展开侧栏", "Show sidebar"),
    (
        "sidebar.schema.empty",
        "当前没有表或视图。\n拖入数据文件、通过“打开数据…”导入，或运行 CREATE TABLE 后点击刷新。",
        "No tables or views yet.\nDrop a data file in, import one from “Open data…”, or run CREATE TABLE and click refresh.",
    ),
    (
        "sidebar.history.empty",
        "还没有查询记录。\n运行一条查询后会显示在这里。",
        "No queries yet.\nQueries you run will show up here.",
    ),
    ("sidebar.history.rows", "{} 行", "{} rows"),
    ("sidebar.history.failed", "失败", "Failed"),
    ("sidebar.history.earlier", "更早的记录", "Earlier"),
    ("sidebar.section.data", "数据", "Data"),
    ("sidebar.back", "返回", "Back"),
    ("sidebar.section.work", "工作", "Work"),
    ("sidebar.group.local_files", "本地文件", "Local files"),
    ("sidebar.group.dashboards", "仪表盘", "Dashboards"),
    ("sidebar.group.notebooks", "笔记本", "Notebooks"),
    ("sidebar.group.metrics", "语义模型", "Models"),
    (
        "sidebar.metrics.make",
        "为当前数据建一个语义模型",
        "Make a semantic model for the current data",
    ),
    ("sidebar.metrics.count", "{} 个指标", "{} metrics"),
    (
        "workspace.make_model.no_result",
        "先运行一个读取本地文件的查询，再为它建模型",
        "Run a query on an opened file first, then make a model for it",
    ),
    ("sidebar.metrics.run", "运行这个指标", "Run this metric"),
    ("sidebar.metrics.by_day", "按天运行（{}）", "Run by day ({})"),
    ("sidebar.metrics.synonyms", "也叫：{}", "Also called: {}"),
    ("sidebar.metrics.views", "数据集来自 {}", "Datasets from {}"),
    ("sidebar.metrics.unreadable", "读不出", "unreadable"),
    ("sidebar.metrics.not_queryable", "不可查询", "not queryable"),

    // ── src/workspace/ui/sidebar/metrics.rs ───────────────────────────────────────
    (
        "sidebar.builder.empty",
        "没有语义模型。\n打开过的仪表盘旁边的 model.ossie.yaml 会列在这里，也可以选择一个模型文件。",
        "No semantic model.\nA model.ossie.yaml beside a dashboard you have opened shows here, or pick a model file.",
    ),
    ("sidebar.builder.pick", "打开模型文件…", "Open model file…"),
    ("sidebar.builder.pick_prompt", "打开语义模型", "Open semantic model"),
    ("sidebar.builder.reload", "重新读取模型", "Reload the model"),
    ("sidebar.builder.open_model", "用这个模型组合查询", "Build a query from this model"),
    ("sidebar.builder.loading", "正在读取模型…", "Reading the model…"),
    ("sidebar.builder.views", "数据集来自 {}", "Datasets from {}"),
    (
        "sidebar.builder.no_views",
        "数据集按名称读取当前数据库",
        "Datasets are read by name from the open database",
    ),
    ("sidebar.builder.metrics", "指标", "Metrics"),
    ("sidebar.builder.no_metrics", "模型中没有指标。", "The model has no metrics."),
    ("sidebar.builder.by", "按字段拆分", "Break down by"),
    ("sidebar.builder.time", "时间", "time"),
    ("sidebar.builder.grain.none", "原值", "as is"),
    ("sidebar.builder.where", "条件", "Where"),
    (
        "sidebar.builder.where.placeholder",
        "events.user_name = 'ci-deploy'",
        "events.user_name = 'ci-deploy'",
    ),
    ("sidebar.builder.pick_a_metric", "勾选一个指标来生成查询。", "Tick a metric to build a query."),
    ("sidebar.builder.compiling", "正在生成 SQL…", "Writing the SQL…"),
    ("sidebar.builder.ready", "{} 列，按 {} 的行计算", "{} columns, counting rows of {}"),
    ("sidebar.builder.open", "在编辑器中打开", "Open in editor"),
    (
        "sidebar.builder.open.tooltip",
        "在新的查询标签页中打开 SQL，并带上仪表盘的数据源",
        "Opens the SQL in a new query tab, with the dashboard's sources defined in front of it",
    ),
    ("sidebar.builder.run", "运行", "Run"),
    (
        "sidebar.builder.busy",
        "已有查询在运行；SQL 已在新标签页中打开，可稍后运行。",
        "A query is already running. The SQL is open in a new tab to run when it finishes.",
    ),
    ("sidebar.s3.configured", "已配置", "Configured"),
    ("sidebar.s3.loading", "加载中…", "Loading…"),
    ("sidebar.s3.empty", "（空）", "(Empty)"),
    ("sidebar.s3.load_failed", "加载失败：{}", "Failed to load: {}"),
    ("sidebar.s3.refresh_buckets", "刷新 bucket 列表", "Refresh bucket list"),
    ("sidebar.table.generate_select", "生成 SELECT 查询", "Generate SELECT query"),
    ("sidebar.column.edit_type", "修改数据类型", "Change data type"),
    ("sidebar.search.placeholder", "搜索表、列、仪表盘", "Search tables, columns, dashboards"),
    ("sidebar.search.no_match", "没有匹配的表或列", "No table or column matches"),
    ("sidebar.menu.copy_name", "复制名称", "Copy name"),
    ("sidebar.menu.copy_table_info", "复制表信息", "Copy table info"),
    ("sidebar.menu.remove_recent", "从列表移除", "Remove from list"),
    ("sidebar.file.remove", "从本地文件移除", "Remove from local files"),
    ("sidebar.file.remove_many", "从本地文件移除选中的 {} 个", "Remove {} selected from local files"),
    ("sidebar.menu.overview", "列概览", "Column overview"),
    ("sidebar.database.read_only", "只读", "read-only"),
    ("sidebar.database.use", "设为默认数据库", "Use as default database"),
    ("sidebar.database.detach", "分离数据库", "Detach database"),
    (
        "sidebar.recent.remove",
        "从列表移除（文件不受影响）",
        "Remove from this list (the files stay)",
    ),
    (
        "sidebar.recents.gone",
        "{} 已不存在，已从最近列表移除",
        "{} no longer exists; removed from recents",
    ),
    ("dialog.remove_file.title", "移除“{}”？", "Remove “{}”?"),
    ("dialog.remove_files.title", "移除 {} 个文件？", "Remove {} files?"),
    (
        "dialog.remove_file.description",
        "将从本地文件列表移除，并删除当前数据库中对应的视图；原始文件不受影响。",
        "This removes the file from Local files and deletes its view from the current database. The original file is not affected.",
    ),
    ("dialog.remove_file.confirm", "移除", "Remove"),
    ("sidebar.menu.drop_table", "删除表…", "Drop table…"),
    ("sidebar.menu.drop_view", "删除视图…", "Drop view…"),
    ("dialog.drop_table.title", "删除表“{}”？", "Drop table “{}”?"),
    ("dialog.drop_view.title", "删除视图“{}”？", "Drop view “{}”?"),
    (
        "dialog.drop_relation.description",
        "将在数据库 {} 中执行 {}。此操作无法撤销。",
        "In database {}, this runs {}. It cannot be undone.",
    ),
    ("dialog.drop_relation.confirm", "删除", "Drop"),
    ("notify.drop_relation.failed", "无法删除：{}", "Could not drop: {}"),
    ("notify.remove_file.failed", "无法移除 {}：{}", "Could not remove {}: {}"),
    (
        "notify.remove_file.failed_many",
        "有 {} 个文件无法移除，例如 {}：{}",
        "Could not remove {} files, such as {}: {}",
    ),
    ("dialog.alter_type.title", "修改 {} 的数据类型", "Change data type of {}"),
    ("dialog.alter_type.current_type", "{}.{}，当前类型 {}", "{}.{}, current type {}"),
    ("dialog.alter_type.confirm", "修改", "Change"),
    ("notify.alter_type.success", "已将 {} 的类型修改为 {}", "Changed type of {} to {}."),
    ("notify.alter_type.failed", "修改数据类型失败：{}", "Failed to change data type: {}"),

    // ── src/workspace/ui/results.rs ───────────────────────────────────────────────
    ("results.tab.table", "结果", "Results"),
    ("results.tab.chart", "图表", "Chart"),
    ("results.tab.overview", "概览", "Overview"),
    ("results.tab.plan", "计划", "Plan"),
    (
        "results.plan.empty",
        "在编辑器中写一条查询，再点「计划」查看它会怎么执行",
        "Write a query in the editor, then click Plan to see how it would run",
    ),
    (
        "results.plan.local_only",
        "只有在本机运行时才能查看计划",
        "Plans are available when running on this machine",
    ),
    ("results.plan.estimated", "预估计划，没有运行查询", "Estimated plan, without running the query"),
    ("results.plan.measure", "运行并测量耗时", "Run and time it"),
    ("results.plan.measure_again", "重新测量", "Time it again"),
    (
        "results.plan.measure.tooltip",
        "运行查询并查看每个算子的耗时（EXPLAIN ANALYZE）",
        "Run the query and see what each operator cost (EXPLAIN ANALYZE)",
    ),
    ("results.beside", "列统计", "Column stats"),
    (
        "results.beside.tooltip",
        "在表格旁显示所点列的统计（会重新运行查询，统计完整结果）",
        "Show the clicked column's statistics beside the table (runs the query again, over the full result)",
    ),
    (
        "results.beside.pick",
        "点一个单元格，查看那一列的统计",
        "Click a cell to see its column's statistics",
    ),
    (
        "results.overview.summary",
        "当前查询结果：{} 行，{} 列",
        "Current result: {} rows, {} columns",
    ),
    ("results.overview.running", "正在读取列…", "Reading the columns…"),
    ("results.overview.profiled", "已统计 {}/{} 列", "{} of {} columns profiled"),
    ("results.overview.progress", "正在统计 {}/{}…", "Profiling {} of {}…"),
    ("results.overview.profile_all", "统计全部列", "Profile all"),
    ("results.overview.refresh", "重新统计", "Refresh"),
    ("results.overview.cached", "来自缓存，{}前统计", "From cache, profiled {} ago"),
    (
        "results.overview.stale",
        "数据在此概览之后发生了变化，统计可能已过时",
        "The data has changed since this overview was taken; its statistics may be out of date",
    ),
    (
        "results.overview.paused",
        "已暂停：点击某一列可单独统计",
        "Paused: click a column to profile just that one",
    ),
    ("results.overview.resume", "继续", "Resume"),
    ("results.overview.pending", "未统计", "Not profiled"),
    ("results.overview.column_failed", "统计失败", "Profiling failed"),
    ("results.overview.retry", "点击重试", "Click to retry"),
    ("results.overview.detail.rows", "行数", "Rows"),
    ("results.overview.detail.nulls", "空值", "Nulls"),
    ("results.overview.detail.distinct", "不同值（约）", "Distinct (approx.)"),
    ("results.overview.detail.min", "最小值", "Min"),
    ("results.overview.detail.max", "最大值", "Max"),
    ("results.overview.detail.median", "中位数", "Median"),
    ("results.overview.detail.distribution", "分布", "Distribution"),
    ("results.overview.detail.common", "高频值", "Common values"),
    ("results.overview.detail.close", "关闭详情", "Close details"),
    (
        "results.overview.empty",
        "运行一个查询，或在侧栏右键表、视图、文件选择“列概览”",
        "Run a query, or right-click a table, view or file in the sidebar and choose Column overview",
    ),
    (
        "results.overview.not_query",
        "只有 SELECT / WITH / FROM 这类查询的结果可以概览：概览会把查询再运行一次。",
        "Only the result of a query (SELECT, WITH, FROM…) can be summarized: the overview runs it again.",
    ),
    ("results.overview.nulls", "空值 {}", "{} null"),
    ("results.overview.distinct", "≈{} 个值", "≈{} values"),
    ("results.overview.model", "语义模型 {} · {} 个指标", "Model {} · {} metrics"),
    (
        "results.overview.no_model",
        "这份数据还没有语义模型。给列起名、标出度量和维度，agent 和仪表盘就按同一套定义回答。",
        "No semantic model describes this data yet. Name its columns and mark what adds up, and agents and dashboards answer by the same definitions.",
    ),
    ("results.overview.make_model", "为 {} 建模型", "Make a model for {}"),
    ("results.overview.model_failed", "没能写入模型：{}", "Could not write the model: {}"),
    ("results.overview.estimated", "高频值（估算）", "Common values (estimated)"),
    ("results.summary", "{} 行，{} 列", "{} rows, {} columns"),
    ("results.export", "导出", "Export"),
    ("results.export.csv", "CSV", "CSV"),
    ("results.export.parquet", "Parquet", "Parquet"),
    ("results.running", "正在运行查询…", "Running query…"),
    ("results.preview", "预览 · {} 行，{} 列", "Preview · {} rows, {} columns"),
    ("results.preview.cut", "预览 · 前 {} 行，{} 列", "Preview · first {} rows, {} columns"),
    (
        "results.preview.slow",
        "预览超过 2 秒，已停止。按运行查看结果",
        "Preview stopped after 2 seconds. Run it to see the result",
    ),
    (
        "results.preview.far",
        "未预览：可能读取本机以外的数据",
        "Not previewed: it may read data beyond this machine",
    ),
    (
        "results.preview.transaction",
        "未预览：有未提交的事务",
        "Not previewed: a transaction is open",
    ),
    ("results.truncated", "结果已截断到 {} 行。", "Results truncated to {} rows."),
    ("results.affected", "完成：{} 行受影响，耗时 {}", "Done: {} rows affected, took {}"),
    ("results.failed.title", "查询失败", "Query failed"),
    (
        "results.failed.date_part_hint",
        "提示：DuckDB 的日期部分要写成字符串，例如 '{}'（带引号）。mssql 扩展用于连接 SQL Server 数据库，不会让 DuckDB 接受 T-SQL 语法。",
        "Tip: DuckDB takes the date part as a string: write '{}' with quotes. The mssql extension connects to SQL Server databases; it does not make DuckDB accept T-SQL syntax.",
    ),
    (
        "results.failed.double_quote_hint",
        "提示：DuckDB 里双引号表示列名或表名，字符串要用单引号，例如 {}。",
        "Tip: in DuckDB, double quotes name a column or table; strings take single quotes, as in {}.",
    ),
    (
        "results.failed.unsigned_setting_hint",
        "提示：DuckDB 只在打开数据库时读取这个设置，SET 改不了它。请在侧栏“扩展”页勾选“允许未签名扩展”。",
        "Tip: DuckDB reads this setting only as a database opens, so SET cannot change it. Tick “Allow unsigned extensions” on the sidebar's Extensions page instead.",
    ),
    (
        "results.failed.turned_off_setting_hint",
        "提示：{} 关掉之后，数据库打开期间 DuckDB 不会再把它打开。先保存内存数据库里要留的表，再重启 DuckLocal，它就回到默认值。",
        "Tip: once {} is off, DuckDB will not turn it back on while the database is open. Save any tables you want to keep from the in-memory database, then restart DuckLocal to get the default back.",
    ),
    (
        "results.failed.open_time_setting_hint",
        "提示：DuckDB 只在打开数据库时读取 {}，SET 改不了它，DuckLocal 目前也没有对应的选项。",
        "Tip: DuckDB reads {} only as a database opens, so SET cannot change it, and DuckLocal has no option for it yet.",
    ),
    ("workspace.target.local", "本机 DuckDB", "This machine (DuckDB)"),
    ("workspace.target.tooltip", "查询在哪里运行", "Where the query runs"),
    ("workspace.target.forget", "断开 {}", "Disconnect {}"),
    ("workspace.target.add.title", "连接 Athena 工作组", "Connect an Athena workgroup"),
    (
        "workspace.target.add.description",
        "填写 athena://区域/工作组。工作组的引擎须是 DuckDB；凭证每次从 AWS 环境变量或 profile 读取，DuckLocal 不保存。",
        "Enter athena://REGION/WORKGROUP. The workgroup's engine must be DuckDB; credentials are read from the AWS environment or profile each time, and DuckLocal keeps none.",
    ),
    ("workspace.target.add.confirm", "连接", "Connect"),
    (
        "workspace.target.add.local",
        "这是本机；请填写远程目标的地址",
        "That is this machine; enter a remote target's address",
    ),
    ("workspace.target.consent.title", "在 {} 上运行？", "Run on {}?"),
    (
        "workspace.target.consent.body",
        "SQL 会原样发到 {}，在那里运行并在那里计费。本机的文件和表不会上传，那边读不到它们。之后发到这个目标不再询问。",
        "The SQL is sent as written to {}, where it runs and is billed. Files and tables on this machine are not uploaded and cannot be read there. You won't be asked again for this target.",
    ),
    ("workspace.target.consent.send", "发送", "Send"),
    (
        "workspace.target.local_only",
        "只在本机运行时可用",
        "Available when running on this machine",
    ),
    ("results.compute.remote", "计算：{}", "Compute: {}"),
    ("results.compute.remote.tooltip", "在 {} 上运行。", "Ran on {}."),
    ("results.compute.remote.id", "执行 ID：{}", "Execution id: {}"),
    ("results.explain.estimated", "预估 {} 行", "est. {} rows"),
    (
        "results.profile.summary",
        "性能分析：总耗时 {}，算子合计 {}",
        "Profile: took {}, operators {}",
    ),
    ("results.profile.hottest", "最耗时：{}（{}）", "Hottest: {} ({})"),
    ("results.profile.rows", "{} 行", "{} rows"),
    ("results.profile.estimated", "预估 {}", "est. {}"),
    (
        "results.profile.misestimate",
        "预估与实际相差超过 10 倍",
        "Estimate off by more than 10×",
    ),
    ("results.empty.title", "运行查询以查看结果", "Run a query to see results"),
    ("results.script.count", "{} 条语句", "{} statements"),
    ("results.script.rows", "{} 行", "{} rows"),
    ("results.script.done", "完成", "done"),
    ("results.script.failed", "失败", "failed"),
    ("results.script.skipped", "未执行", "not run"),
    ("results.empty_chart.title", "运行查询以查看图表", "Run a query to see a chart"),
    // The empty-state hint wraps a Kbd widget: prefix, keystroke, suffix.
    ("results.empty.hint_prefix", "在编辑器中输入 SQL，按", "Type SQL in the editor and press"),
    ("results.empty.hint_suffix", "运行", "to run"),
    ("results.filter.placeholder", "筛选表格行…", "Filter table rows…"),
    ("results.filter.apply", "应用筛选 (Enter)", "Apply filter (Enter)"),
    ("results.filter.counts", "匹配 {} / {} 行", "{} of {} rows match"),
    ("results.selection.size", "已选 {} 行 × {} 列", "{} rows × {} columns selected"),
    ("results.selection.copy", "复制所选", "Copy selection"),
    ("results.selection.count", "{} 个数字", "{} numbers"),
    ("results.selection.stats", "合计 {} · 平均 {} · 最小 {} · 最大 {}", "Sum {} · Avg {} · Min {} · Max {}"),
    ("results.copy.csv", "复制所选为 CSV", "Copy selection as CSV"),
    ("results.copy.markdown", "复制所选为 Markdown", "Copy selection as Markdown"),
    ("results.copy.insert", "复制所选为 SQL INSERT", "Copy selection as SQL INSERT"),
    ("results.copy.in_list", "复制所选为 IN 列表", "Copy selection as IN list"),
    ("results.filter.only", "只看 {}", "Only {}"),
    ("results.filter.exclude", "排除 {}", "Exclude {}"),
    ("results.filter.remove", "移除这个条件", "Remove this condition"),
    ("results.filter.to_query", "转为查询", "Open as query"),
    ("results.filter.to_query.tooltip", "在新标签页中对完整结果运行同样的筛选", "Run the same filter over the whole result in a new tab"),
    ("results.runs.tooltip", "这个标签页之前的结果", "Earlier results of this tab"),
    ("results.runs.showing", "较早的结果：{}", "Earlier result: {}"),
    ("results.runs.latest", "回到最新", "Back to latest"),
    ("results.runs.pin", "固定这个结果", "Pin this result"),
    ("results.runs.unpin", "取消固定", "Unpin this result"),
    ("results.filter.applied", "当前生效的条件为“{}”", "Active filter: “{}”"),
    ("results.filter.chart_scope", "图表使用表格筛选前的数据。表格匹配 {} 行（共载入 {} 行）。", "Chart uses data before table filtering. Table matches {} of {} loaded rows."),
    ("results.filter.overview_scope", "概览统计完整查询结果。表格匹配 {} 行（共载入 {} 行）。", "Overview summarizes the full query result. Table matches {} of {} loaded rows."),
    ("results.filter.no_matches", "没有匹配的行。请修改或清空筛选条件。", "No matching rows. Edit or clear the filter."),
    ("results.empty.no_rows", "查询返回了 0 行。", "The query returned no rows."),
    ("results.cell.copy", "复制", "Copy"),
    ("dialog.export.title", "导出 {}", "Export {}"),
    (
        "dialog.export.description",
        "重新运行查询，将全部结果导出为 {}。表格筛选仅影响屏幕显示。",
        "Run the query again and export all rows as {}. The table filter only affects the display.",
    ),
    ("dialog.export.confirm", "导出", "Export"),
    ("notify.export.empty_path", "导出路径不能为空。", "Export path cannot be empty."),
    ("notify.export.success", "已导出到 {}", "Exported to {}."),
    ("notify.export.failed", "导出失败：{}", "Export failed: {}"),

    // ── src/workspace/ui/workspaces.rs ────────────────────────────────────────────
    ("workspaces.default", "默认", "Default"),
    ("workspaces.tooltip", "工作区", "Workspaces"),
    ("workspaces.new", "新建工作区…", "New workspace…"),
    ("workspaces.new.title", "新建工作区", "New workspace"),
    (
        "workspaces.new.description",
        "每个工作区有自己的标签页、打开的数据和查询历史。语言、界面大小等设置是共用的。",
        "Each workspace has its own tabs, open data and query history. Settings such as language and interface size are shared.",
    ),
    ("workspaces.new.confirm", "创建", "Create"),
    ("workspaces.name.placeholder", "名称", "Name"),
    ("workspaces.rename", "重命名“{}”…", "Rename \"{}\"…"),
    ("workspaces.rename.title", "重命名工作区", "Rename workspace"),
    ("workspaces.rename.confirm", "重命名", "Rename"),
    ("workspaces.delete", "删除“{}”…", "Delete \"{}\"…"),
    ("workspaces.delete.title", "删除工作区“{}”？", "Delete the workspace \"{}\"?"),
    (
        "workspaces.delete.description",
        "它的标签页和查询历史会被删除，无法恢复。你的数据文件、仪表盘和笔记本文件不受影响。",
        "Its tabs and query history are deleted for good. Your data, dashboard and notebook files are not touched.",
    ),
    ("workspaces.delete.confirm", "删除", "Delete"),
    ("workspaces.delete.failed", "无法删除工作区：{}", "Could not delete the workspace: {}"),
    (
        "workspaces.busy",
        "正在打开数据，请稍后再切换工作区。",
        "Data is still opening. Switch workspaces once it is done.",
    ),
    ("workspaces.not_opened.title", "没能打开工作区“{}”", "Could not open the workspace \"{}\""),
    (
        "workspaces.not_opened.in_use",
        "它正被另一个程序使用，多半是另一个 DuckLocal。请关闭那个程序，再重新打开 DuckLocal。这个窗口里的标签页、打开的数据和查询历史不会保存。",
        "Another program is using it, most likely another DuckLocal. Close that one, then open DuckLocal again. This window's tabs, open data and query history are not saved.",
    ),
    (
        "workspaces.not_opened.body",
        "原来的文件没有改动。这个窗口里的标签页、打开的数据和查询历史不会保存。原因：{}",
        "Its file was left as it is. This window's tabs, open data and query history are not saved. Reason: {}",
    ),
    ("workspaces.switch.failed", "无法切换工作区：{}", "Could not switch workspaces: {}"),
    (
        "workspaces.unsaved.body",
        "有 {} 个表或视图只存在于内存数据库中，切换工作区后会丢失。",
        "{} tables or views exist only in the in-memory database and will be gone once you switch workspaces.",
    ),
    ("workspaces.error.no_name", "请输入名称。", "Enter a name."),
    (
        "workspaces.error.long_name",
        "名称最多 {} 个字符。",
        "A name can have at most {} characters.",
    ),
    (
        "workspaces.error.name_taken",
        "已经有名为“{}”的工作区。",
        "There is already a workspace called \"{}\".",
    ),
    ("workspaces.error.gone", "这个工作区已不存在。", "That workspace no longer exists."),
    (
        "workspaces.error.in_use",
        "这个工作区正在使用中。",
        "That workspace is in use.",
    ),
    // ── src/workspace/ui/title_bar.rs ─────────────────────────────────────────────
    ("title_bar.open_data", "打开数据", "Open data"),
    ("title_bar.open", "打开", "Open"),
    ("title_bar.open.files", "打开文件", "Open files"),
    ("title_bar.open.folder", "打开文件夹", "Open folder"),
    ("title_bar.open.path", "输入路径或通配符", "Enter a path or glob"),
    ("title_bar.open.attach_database", "附加数据库…", "Attach database…"),
    ("title_bar.open.s3", "连接 S3", "Connect S3"),
    ("title_bar.open.athena", "连接 Athena 工作组…", "Connect an Athena workgroup…"),
    ("title_bar.open.memory", "回到内存数据库", "Back to an in-memory database"),
    ("title_bar.open.cloud", "云端", "Cloud"),
    ("menu.save_database", "保存为数据库…", "Save as database…"),
    (
        "notify.save_database.saved",
        "已保存到 {}，之后的改动会直接写入这个文件。",
        "Saved to {}. Changes from here on are written to this file.",
    ),
    ("notify.save_database.failed", "无法保存数据库：{}", "Could not save the database: {}"),
    (
        "notify.save_database.already_file",
        "当前数据库已经是文件：{}",
        "This database is already a file: {}",
    ),
    (
        "error.save_database.not_memory",
        "当前数据库已经是文件：{}",
        "This database is already a file: {}",
    ),
    ("quit_unsaved.title", "退出前保存表和视图？", "Save your tables and views before quitting?"),
    (
        "quit_unsaved.body",
        "有 {} 个表或视图只存在于内存数据库中，退出后会丢失。导入的文件和查询标签页不受影响。",
        "{} tables or views exist only in the in-memory database and will be gone after you quit. Imported files and query tabs are kept either way.",
    ),
    ("quit_unsaved.discard", "不保存并退出", "Quit without saving"),
    (
        "leave_unsaved.body.one",
        "“{}”有未保存的修改，现在离开会丢失。",
        "\"{}\" has unsaved changes. Leaving now loses them.",
    ),
    (
        "leave_unsaved.body.many",
        "{} 个文档有未保存的修改，现在离开会丢失：{}",
        "{} documents have unsaved changes. Leaving now loses them: {}",
    ),
    ("leave_unsaved.joiner", "、", ", "),
    ("leave_unsaved.go_back", "回去保存", "Go back and save"),
    ("open_unsaved.title", "切换前保存表和视图？", "Save your tables and views first?"),
    (
        "open_unsaved.body",
        "有 {} 个表或视图只存在于内存数据库中，换到另一个数据库后会丢失。",
        "{} tables or views exist only in the in-memory database and will be gone once another database opens.",
    ),
    ("open_unsaved.discard", "不保存，继续", "Continue without saving"),
    (
        "error.unsaved_work",
        "内存数据库里有 {} 个表或视图尚未保存，已在窗口中询问。",
        "{} tables or views in the in-memory database are unsaved; the window is asking what to do with them.",
    ),
    ("quit_unsaved.save", "保存为数据库…", "Save as database…"),
    (
        "notify.last_database.missing",
        "找不到上次打开的数据库 {}，它可能已被移动或删除。本次在内存数据库中启动。",
        "The database open last time, {}, could not be found; it may have been moved or deleted. Starting in the in-memory database.",
    ),
    (
        "notify.extensions.not_loaded",
        "未能自动加载扩展 {}：{}。请在“扩展”页重新安装，或取消它的“自动加载”。",
        "Could not load the extension {} automatically: {}. Install it again from Extensions, or untick its Load automatically.",
    ),
    ("title_bar.configure_s3", "配置 S3 数据源（httpfs）", "Configure S3 source (httpfs)"),
    ("title_bar.toggle_theme", "切换明暗主题", "Toggle light/dark theme"),
    ("title_bar.toggle_language", "切换语言", "Switch language"),
    (
        "title_bar.ui_size",
        "界面大小",
        "Interface size",
    ),
    ("ui_size.small", "小", "Small"),
    ("ui_size.default", "默认", "Default"),
    ("ui_size.large", "大", "Large"),
    ("ui_size.xlarge", "特大", "Extra large"),
    ("dialog.s3.title", "配置 S3 数据源", "Configure S3 source"),
    (
        "dialog.s3.description",
        "配置后可在侧栏展开 S3 浏览 bucket 与文件，或直接查询 s3://bucket/路径。凭据仅当前会话有效，不会写入磁盘；切换数据库连接后需重新配置。启用时会从 extensions.duckdb.org 下载 httpfs 扩展（如尚未安装），之后的请求发往上面的 Endpoint。",
        "Once configured, you can browse buckets and files under S3 in the sidebar, or query s3://bucket/path directly. Credentials are session-only and never written to disk; configure them again after switching database connections. Enabling downloads DuckDB's httpfs extension from extensions.duckdb.org if it isn't installed, and requests then go to this endpoint.",
    ),
    ("dialog.s3.field.endpoint", "Endpoint", "Endpoint"),
    ("dialog.s3.field.region", "Region", "Region"),
    ("dialog.s3.field.access_key_id", "Access Key ID", "Access Key ID"),
    ("dialog.s3.field.secret_access_key", "Secret Access Key", "Secret Access Key"),
    ("dialog.s3.confirm", "启用 S3", "Enable S3"),
    (
        "notify.s3.missing_keys",
        "Access Key ID 与 Secret Access Key 不能为空。",
        "Access Key ID and Secret Access Key cannot be empty.",
    ),
    (
        "notify.s3.configured",
        "S3 已配置，可在侧栏浏览 bucket 或查询 s3:// 路径",
        "S3 configured. Browse buckets in the sidebar or query s3:// paths.",
    ),
    ("notify.s3.failed", "S3 配置失败：{}", "Failed to configure S3: {}"),
    ("dialog.open_source.title", "打开数据", "Open data"),
    ("dialog.attach_database.title", "附加数据库", "Attach database"),
    (
        "dialog.attach_database.description",
        "把另一个 DuckDB 或 SQLite 数据库文件和当前数据库一起打开，用 名称.表 跨库查询。下次启动会自动重新附加。",
        "Open another DuckDB or SQLite database beside the current one and query across them as name.table. It is attached again on every launch.",
    ),
    (
        "dialog.attach_database.picker_prompt",
        "选择数据库文件",
        "Choose a database file",
    ),
    ("dialog.attach_database.read_only", "只读", "Read-only"),
    ("dialog.attach_database.attach", "附加", "Attach"),
    (
        "dialog.open_source.description",
        "输入路径，或浏览选择数据文件、文件夹或 .duckdb 数据库。数据文件会作为视图加入当前连接，文件夹会递归展开。输入新的 .duckdb 路径可创建数据库及其父目录。",
        "Enter a path, or browse to a data file, a folder, or a .duckdb database. Data files join the current connection as views; folders are expanded recursively. Enter a new .duckdb path to create a database and its parent folders.",
    ),
    ("dialog.open_source.browse", "浏览", "Browse"),
    ("dialog.open_source.s3", "S3", "S3"),
    (
        "dialog.open_source.picker_prompt",
        "选择数据文件、文件夹或数据库",
        "Choose data files, a folder, or a database",
    ),
    ("dialog.open_source.memory", "内存模式", "In-memory"),
    ("dialog.open_source.open_file", "打开", "Open"),
    ("notify.attach.success", "已创建视图 {}", "Created view {}."),
    ("notify.attach.count", "已导入 {} 个数据文件", "Imported {} data files."),
    ("notify.attach.truncated", "文件过多，只导入了前 {} 个。", "Too many files; imported the first {}."),
    ("notify.attach.more_failed", "另有 {} 个文件导入失败。", "{} more files could not be imported."),
    ("notify.attach.failed", "无法导入数据文件：{}", "Could not import data file: {}"),
    (
        "error.database_already_attached",
        "这个数据库已经打开了，名为 {}。",
        "This database is already open, as {}.",
    ),
    (
        "error.database_alias_taken",
        "无法附加 {}：名称 {} 已被当前数据库占用。",
        "Could not attach {}: the name {} is taken in the open database.",
    ),
    ("notify.database.attached", "已附加数据库 {}", "Attached database {}"),
    ("notify.database.attach_failed", "无法附加数据库：{}", "Could not attach database: {}"),
    ("notify.database.detached", "已分离数据库 {}", "Detached database {}"),
    ("notify.database.detach_failed", "无法分离数据库：{}", "Could not detach database: {}"),
    (
        "error.relative_attachment",
        "无法恢复相对路径 {}：原工作目录未知。请在侧边栏用“从本地文件移除”去掉它，再重新打开文件。",
        "Cannot restore relative path {}: its original working directory is unknown. Use Remove from local files in the sidebar, then open the file again.",
    ),
    ("notify.connect.failed", "无法打开数据库：{}", "Could not open database: {}"),

    // ── src/storage/sources.rs ──────────────────────────────────────────────────
    (
        "error.multiple_databases",
        "只能打开一个数据库：{}、{}。先打开其中一个，再附加另一个（窗口里用“附加数据库…”，SQL 里用 ATTACH）。",
        "Only one database can be opened: {}, {}. Open one, then attach the other (Attach database… in the window, ATTACH in SQL).",
    ),
    ("error.glob_no_match", "没有匹配的文件：{}", "No files match: {}"),
    (
        "error.no_data_files",
        "目录中没有可导入的数据文件：{}",
        "No data files in that folder: {}",
    ),

    // ── src/workspace/ui/workspace.rs ─────────────────────────────────────────────
    (
        "workspace.welcome_sql",
        "SELECT '你好，DuckLocal' AS greeting;",
        "SELECT 'Hello, DuckLocal' AS greeting;",
    ),
    ("workspace.tab.default_title", "查询 {}", "Query {}"),
    ("workspace.new_query", "新建查询", "New query"),
    ("workspace.run", "运行", "Run"),
    (
        "workspace.run.tooltip",
        "运行光标所在的语句（选中文字时只运行选中部分）",
        "Run the statement the cursor is in, or only the selected text",
    ),
    ("workspace.run_all", "全部运行", "Run all"),
    (
        "workspace.run_all.tooltip",
        "从上到下运行每条语句，遇到第一个错误时停止",
        "Run every statement top to bottom, stopping at the first error",
    ),
    ("workspace.stop", "停止", "Stop"),
    (
        "workspace.live_preview.tooltip",
        "实时预览：边写边显示前几行结果。只运行读取本机数据的查询",
        "Live preview: show the first rows as you type. Only queries that read data on this machine run",
    ),
    ("menu.live_preview", "切换实时预览", "Toggle live preview"),
    ("menu.quit", "退出 DuckLocal", "Quit DuckLocal"),
    ("setup.open", "命令行与 AI", "Command line & AI"),
    ("setup.title", "命令行与 AI", "Command line & AI"),
    (
        "setup.offer",
        "安装 ducklocal 命令，就能在终端里查询数据，也能交给 AI 助手分析。",
        "Install the ducklocal command to query data from the terminal and let AI agents analyze it.",
    ),
    ("setup.offer.action", "设置", "Set up"),
    ("setup.command.heading", "终端命令", "Terminal command"),
    (
        "setup.command.description",
        "安装后可在任意终端运行 ducklocal，查询文件并得到 JSON 结果。",
        "Run ducklocal in any terminal to query files and get JSON back.",
    ),
    ("setup.command.installed", "已安装在 {}", "Installed at {}"),
    (
        "setup.command.elsewhere",
        "{} 指向另一个 DuckLocal；重新安装会改为指向这一个。",
        "{} points to another copy of DuckLocal; installing again points it here.",
    ),
    ("setup.command.not_installed", "尚未安装", "Not installed"),
    ("setup.command.install", "安装命令", "Install command"),
    ("setup.command.reinstall", "重新安装", "Reinstall"),
    ("setup.ai.heading", "AI 助手", "AI agents"),
    (
        "setup.ai.description",
        "让 AI 助手用 DuckLocal 分析你的数据：先读结构，再用 SQL 计算，基于真实结果回答。",
        "Let an AI agent analyze your data with DuckLocal: it reads the schema, computes in SQL and answers from real results.",
    ),
    ("setup.ai.claude", "Claude Code", "Claude Code"),
    ("setup.ai.claude.installed", "已添加 DuckLocal 技能", "DuckLocal skill added"),
    ("setup.ai.claude.outdated", "技能有新版本", "A newer skill is available"),
    ("setup.ai.claude.missing", "尚未添加技能", "Skill not added"),
    ("setup.ai.claude.install", "添加到 Claude Code", "Add to Claude Code"),
    ("setup.ai.claude.update", "更新技能", "Update skill"),
    ("setup.ai.other", "其他 AI 助手", "Other agents"),
    (
        "setup.ai.other.description",
        "复制一段说明，粘贴给 Codex、Cursor 或任何 AI 助手。",
        "Copy a brief to paste into Codex, Cursor or any other agent.",
    ),
    ("setup.ai.other.copy", "复制说明", "Copy brief"),
    (
        "setup.error.move_to_applications",
        "请先把 DuckLocal 拖到“应用程序”文件夹，再安装命令。",
        "Move DuckLocal to the Applications folder first, then install the command.",
    ),
    (
        "setup.error.not_ours",
        "{} 已存在，且不是 DuckLocal 创建的，未作改动。",
        "{} already exists and was not made by DuckLocal, so it was left alone.",
    ),
    ("setup.error.cancelled", "已取消安装。", "Installation cancelled."),
    (
        "notify.setup.command_installed",
        "已安装 ducklocal 命令，打开新的终端即可使用。",
        "Installed the ducklocal command. Open a new terminal to use it.",
    ),
    (
        "notify.setup.command_needs_path",
        "已安装在 {}，但该目录不在 PATH 中；把它加入 PATH 后即可使用。",
        "Installed at {}, but that folder is not on your PATH; add it to use the command.",
    ),
    ("notify.setup.command_failed", "无法安装命令：{}", "Could not install the command: {}"),
    (
        "notify.setup.skill_installed",
        "已添加到 Claude Code，新会话即可使用：{}",
        "Added to Claude Code; new sessions can use it: {}",
    ),
    ("notify.setup.skill_failed", "无法添加技能：{}", "Could not add the skill: {}"),
    (
        "notify.setup.prompt_copied",
        "已复制，粘贴给你的 AI 助手即可。",
        "Copied. Paste it into your agent.",
    ),
    ("menu.file", "文件", "File"),
    ("menu.edit", "编辑", "Edit"),
    ("menu.query", "查询", "Query"),
    ("menu.view", "显示", "View"),
    ("menu.close_tab", "关闭标签页", "Close tab"),
    ("menu.open_logs", "打开日志文件夹", "Open logs folder"),
    ("menu.show_tour", "显示新手引导", "Show the guide"),
    (
        "dashboard.notice.scatter_thinned",
        "显示 {} 个点（共 {} 个，沿 x 轴均匀抽样）。",
        "Showing {} of {} points, thinned evenly along x.",
    ),
    ("presence.editing", "{} 正在修改", "{} is editing"),
    ("presence.changed", "{} 改过", "{} changed this"),
    ("presence.added", "{} 新增", "{} added this"),
    ("presence.adding", "{} 正在加 “{}”…", "{} is adding “{}”…"),
    ("presence.removed", "{} 删除了 {}", "{} removed {}"),
    ("presence.dismiss", "知道了", "Dismiss"),
    ("presence.list_separator", "、", ", "),
    ("presence.working", "工作中", "Working"),
    ("presence.done", "已完成", "Done"),
    ("presence.has_errors", "有错误", "Has errors"),
    ("presence.session", "{} · 这次工作", "{} · this session"),
    ("presence.waiting", "{} 条评论在等你回复", "{} thread(s) waiting on you"),
    ("presence.log.read", "看了 {}", "Read {}"),
    ("presence.log.checked", "检查了一遍", "Ran a check"),
    ("presence.log.replied", "回复了 {} 上的评论", "Replied on {}"),
    ("presence.log.changed", "改了 {} 个图", "changed {} plot(s)"),
    ("presence.log.added", "新增 {} 个图", "added {} plot(s)"),
    ("presence.log.removed", "删除 {} 个图", "removed {} plot(s)"),
    ("tour.step", "{} / {}", "{} of {}"),
    ("tour.next", "下一步", "Next"),
    ("tour.back", "上一步", "Back"),
    ("tour.skip", "跳过", "Skip"),
    ("tour.finish", "开始使用", "Get started"),
    ("tour.ai.title", "让 AI 助手一起分析", "Bring in your AI agent"),
    (
        "tour.ai.body",
        "从这里安装 ducklocal 命令，把 DuckLocal 技能加到 Claude Code 或其他 AI 助手。之后它就能查询你的数据、搭仪表盘、回复你的评论；它在仪表盘上读到哪、改了哪，你都看得见。",
        "Install the ducklocal command here and add the DuckLocal skill to Claude Code or another agent. It can then query your data, build dashboards and answer your comments, and you see which panel it is reading or changing as it works.",
    ),
    ("tour.open.title", "先把数据带进来", "Bring your data in"),
    (
        "tour.open.body",
        "把 CSV、Parquet、JSON 或 Excel 文件拖到窗口里任意位置，或者从这里打开文件和文件夹。数据始终留在你的电脑上。",
        "Drop CSV, Parquet, JSON or Excel files anywhere on the window, or open files and folders from here. Your data never leaves your machine.",
    ),
    ("tour.sidebar.title", "每个文件都是一张表", "Every file is a table"),
    (
        "tour.sidebar.body",
        "打开的文件出现在侧边栏里。展开可以看到列和类型；右键一张表，可以生成 SELECT 查询。",
        "What you open shows up in the sidebar. Expand a table to see its columns and types; right-click it to generate a SELECT.",
    ),
    ("tour.run.title", "写 SQL，然后运行", "Write SQL, then run it"),
    (
        "tour.run.body",
        "在编辑器里写 SQL，按 {} 或点「运行」。格式化也在这一排。",
        "Write SQL in the editor and press {} or click Run. Format sits on the same row.",
    ),
    ("tour.results.title", "结果在这里", "Results land here"),
    (
        "tour.results.body",
        "结果表格可以过滤、点表头排序、右键复制。切到「图表」画图，切到「概览」看每一列的空值、去重数和分布，切到「计划」看查询怎么执行、慢在哪里。",
        "Filter the results, sort by a header, right-click to copy. Switch to Chart to plot them, Overview for every column's nulls, distinct values and spread, or Plan for how the query runs and where its time goes.",
    ),
    ("tour.done.title", "就这些！", "That's it!"),
    (
        "tour.done.body",
        "想再看一遍，可以在{}找到这个引导。",
        "To see this again, find the guide in {}.",
    ),
    ("tour.again.menu", "菜单栏的 DuckLocal 菜单里", "the DuckLocal menu"),
    (
        "tour.again.status_bar",
        "状态栏右下角版本号的右键菜单里",
        "the right-click menu of the version in the status bar",
    ),
    ("workspace.close.others", "关闭其他标签页", "Close other tabs"),
    ("workspace.close.to_the_right", "关闭右侧标签页", "Close tabs to the right"),
    (
        "workspace.close.kept_unsaved",
        "{} 个有未保存修改的文档仍保持打开。",
        "Kept {} documents with unsaved edits open.",
    ),
    ("crash.title", "DuckLocal 上次意外退出", "DuckLocal quit unexpectedly last time"),
    (
        "crash.notice",
        "原因：{}。报告已保存在日志文件夹中，反馈问题时可以附上。",
        "Cause: {}. A report was saved in the logs folder; attach it when you report the problem.",
    ),
    ("crash.show_report", "显示报告", "Show report"),
    ("menu.next_tab", "下一个标签页", "Next tab"),
    ("menu.previous_tab", "上一个标签页", "Previous tab"),
    ("menu.undo", "撤销", "Undo"),
    ("menu.redo", "重做", "Redo"),
    ("menu.cut", "剪切", "Cut"),
    ("menu.copy", "拷贝", "Copy"),
    ("menu.paste", "粘贴", "Paste"),
    ("menu.select_all", "全选", "Select all"),
    ("menu.toggle_sidebar", "显示或隐藏侧边栏", "Show or hide sidebar"),
    ("menu.zoom_in", "放大界面", "Larger interface"),
    ("menu.zoom_out", "缩小界面", "Smaller interface"),
    ("menu.zoom_reset", "默认大小", "Default size"),
    (
        "menu.check_updates",
        "检查更新…",
        "Check for Updates…",
    ),
    (
        "menu.check_updates_at_launch",
        "启动时检查更新",
        "Check for Updates at Launch",
    ),
    ("status_bar.update.check", "检查更新", "Check for updates"),
    ("status_bar.update.checking", "正在检查更新…", "Checking for updates…"),
    ("status_bar.update.latest", "已是最新", "Up to date"),
    ("status_bar.update.available", "有新版本 {}", "Update available: {}"),
    ("status_bar.update.downloading", "正在下载 {}…", "Downloading {}…"),
    (
        "status_bar.update.downloading_progress",
        "正在下载 {} ({})",
        "Downloading {} ({})",
    ),
    ("status_bar.update.installing", "正在安装 {}…", "Installing {}…"),
    ("status_bar.update.restart", "重启以更新到 {}", "Restart to update to {}"),
    (
        "status_bar.update.restart_hint",
        "新版本已下载；点击立即安装并自动重启，或下次退出时安装",
        "Update downloaded; click to install and restart automatically, or it will install when you next quit",
    ),
    ("status_bar.update.failed", "更新失败", "Update failed"),
    ("notify.update.ready.title", "更新已就绪", "Update ready"),
    (
        "notify.update.ready",
        "DuckLocal {} 已下载，重启后即可完成安装。",
        "DuckLocal {} is ready to install. Restart to update.",
    ),
    ("notify.update.restart_now", "立即重启", "Restart now"),
    ("notify.update.failed.title", "更新失败", "Update failed"),
    (
        "notify.update.failed",
        "无法完成更新：{}",
        "Could not complete update: {}",
    ),
    (
        "menu.base_map",
        "在线底图（OpenStreetMap）",
        "Online base map (OpenStreetMap)",
    ),
    ("workspace.stop.tooltip", "中断正在运行的查询", "Interrupt the running query"),
    ("workspace.format.tooltip", "格式化当前 SQL", "Format current SQL"),
    ("notify.format.kept", "SQL 保持原样：重新排版会改变它的含义。", "SQL left as it was: laying it out again would change what it means."),
    ("workspace.save_sql.tooltip", "保存为 .sql 文件…", "Save as .sql file…"),
    ("notify.query_saved", "已保存到 {}", "Saved to {}"),
    ("notify.query_save_failed", "无法保存 {}：{}", "Could not save {}: {}"),
    (
        "query.profile.read_only",
        "只能分析读取数据的语句（SELECT、WITH、FROM 等）：分析会真正执行语句。",
        "Only statements that read can be profiled (SELECT, WITH, FROM…): profiling runs the statement.",
    ),
    (
        "query.single_statement",
        "一次只能对一条语句执行计划或分析：把要看的那条单独放进一个标签页。",
        "Explain and Profile take one statement: put the one to look at in a tab of its own.",
    ),
    ("workspace.rename.tooltip", "双击重命名", "Double-click to rename"),
    ("workspace.empty.title", "把数据拖进来", "Drop your data in"),
    (
        "workspace.empty.description",
        "拖入 CSV、TSV、Excel、Parquet、JSON 文件，或整个文件夹。数据只留在这台机器上。",
        "Drag in CSV, TSV, Excel, Parquet, or JSON files — or a whole folder. Your data stays on this machine.",
    ),
    ("workspace.empty.open_files", "打开文件", "Open files"),
    ("workspace.empty.open_folder", "打开文件夹", "Open folder"),
    ("workspace.empty.files_prompt", "选择数据文件", "Choose data files"),
    ("workspace.empty.folder_prompt", "选择数据文件夹", "Choose a data folder"),
    (
        "workspace.empty.cli_hint",
        "也可以从命令行打开：ducklocal ./logs/",
        "Or from a terminal: ducklocal ./logs/",
    ),

    // ── src/workspace/ui/chart.rs ─────────────────────────────────────────────────
    (
        "chart.notice.series_capped",
        "仅显示前 {} / {} 个数值列",
        "Showing the first {} of {} numeric columns",
    ),
    (
        "chart.notice.downsampled",
        "已降采样：{} 点 → {} 点（每点为 {} 个采样的均值）",
        "Downsampled: {} points → {} points (each point is the average of {} samples)",
    ),
    (
        "chart.notice.series_left_out",
        "仅显示前 {} / {} 个系列",
        "Showing the first {} of {} series",
    ),
    (
        "chart.notice.nonfinite",
        "忽略了 {} 个 NaN 或无穷值",
        "Left out {} NaN or infinite values",
    ),
    (
        "chart.notice.null_breaks",
        "折线在 {} 个 NULL 值处断开",
        "The line breaks at {} NULL values",
    ),
    (
        "chart.notice.no_time",
        "{} 行没有时间，未绘制",
        "{} rows have no time and aren't drawn",
    ),
    (
        "chart.notice.even_spacing",
        "各点沿横轴等距排列，不反映实际时间间隔",
        "Points are evenly spaced along x, not by the time between them",
    ),
    (
        "chart.notice.truncated",
        "仅基于表格已加载的前 {} 行绘制，并非完整结果",
        "Drawn from the first {} rows the grid loaded, not the whole result",
    ),
    (
        "chart.notice.full_series",
        "由 DuckDB 对全部 {} 行取均值：{} 点，每点约 {} 行",
        "Averaged by DuckDB over all {} rows: {} points of about {} rows each",
    ),
    (
        "chart.notice.binned",
        "由 DuckDB 按完整结果分段计数",
        "Binned by DuckDB over the whole result",
    ),
    (
        "chart.notice.grouped",
        "由 DuckDB 按完整结果分组计算",
        "Grouped by DuckDB over the whole result",
    ),
    (
        "chart.notice.bands_first",
        "显示前 {} / {} 个 X 取值",
        "Showing the first {} of {} x values",
    ),
    (
        "chart.notice.bands_largest",
        "显示最大的 {} / {} 个 X 取值",
        "Showing the largest {} of {} x values",
    ),
    (
        "chart.notice.split_capped",
        "显示最大的 {} / {} 个系列",
        "Showing the largest {} of {} series",
    ),
    (
        "notebook.since.edited",
        "单元格在运行后被修改过",
        "the cell was edited since it ran",
    ),
    (
        "notebook.since.edit_unknown",
        "SQL 可能含有凭据，无法判断运行后是否修改过",
        "its SQL may hold credentials, so an edit since cannot be told",
    ),
    (
        "notebook.since.withheld",
        "有语句可能含有凭据，没有记录它读了什么",
        "a statement may hold credentials, so what it reads was not recorded",
    ),
    (
        "notebook.since.unreadable",
        "无法从 SQL 判断它读了什么",
        "what it reads cannot be told from its SQL",
    ),
    (
        "notebook.since.reads_anything",
        "调用了可能读取任意内容的表函数",
        "it calls a table function that may read anything",
    ),
    (
        "notebook.since.source_changed",
        "{} 之后已变化",
        "{} has changed since",
    ),
    (
        "notebook.since.source_missing",
        "{} 已不存在",
        "{} is no longer there",
    ),
    (
        "notebook.since.remote",
        "{} 是远程数据，无法在本机检查",
        "{} is remote and cannot be checked from here",
    ),
    (
        "notebook.since.database_changed",
        "数据库 {} 之后已变化",
        "the database {} has changed since",
    ),
    (
        "notebook.since.maker_changed",
        "读取的 {} 由第 {} 个单元格生成，而该单元格已变化",
        "it reads {}, made by cell {}, which has changed since",
    ),
    (
        "notebook.since.maker_ran_again",
        "用到的 {} 由第 {} 个单元格生成，而该单元格之后又运行过",
        "it uses {}, made by cell {}, which has run again since",
    ),
    (
        "notebook.since.maker_unchecked",
        "读取的 {} 由第 {} 个单元格生成，而该单元格未检查",
        "it reads {}, made by cell {}, which is unchecked",
    ),
    (
        "notebook.since.maker_no_run",
        "读取的 {} 由第 {} 个单元格生成，而该单元格没有运行记录",
        "it reads {}, made by cell {}, which has no run on record",
    ),
    (
        "notebook.since.no_maker",
        "读取的 {} 不由任何有运行记录的单元格生成",
        "it reads {}, which no cell on record makes",
    ),
    (
        "notebook.stale",
        "已过期：{}",
        "Out of date: {}",
    ),
    (
        "notebook.stale.updated",
        "{} 已更新",
        "{} updated",
    ),
    (
        "notebook.stale.edited",
        "单元格已修改",
        "cell edited",
    ),
    (
        "notebook.last_run",
        "上次运行 {}",
        "Last run {}",
    ),
    (
        "notebook.last_run.rows",
        "{} 行",
        "{} rows",
    ),
    (
        "notebook.last_run.rows_truncated",
        "前 {} 行",
        "first {} rows",
    ),
    (
        "notebook.last_run.no_rows",
        "无结果集",
        "no result set",
    ),
    (
        "notebook.last_run.failed",
        "失败",
        "failed",
    ),
    (
        "notebook.last_run.unchanged",
        "之后未变化",
        "unchanged since",
    ),
    (
        "notebook.last_run.changed",
        "已变化",
        "changed",
    ),
    (
        "notebook.last_run.unchecked",
        "未检查",
        "unchecked",
    ),
    (
        "notebook.last_run.cached",
        "显示的是上次的结果，未重新运行",
        "showing the last result, not run again",
    ),
    (
        "results.placement",
        "数据：{} · 计算：{}",
        "Data: {} · Compute: {}",
    ),
    ("results.compute.local", "本机", "this machine"),
    ("results.placement.data", "数据：{}", "Data: {}"),
    (
        "results.placement.tooltip",
        "查询在本机的 DuckDB 上执行，数据从 {} 经网络读到本机。",
        "The query ran on this machine's DuckDB, reading its data from {} over the network.",
    ),
    (
        "results.placement.tooltip.cached",
        "这是缓存的结果，没有重新运行；运行时数据从 {} 经网络读取。",
        "A cached result, not run again; running it reads its data from {} over the network.",
    ),
    (
        "results.placement.remote_database",
        "已挂载的远程数据库可能自己执行其中一部分。",
        "An attached remote database may run part of it itself.",
    ),
    (
        "chart.notice.rows_averaged",
        "{} 行只有 {} 个不同的 {}，同值的行已取均值",
        "{} rows hold {} distinct values of {}; rows sharing one are averaged",
    ),
    (
        "chart.notice.bars_capped",
        "仅显示前 {} / {} 行",
        "Showing the first {} of {} rows",
    ),
    (
        "chart.empty.no_numeric",
        "当前结果没有数值列，无法绘制图表。",
        "This result has no numeric columns to chart.",
    ),
    ("chart.empty.detected_columns", "检测到的列：{}", "Detected columns: {}"),
    (
        "chart.empty.detected_more",
        "{} … 等 {} 列",
        "{} … and {} more columns",
    ),
    (
        "chart.empty.hint",
        "提示：文本列可用 cast(列名 AS DOUBLE) 或聚合函数（如 avg/sum/count）转换为数值。",
        "Tip: cast a text column with cast(column AS DOUBLE), or use an aggregate such as avg/sum/count.",
    ),
    ("chart.empty.no_rows", "没有可绘制的数据行。", "No data rows to plot."),
    ("chart.title.series_more", "{} … 共 {} 列", "{} … {} columns total"),
    ("chart.title.by", "{}（按 {}）", "{} by {}"),
    ("chart.title.point_count", "绘制 {} 点", "{} points plotted"),
    ("chart.kind.auto", "自动", "Auto"),
    ("chart.kind.bar", "柱状图", "Bar"),
    ("chart.kind.line", "折线图", "Line"),
    ("chart.kind.area", "面积图", "Area"),
    ("chart.kind.scatter", "散点图", "Scatter"),
    ("chart.kind.pie", "饼图", "Pie"),
    ("chart.kind.stacked", "堆叠柱状图", "Stacked"),
    ("chart.kind.heatmap", "热力图", "Heatmap"),
    ("chart.kind.histogram", "直方图", "Histogram"),
    ("chart.kind.map", "地图", "Map"),
    ("chart.title.split", "{}（按 {}，以 {} 拆分）", "{} by {}, split by {}"),
    ("chart.pick.x", "X：{}", "X: {}"),
    ("chart.pick.y", "Y：{}", "Y: {}"),
    ("chart.pick.split", "拆分：{}", "Split: {}"),
    ("chart.pick.auto", "自动", "Auto"),
    ("chart.pick.auto_y", "全部数值列", "Every numeric column"),
    ("chart.pick.none", "无", "None"),
    ("chart.pick.count", "行数", "Row count"),
    ("chart.pick.grouping", "正在用 DuckDB 分组…", "Grouping in DuckDB…"),
    ("chart.agg.sum", "求和", "Sum"),
    ("chart.agg.avg", "平均", "Average"),
    ("chart.agg.min", "最小值", "Min"),
    ("chart.agg.max", "最大值", "Max"),
    ("chart.copy_dash", "复制为 .dash", "Copy as .dash"),
    ("chart.pie.center_total", "合计", "Total"),
    (
        "chart.copy_dash.tooltip",
        "复制一个 query 块和一个 plot 块，粘贴进仪表盘即可保留这张图",
        "Copy a query block and a plot block; paste them into a dashboard to keep this chart",
    ),
    ("notify.chart.dash_copied", "已复制 .dash 块", "Copied the .dash blocks"),
    ("chart.add_dash", "加到仪表盘", "Add to dashboard"),
    (
        "chart.add_dash.tooltip",
        "把这张图作为 query 块和 plot 块加到一个仪表盘里",
        "Add this chart to a dashboard as a query block and a plot block",
    ),
    ("chart.pie.title", "{} 占比（按 {}）", "Share of {} by {}"),
    ("chart.pie.total", "合计 {}", "{} total"),
    (
        "chart.pie.no_positive",
        "饼图需要正数值，当前第一个数值列没有正数。",
        "A pie needs positive values; the first numeric column has none.",
    ),
    ("chart.histogram.rows", "行数", "Rows"),
    ("chart.total", "合计", "Total"),
    (
        "chart.histogram.skipped",
        "{} 行没有数值，未计入",
        "{} rows without a number left out",
    ),
    (
        "chart.histogram.not_numeric",
        "直方图按数值分段计数，{} ({}) 不是数值列",
        "A histogram counts rows per range of a number; {} ({}) is not one",
    ),
    (
        "chart.pie.notice.skipped",
        "{} 行为零、负数或空值，未计入",
        "{} rows with zero, negative or missing values left out",
    ),

    // ── src/workspace/ui/geo.rs ───────────────────────────────────────────────────
    ("chart.map.title", "地图（{} / {}）", "Map of {} / {}"),
    ("chart.map.colored_by", "按 {} 着色", "Colored by {}"),
    ("chart.map.sized_by", "按 {} 定大小", "Sized by {}"),
    (
        "chart.map.notice.unsized",
        "{} 个点没有可用的大小值，按最小绘制",
        "{} points have no usable size value; drawn smallest",
    ),
    ("chart.map.other", "其他", "Other"),
    ("chart.map.row", "第 {} 行", "Row {}"),
    ("chart.map.no_label", "（结果中没有名称列）", "(no name column in the result)"),
    (
        "chart.map.notice.dropped",
        "{} 行缺少有效经纬度，未绘制",
        "{} rows without valid coordinates not plotted",
    ),
    (
        "chart.map.notice.outside",
        "{} 个远离其他点的点在视图之外",
        "{} points far from the rest lie outside the view",
    ),
    (
        "chart.map.notice.capped",
        "仅绘制前 {} / {} 个点",
        "Plotting the first {} of {} points",
    ),

    // ── src/compute/script.rs ───────────────────────────────────────────────────
    ("script.dot.help.tables", "列出所有表和视图，可用 ILIKE 模式过滤（如 stat%）", "List tables and views, optionally filtered by an ILIKE pattern (e.g. stat%)"),
    ("script.dot.help.schema", "显示表和视图的 CREATE 语句，可用模式过滤", "Show the CREATE statements of tables and views, optionally filtered"),
    ("script.dot.help.databases", "列出已挂载的数据库", "List attached databases"),
    ("script.dot.help.help", "显示本帮助", "Show this help"),
    ("script.dot.unknown", "不支持的点命令 {}。支持：{}", "Unsupported dot command {}. Supported: {}"),
    ("script.dot.no_args", "{} 不接受参数", "{} takes no arguments"),
    ("script.dot.too_many_args", "{} 最多接受一个模式参数", "{} takes at most one pattern"),

    // ── src/storage/duckdb_file.rs ──────────────────────────────────────────────────
    (
        "storage.too_new",
        "这个数据库文件由 DuckDB {} 创建，用的存储格式比 DuckLocal 内置的 DuckDB {} 更新，所以打不开。\n\n用创建它的那个版本的 DuckDB 把它复制成兼容格式，再打开新文件：\n\nATTACH {} AS src (READ_ONLY);\nATTACH 'compat.duckdb' AS dst (STORAGE_VERSION '{}');\nCOPY FROM DATABASE src TO dst;",
        "This database was created by DuckDB {}, in a storage format newer than DuckLocal's built-in DuckDB {} can read.\n\nCopy it into a compatible format with the DuckDB that created it, then open the copy:\n\nATTACH {} AS src (READ_ONLY);\nATTACH 'compat.duckdb' AS dst (STORAGE_VERSION '{}');\nCOPY FROM DATABASE src TO dst;",
    ),
    (
        "storage.too_old",
        "这个数据库文件来自 DuckDB v0.9 或更早的版本，DuckDB {} 已经读不了这种存储格式。\n\n用原来的 DuckDB 版本执行 EXPORT DATABASE 'dir'，再在这里用 IMPORT DATABASE 'dir' 导入。",
        "This database comes from DuckDB v0.9 or earlier, a storage format DuckDB {} no longer reads.\n\nRun EXPORT DATABASE 'dir' with the DuckDB that wrote it, then IMPORT DATABASE 'dir' here.",
    ),
    (
        "storage.sqlite",
        "这是 SQLite 数据库，不是 DuckDB 文件。在窗口里用“打开 ▸ 附加数据库…”读取它，或在查询里运行：\n\nINSTALL sqlite;\nATTACH {} (TYPE sqlite);",
        "This is a SQLite database, not a DuckDB file. Read it with Open ▸ Attach database… in the window, or in a query:\n\nINSTALL sqlite;\nATTACH {} (TYPE sqlite);",
    ),
    (
        "storage.not_duckdb",
        "这个文件不是 DuckDB 数据库文件。CSV、Parquet、JSON、Excel 文件请用“打开数据”作为数据文件附加。",
        "This file is not a DuckDB database. Open CSV, Parquet, JSON or Excel files as data files instead.",
    ),
    (
        "storage.tooltip",
        "存储格式：DuckDB {} 可读",
        "Storage format: readable by DuckDB {}",
    ),
    ("storage.tooltip.created_by", "由 DuckDB {} 创建", "Created by DuckDB {}"),
    // ── src/workspace/ui/status_bar.rs ────────────────────────────────────────────
    ("status_bar.connected", "已连接", "Connected"),
    (
        "status_bar.search_path",
        "当前数据库.schema：不带库名的表名在这里查找，可用 USE 切换",
        "Current database.schema: unqualified names resolve here; switch with USE",
    ),
    ("status_bar.disconnected", "未连接", "Disconnected"),
    ("status_bar.opening", "正在打开数据源…", "Opening data source…"),
    (
        "status_bar.last_query",
        "耗时 {}，{} 行，{} 列",
        "Took {}, {} rows, {} columns",
    ),

    // ── src/workspace/app.rs ──────────────────────────────────────────────────────
    (
        "notify.init_memory.failed",
        "初始化内存数据库失败：{}",
        "Failed to initialize the in-memory database: {}",
    ),
    ("notify.open.failed", "打开数据失败：{}", "Could not open the data: {}"),

    // ── src/compute/db.rs ───────────────────────────────────────────────────────
    ("error.file_not_found", "文件不存在: {}", "File not found: {}"),
    (
        "error.relation_taken",
        "没有打开 {}：当前数据库已有名为 \"{}\" 的表或视图，DuckLocal 不会替换它。先重命名或删除那个表，再打开这个文件。",
        "{} was not opened: the database already has a table or view named \"{}\", which DuckLocal will not replace. Rename or delete that one, then open the file again.",
    ),
    ("error.unsupported_file_type", "不支持的文件类型: {}", "Unsupported file type: {}"),
    (
        "error.excel_empty",
        "Excel 文件中没有可导入的工作表: {}",
        "Workbook has no importable sheets: {}",
    ),
    (
        "error.view_name_derivation",
        "无法从路径推导视图名: {}",
        "Cannot derive a view name from the path: {}",
    ),

    // ── src/storage/s3.rs ───────────────────────────────────────────────────────
    (
        "error.s3.request_failed",
        "S3 请求失败（HTTP {}）：{}",
        "S3 request failed (HTTP {}): {}",
    ),

    (
        "dashboard.not_updated",
        "仪表盘未更新",
        "Dashboard not updated",
    ),
    ("workspace.open_dashboard", "打开仪表盘…", "Open dashboard…"),
    ("dashboard.picker.prompt", "选择 .dash 文件", "Choose a .dash file"),
    (
        "dashboard.picker.not_a_spec",
        "{} 不是 .dash 文件",
        "{} is not a .dash file",
    ),
    (
        "workspace.add_tab.tooltip",
        "新建查询或笔记本",
        "New query or notebook",
    ),
    ("workspace.new_notebook", "新建笔记本", "New notebook"),
    ("workspace.new_dashboard", "新建仪表盘…", "New dashboard…"),
    (
        "dashboard.new.starter",
        "加一个 source（数据从哪来）、一个 query（查什么）和一个 plot（怎么画），仪表盘就有了第一块。",
        "Add a source (where the data is), a query (what to ask) and a plot (how to draw it) for the dashboard's first panel.",
    ),
    ("notebook.export", "导出", "Export"),
    ("notebook.export.html", "HTML（代码和结果）", "HTML (code and results)"),
    ("notebook.export.report", "HTML 报告（只要结果）", "HTML report (results only)"),
    ("notebook.export.ipynb", "Jupyter 笔记本（.ipynb）", "Jupyter notebook (.ipynb)"),
    ("notebook.export.markdown", "Markdown（.md）", "Markdown (.md)"),
    ("notebook.export.affected", "{} 行受影响", "{} rows affected"),
    ("notebook.export.rows", "{} 行", "{} rows"),
    ("notebook.export.rows_more", "前 {} 行", "First {} rows"),
    ("notebook.export.chart", "图表：{}（见 HTML 导出）", "Chart: {} (see the HTML export)"),
    ("notebook.export.dashboard", "仪表盘（见 HTML 导出）", "Dashboard (see the HTML export)"),
    ("workspace.open_notebook", "打开笔记本…", "Open notebook…"),

    // ── src/workspace/ui/notebook.rs ────────────────────────────────────────────────
    ("notebook.untitled", "未命名笔记本", "Untitled notebook"),
    ("notebook.not_saved", "尚未保存", "Not saved yet"),
    ("notebook.picker.prompt", "选择 .sql 笔记本", "Choose a .sql notebook"),
    (
        "notebook.picker.not_a_notebook",
        "{} 不是 .sql 文件",
        "{} is not a .sql file",
    ),
    ("notebook.save.suggested_name", "notebook.sql", "notebook.sql"),
    (
        "notebook.save.tooltip",
        "把单元格保存到 .sql 文件（结果不会保存）",
        "Save the cells to the .sql file (results are not saved)",
    ),
    (
        "notebook.save_failed",
        "无法保存 {}：{}",
        "Could not save {}: {}",
    ),
    (
        "notebook.open_failed",
        "无法打开笔记本 {}：{}",
        "Could not open the notebook {}: {}",
    ),
    (
        "notebook.restore.gone",
        "无法恢复上次打开的笔记本 {}（{}）：文件已不存在",
        "Could not restore notebook {} ({}) from last session: the file is gone",
    ),
    (
        "notebook.run.tooltip",
        "运行选中的单元格",
        "Run the selected cell",
    ),
    ("notebook.run_all", "全部运行", "Run all"),
    (
        "notebook.run_all.tooltip",
        "从上到下运行每个 SQL 单元格，遇到第一个错误时停止",
        "Run every SQL cell top to bottom, stopping at the first error",
    ),
    ("notebook.run_stale", "运行过期单元格（{}）", "Run out-of-date ({})"),
    (
        "notebook.run_stale.tooltip",
        "只运行结果已过期的单元格，以及它们依赖的单元格",
        "Run only the cells whose results are out of date, and the cells they need",
    ),
    (
        "notebook.stop.tooltip",
        "停止正在运行的语句，并取消排队的单元格",
        "Stop the running statement and drop the queued cells",
    ),
    (
        "notebook.add.tooltip",
        "添加单元格（Esc 后按 A 在上方、B 在下方添加）",
        "Add a cell (Esc, then A adds one above, B below)",
    ),
    ("notebook.add.sql_cell", "SQL 单元格", "SQL cell"),
    ("notebook.add.markdown_cell", "Markdown 单元格", "Markdown cell"),
    ("notebook.add.plot_cell", "Plot 单元格", "Plot cell"),
    ("notebook.add.dash_cell", "Dash 单元格", "Dash cell"),
    ("notebook.dash.label", "Dash 单元格", "dash cell"),
    (
        "notebook.cell.dash.empty",
        "双击编写 .dash：source、query、plot、filter 块",
        "Double-click to write .dash: source, query, plot and filter blocks",
    ),
    ("notebook.cell.edit", "编辑", "Edit"),
    (
        "notebook.plot.waiting",
        "运行提供数据的 SQL 单元格，或点击“全部运行”以显示图表",
        "Run the source SQL cell or choose Run all to show this chart",
    ),
    (
        "notebook.plot.data_failed",
        "它所画的 SQL 单元格运行失败",
        "The SQL cell it draws failed",
    ),
    (
        "notebook.plot.no_such_cell",
        "没有名为 {} 的 SQL 单元格：在 SQL 单元格的标记行写 name={}",
        "No SQL cell is named {}: write name={} on a SQL cell's marker line",
    ),
    (
        "notebook.plot.no_cell_above",
        "上方没有 SQL 单元格可画：把它移到一个 SQL 单元格下面，或用 data = 名称 指定",
        "No SQL cell above to draw: move it under one, or name one with data = NAME",
    ),
    (
        "notebook.plot.bad_data",
        "data = {} 不是单元格名称：名称由字母、数字和下划线组成",
        "data = {} is not a cell name: a name is letters, digits and underscores",
    ),
    ("notebook.plot.at_line", "第 {} 行：{}", "Line {}: {}"),
    (
        "notebook.plot.table",
        "表格已经显示在 SQL 单元格下方；请选择一种图表类型",
        "The SQL cell already shows its rows as a table; pick a chart type",
    ),
    (
        "notebook.plot.empty",
        "写下这个图的属性，例如 type = \"bar\"、x = \"列\"、y = \"列\"",
        "Write the plot's attributes, such as type = \"bar\", x = \"column\", y = \"column\"",
    ),
    (
        "notebook.cell.markdown.empty",
        "双击编辑 Markdown",
        "Double-click to write Markdown",
    ),
    (
        "notebook.cell.run.tooltip",
        "运行此单元格（⌘↵ / Ctrl+↵；⇧↵ 运行并跳到下一个；⌥↵ / Alt+↵ 运行并在下方新建）",
        "Run this cell (⌘↵ / Ctrl+↵; ⇧↵ runs and moves on; ⌥↵ / Alt+↵ runs and adds a cell below)",
    ),
    ("notebook.cell.move_up", "上移", "Move up"),
    ("notebook.cell.move_down", "下移", "Move down"),
    ("notebook.cell.delete", "删除单元格", "Delete cell"),

    // ── src/workspace/spec/view.rs ──────────────────────────────────────────────────
    ("dashboard.share.tooltip", "导出", "Export"),
    ("dashboard.share.html", "HTML", "HTML"),
    ("dashboard.export_html.done", "已导出到 {}", "Exported to {}."),
    ("dashboard.export_html.failed", "导出失败：{}", "Export failed: {}"),
    (
        "dashboard.export_html.not_ready",
        "仪表盘还没跑完或有错误，暂时不能导出。",
        "The dashboard has not finished running or has errors; nothing to export yet.",
    ),
    (
        "dashboard.export_html.as_table",
        "这类图表在 HTML 中以数据表展示。",
        "This plot is shown as its data in the HTML export.",
    ),
    (
        "dashboard.export_html.rows_cut",
        "只列出了前 {} 行。",
        "Only the first {} rows are listed.",
    ),
    ("dashboard.export_html.empty", "没有可画的数据。", "No data to draw."),
    (
        "dashboard.reload.tooltip",
        "重新读取 spec 文件，并重跑它的所有查询",
        "Re-read the spec file and re-run its queries",
    ),
    ("dashboard.updated.just_now", "刚刚更新", "Updated just now"),
    ("dashboard.updated.minutes", "{} 分钟前更新", "Updated {} min ago"),
    ("dashboard.updated.hours", "{} 小时前更新", "Updated {} h ago"),
    ("dashboard.updated.tooltip", "数据读取于 {}", "Data read at {}"),
    (
        "dashboard.source.back",
        "返回仪表盘",
        "Back to dashboard",
    ),
    (
        "dashboard.source.tooltip",
        "阅读这个 dashboard 的 .dash 源码",
        "Read this dashboard's .dash source",
    ),
    (
        "dashboard.source.unreadable",
        "无法读取 {}：{}",
        "Could not read {}: {}",
    ),
    (
        "dashboard.spec_failed",
        "仪表盘 spec 无法加载",
        "The dashboard spec could not be loaded",
    ),
    (
        "dashboard.plot_failed",
        "这个图没有画出来",
        "This plot could not be drawn",
    ),
    (
        "dashboard.query_missing",
        "plot 引用的查询 {} 不存在",
        "The query {} a plot references does not exist",
    ),
    (
        "dashboard.query_not_rows",
        "查询 {} 没有返回结果集，无法绘图",
        "Query {} returned no result set to plot",
    ),
    (
        "dashboard.invalid_plot",
        "这个 plot 没有声明 y 列，无法绘制。",
        "This plot declares no y column to draw.",
    ),
    (
        "dashboard.missing_column_named",
        "查询结果中没有列 {}。可用的列：{}",
        "The query result has no column {}. Available columns: {}",
    ),
    (
        "dashboard.map_no_coordinates",
        "地图需要经纬度列：请用 lat 和 lng 指定。查询返回的列：{}",
        "A map needs coordinate columns: name them with lat and lng. The query returns: {}",
    ),
    (
        "dashboard.card.first_row",
        "显示的是 {} 行中的第一行",
        "Showing the first of {} rows",
    ),
    (
        "dashboard.card.no_rows",
        "查询没有返回行",
        "The query returned no rows",
    ),
    (
        "dashboard.empty",
        "这个 spec 没有声明任何 plot 块。",
        "This spec declares no plot blocks.",
    ),
    (
        "dashboard.restore.gone",
        "无法恢复上次打开的仪表盘 {}（{}）：文件已不存在",
        "Could not restore dashboard {} ({}) from last session: the file is gone",
    ),
    (
        "dashboard.save",
        "保存",
        "Save",
    ),
    (
        "dashboard.save.tooltip",
        "把修改写回 .dash 文件并重跑",
        "Write changes back to the .dash file and re-run",
    ),
    (
        "dashboard.save_failed",
        "保存 {} 失败：{}",
        "Could not save {}: {}",
    ),
    (
        "dashboard.conflict",
        "文件在磁盘上已被修改",
        "The file changed on disk",
    ),
    ("proposal.banner", "{} 提议修改这个仪表盘", "{} proposes a change to this dashboard"),
    ("proposal.review", "审阅", "Review"),
    ("proposal.title", "审阅提议的修改", "Review the proposed change"),
    ("proposal.back", "返回仪表盘", "Back to the dashboard"),
    ("proposal.apply", "应用", "Apply"),
    ("proposal.reject", "拒绝", "Reject"),
    (
        "proposal.apply_anyway",
        "检查未通过，仍然应用",
        "Apply even though the checks failed",
    ),
    ("proposal.checking", "正在检查提议的仪表盘…", "Checking the proposed dashboard…"),
    ("proposal.check.passed", "检查通过", "Checks passed"),
    ("proposal.check.failed", "检查未通过", "Checks failed"),
    (
        "proposal.check.unresolved",
        "未检查（查询的表这里没有）：{}",
        "Not checked, because they read tables not available here: {}",
    ),
    ("proposal.check.empty", "没有返回任何行：{}", "Returned no rows: {}"),
    ("proposal.check.truncated", "结果被行数上限截断：{}", "Cut off by the row budget: {}"),
    (
        "proposal.stale",
        "提议之后这个文件又改过了，不能再应用。请让 Agent 基于当前内容重新提议。",
        "The file has changed since this was proposed, so it can no longer be applied. Ask the agent to propose again from what it says now.",
    ),
    (
        "proposal.dirty",
        "你有未保存的修改。先保存或撤销，才能应用提议。",
        "You have unsaved edits. Save or discard them before applying this.",
    ),
    (
        "proposal.replaced",
        "已有新的提议取代了这一个。",
        "A newer proposal has replaced this one.",
    ),
    ("proposal.applied", "已应用。原来的版本保存在 {}", "Applied. The previous version is in {}"),
    ("proposal.rejected", "已拒绝，仪表盘没有改动。", "Rejected. The dashboard was not changed."),
    ("proposal.failed", "操作失败：{}", "That didn't work: {}"),
    ("proposal.unreadable", "无法读取提议：{}", "Cannot read the proposal: {}"),
    ("dashboard.filter.label", "筛选", "Filtered by"),
    ("dashboard.filter.clear", "清除此筛选。重新打开仪表盘会清除所有筛选选择。", "Clear this filter. Reopening the dashboard clears all selections."),
    ("dashboard.filter.clear_all", "全部清除", "Clear all"),
    ("dashboard.typed.placeholder.time", "如 last 30 days、2026-Q3", "e.g. last 30 days, 2026-Q3"),
    ("dashboard.typed.placeholder.string", "如 web, app%, -test", "e.g. web, app%, -test"),
    ("dashboard.typed.placeholder.number", "如 >= 10 and < 100", "e.g. >= 10 and < 100"),
    ("dashboard.typed.press_enter", "按回车应用", "Press Enter to apply"),
    (
        "dashboard.timezone",
        "带时区的时间按 {} 显示",
        "Times with a zone are shown in {}",
    ),
    ("timeline.after", "距上一事件 {}", "{} after the previous event"),
    ("timeline.offset", "+{}", "+{}"),
    (
        "timeline.skipped",
        "{} 行的时间无法识别，未绘制",
        "{} rows have a time that can't be read and are not drawn",
    ),
    (
        "shape.skipped",
        "{} 行的几何无法读取（需要 GEOMETRY、WKT 文本或数值 x/y），未画出",
        "{} rows have no geometry it can read (a GEOMETRY, WKT text, or numeric x and y), left out",
    ),
    (
        "shape.capped",
        "行数过多，只画前 {} 行（共 {} 行）",
        "Too many rows: the first {} of {} drawn",
    ),
    (
        "shape.facets_left_out",
        "最多 {} 个分面，另有 {} 个未画出",
        "At most {} facets: {} more left out",
    ),
    ("shape.row", "第 {} 行", "Row {}"),
    ("shape.colored_by", "按 {} 着色", "Coloured by {}"),
    (
        "timeline.thinned",
        "事件过多，按时间均匀显示 {} 个（共 {} 个）",
        "Too many events: {} of {} shown, evenly over the time",
    ),
    ("dashboard.sql.show_tooltip", "查看这张图的 SQL", "Show this plot's SQL"),
    ("dashboard.sql.hide_tooltip", "回到图表", "Back to the plot"),
    ("dashboard.maximize.tooltip", "放大这张图", "Enlarge this plot"),
    (
        "dashboard.move.tooltip",
        "拖动可移动这张图；拖右下角可调整大小",
        "Drag to move this plot; drag its bottom-right corner to resize it",
    ),
    (
        "dashboard.layout.unwritten",
        "布局没能写进源码：{}",
        "Couldn't write the layout into the source: {}",
    ),
    (
        "dashboard.restore_plot.tooltip",
        "放回仪表盘（Esc）",
        "Back to the dashboard (Esc)",
    ),
    ("dashboard.sql.copy", "复制", "Copy"),
    ("dashboard.sql.open", "在查询页打开", "Open in a query tab"),
    ("dashboard.sql.notebook", "在笔记本中打开", "Open in a notebook"),
    (
        "dashboard.sql.notebook_tooltip",
        "把这张图的 SQL 和图表作为单元格加到笔记本末尾，并运行",
        "Add this plot's SQL and chart to the end of a notebook as cells, and run them",
    ),
    ("destination.new_notebook", "新建笔记本", "New notebook"),
    ("destination.new_dashboard", "新建仪表盘…", "New dashboard…"),
    ("dashboard.new.suggested_name", "dashboard.dash", "dashboard.dash"),
    (
        "notify.dash_blocks_added",
        "已加到仪表盘源码末尾，保存（⌘S / Ctrl+S）后显示",
        "Added to the end of the dashboard's source. Save (⌘S / Ctrl+S) to draw it",
    ),
    ("dashboard.table.copy_cell", "复制单元格", "Copy cell"),
    ("dashboard.table.copy_row", "复制整行", "Copy row"),
    ("dashboard.table.copy_column", "复制整列", "Copy column"),
    (
        "dashboard.comments.show_tooltip",
        "评论这张图，交给 Agent 审阅修改",
        "Comment on this plot for an agent to review",
    ),
    ("dashboard.comments.placeholder", "写下要改的地方…", "What should change?"),
    ("dashboard.comments.send", "评论", "Comment"),
    ("dashboard.comments.reply", "回复", "Reply"),
    ("dashboard.comments.resolve", "解决", "Resolve"),
    ("dashboard.comments.reopen", "重新打开", "Reopen"),
    ("dashboard.comments.resolved", "已解决", "Resolved"),
    ("dashboard.comments.cancel", "取消", "Cancel"),
    ("dashboard.comments.replying", "回复 {}", "Replying to {}"),
    ("dashboard.comments.shortcut", "Ctrl/⌘ + Enter 发送", "Ctrl/⌘ + Enter to send"),
    ("dashboard.comments.you", "你", "You"),
    ("dashboard.comments.agent", "Agent", "Agent"),
    (
        "dashboard.conflict.hint",
        "你的修改尚未保存；保存会覆盖磁盘上的改动。",
        "You have unsaved edits; saving overwrites the changes on disk.",
    ),
    (
        "dashboard.close_unsaved.title",
        "未保存的修改",
        "Unsaved changes",
    ),
    (
        "dashboard.close_unsaved.body",
        "“{}”有未保存的修改，关闭前要先保存吗？",
        "\"{}\" has unsaved changes. Save before closing?",
    ),
    (
        "dashboard.close_unsaved.save_close",
        "保存并关闭",
        "Save & close",
    ),
    (
        "dashboard.close_unsaved.discard",
        "不保存",
        "Don't save",
    ),
];

#[cfg(test)]
mod tests {
    use super::{format_template, join_in, translate, Language};

    #[test]
    fn a_sentence_follows_a_full_stop_not_a_comma() {
        assert_eq!(
            join_in(Language::En, "trips by payment", "Click to filter"),
            "trips by payment. Click to filter"
        );
        assert_eq!(
            join_in(Language::En, "Showing 5 of 9.", "more"),
            "Showing 5 of 9, more"
        );
        assert_eq!(
            join_in(Language::Zh, "按支付方式", "点击可筛选"),
            "按支付方式，点击可筛选"
        );
    }

    #[test]
    fn language_codes_roundtrip() {
        assert_eq!(Language::from_code("zh"), Language::Zh);
        assert_eq!(Language::from_code("en"), Language::En);
        assert_eq!(Language::from_code("fr"), Language::Zh);
        assert_eq!(Language::Zh.code(), "zh");
        assert_eq!(Language::En.code(), "en");
    }

    #[test]
    fn translate_falls_back_to_zh_then_key() {
        assert_eq!(translate(Language::En, "sidebar.tab.schema"), "Schema");
        assert_eq!(translate(Language::Zh, "sidebar.tab.schema"), "表结构");
        assert_eq!(translate(Language::En, "no.such.key"), "no.such.key");
    }

    #[test]
    fn every_key_has_both_locales_and_no_duplicates() {
        let mut seen = std::collections::HashSet::new();
        for (key, zh, en) in super::STRINGS {
            assert!(seen.insert(key), "duplicate key: {key}");
            assert!(!zh.is_empty(), "empty zh for {key}");
            assert!(!en.is_empty(), "empty en for {key}");
        }
    }

    #[test]
    fn a_dashboard_has_one_name() {
        for (key, zh, _) in super::STRINGS {
            for other in ["看板", "仪表板"] {
                assert!(!zh.contains(other), "{key}: write 仪表盘, not {other}");
            }
        }
    }

    #[test]
    fn format_template_substitutes_sequentially() {
        assert_eq!(
            format_template("{} rows · {} cols", &["3", "2"]),
            "3 rows · 2 cols"
        );
        // Leftover placeholders stay; extra args are ignored.
        assert_eq!(format_template("{} {}", &["a"]), "a {}");
        assert_eq!(format_template("{}", &["a", "b"]), "a");
        assert_eq!(
            format_template("no placeholders", &["a"]),
            "no placeholders"
        );
    }
}
