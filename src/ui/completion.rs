//! SQL code completion for the query editor (`CompletionProvider`).

use std::collections::HashSet;
use std::rc::Rc;

use anyhow::Result;
use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt};
use gpui_kit::{App, Entity, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    TextEdit,
};

use crate::schema::DatabaseInfo;
use crate::state::AppState;

const MAX_CATALOG_ITEMS: usize = 35;
const MAX_FUNCTION_ITEMS: usize = 10;
const MAX_KEYWORD_ITEMS: usize = 5;
const MAX_ITEMS: usize = MAX_CATALOG_ITEMS + MAX_FUNCTION_ITEMS + MAX_KEYWORD_ITEMS;
const MAX_PREFIX_SCAN: usize = 64;

const KEYWORDS: &str = "\
SELECT,FROM,WHERE,GROUP BY,ORDER BY,LIMIT,OFFSET,JOIN,LEFT JOIN,RIGHT JOIN,\
INNER JOIN,FULL OUTER JOIN,CROSS JOIN,ON,AS,AND,OR,NOT,NULL,IN,IS,LIKE,ILIKE,\
BETWEEN,CASE,WHEN,THEN,ELSE,END,DISTINCT,UNION,UNION ALL,INSERT INTO,VALUES,\
UPDATE,SET,DELETE FROM,CREATE TABLE,CREATE VIEW,CREATE OR REPLACE VIEW,\
DROP TABLE,ALTER TABLE,HAVING,EXISTS,CAST,ASC,DESC,WITH,COPY,ATTACH,DETACH,\
USE,DESCRIBE,SHOW TABLES,EXPLAIN,PRAGMA,SUMMARIZE,PIVOT,UNPIVOT,QUALIFY,OVER,\
PARTITION BY,RETURNING,PRIMARY KEY,DEFAULT,BEGIN TRANSACTION,COMMIT,ROLLBACK,\
INTERVAL,DATE,TIMESTAMP,BOOLEAN,INTEGER,BIGINT,DOUBLE,DECIMAL,VARCHAR,BLOB,\
UUID,JSON";

const FUNCTIONS: &str = "\
count sum avg min max round abs ceil floor coalesce nullif ifnull upper lower \
length trim replace substring concat concat_ws split_part regexp_matches \
regexp_replace starts_with ends_with contains left right lpad rpad repeat \
reverse md5 hash now current_date current_timestamp date_trunc date_part \
extract epoch strftime strptime date_diff date_add last_day monthname dayname \
year month day hour minute second string_agg list bool_and bool_or median \
quantile mode stddev variance first last arg_max arg_min approx_count_distinct \
histogram row_number rank dense_rank ntile lag lead first_value last_value \
cume_dist percent_rank power sqrt exp ln log10 pi random greatest least \
read_parquet read_csv read_csv_auto read_json parquet_scan typeof try_cast \
version gen_random_uuid unnest range generate_series struct_pack struct_extract \
list_value list_extract json_extract json_extract_string map_extract";

pub struct SqlCompletionProvider {
    state: Entity<AppState>,
}

impl SqlCompletionProvider {
    pub fn new(state: Entity<AppState>) -> Rc<Self> {
        Rc::new(Self { state })
    }
}

pub struct CandidateName {
    name: String,
    lower: String,
    source: CandidateSource,
}

enum CandidateSource {
    Table { schema: String, database: String },
    Column { data_type: String, table: String },
    Function,
    Keyword,
}

pub fn collect_candidates(catalog: &[DatabaseInfo], prefix_lower: &str) -> Vec<CandidateName> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();

    'catalog: for database in catalog {
        for table in &database.tables {
            push_match(
                &mut names,
                &mut seen,
                prefix_lower,
                MAX_CATALOG_ITEMS,
                &table.name,
                || CandidateSource::Table {
                    schema: table.schema.clone(),
                    database: database.name.clone(),
                },
            );
            for column in &table.columns {
                push_match(
                    &mut names,
                    &mut seen,
                    prefix_lower,
                    MAX_CATALOG_ITEMS,
                    &column.name,
                    || CandidateSource::Column {
                        data_type: column.data_type.clone(),
                        table: table.name.clone(),
                    },
                );
            }
            if names.len() >= MAX_CATALOG_ITEMS {
                break 'catalog;
            }
        }
    }

    let fn_cap = names.len() + MAX_FUNCTION_ITEMS;
    for func in FUNCTIONS.split_ascii_whitespace() {
        push_match(&mut names, &mut seen, prefix_lower, fn_cap, func, || {
            CandidateSource::Function
        });
    }
    let kw_cap = names.len() + MAX_KEYWORD_ITEMS;
    for kw in KEYWORDS.split(',') {
        push_match(&mut names, &mut seen, prefix_lower, kw_cap, kw, || {
            CandidateSource::Keyword
        });
    }

    debug_assert!(names.len() <= MAX_ITEMS);
    names
}

fn push_match(
    names: &mut Vec<CandidateName>,
    seen: &mut HashSet<String>,
    prefix_lower: &str,
    cap: usize,
    name: &str,
    source: impl FnOnce() -> CandidateSource,
) {
    if names.len() >= cap || !starts_with_ignore_case(name, prefix_lower) {
        return;
    }
    let lower = name.to_lowercase();
    if seen.insert(lower.clone()) {
        names.push(CandidateName {
            name: name.to_string(),
            lower,
            source: source(),
        });
    }
}

pub(crate) fn starts_with_ignore_case(name: &str, prefix_lower: &str) -> bool {
    if name.is_ascii() && prefix_lower.is_ascii() {
        name.len() >= prefix_lower.len()
            && name.as_bytes()[..prefix_lower.len()].eq_ignore_ascii_case(prefix_lower.as_bytes())
    } else {
        name.to_lowercase().starts_with(prefix_lower)
    }
}

pub(crate) fn relative_table_name(
    path: Option<&crate::script::SearchPath>,
    database: &str,
    schema: &str,
    name: &str,
) -> String {
    let name = identifier_insert(name);
    match path {
        Some(p) if p.database == database && p.schema == schema => name,
        Some(p) if p.database == database => format!("{}.{name}", identifier_insert(schema)),
        _ => format!(
            "{}.{}.{name}",
            identifier_insert(database),
            identifier_insert(schema)
        ),
    }
}

pub(crate) fn identifier_insert(name: &str) -> String {
    let bare_safe = name
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if bare_safe && !crate::cli::is_reserved_keyword(name) {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

fn identifier_prefix_before(text: &Rope, offset: usize) -> Option<(usize, usize, String)> {
    let mut end = offset.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    let (mut start, mut scanned, mut chars) = (end, 0, text.chars_at(end));
    while scanned < MAX_PREFIX_SCAN {
        match chars.prev() {
            Some(c) if c.is_alphanumeric() || c == '_' => {
                start -= c.len_utf8();
                scanned += 1;
            }
            _ => break,
        }
    }
    (start != end).then(|| (start, end, text.slice(start..end).to_string()))
}

impl CompletionProvider for SqlCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let Some((start, end, prefix)) = identifier_prefix_before(text, offset) else {
            return Task::ready(Ok(CompletionResponse::Array(vec![])));
        };
        let state = self.state.read(cx);
        let names = collect_candidates(&state.catalog, &prefix.to_lowercase());
        let search_path = state.search_path.clone();
        let replace_range = lsp_types::Range {
            start: text.offset_to_position(start),
            end: text.offset_to_position(end),
        };

        let items = names
            .into_iter()
            .map(|c| {
                let (kind, detail, group, insert) = match &c.source {
                    CandidateSource::Table { schema, database } => (
                        CompletionItemKind::STRUCT,
                        Some(format!("{database}.{schema}")),
                        1,
                        match &search_path {
                            Some(_) => {
                                relative_table_name(search_path.as_ref(), database, schema, &c.name)
                            }
                            None => identifier_insert(&c.name),
                        },
                    ),
                    CandidateSource::Column { data_type, table } => (
                        CompletionItemKind::FIELD,
                        Some(format!("{data_type}{}{table}", crate::i18n::sep())),
                        2,
                        identifier_insert(&c.name),
                    ),
                    CandidateSource::Function => (
                        CompletionItemKind::FUNCTION,
                        None,
                        3,
                        format!("{}(", c.name),
                    ),
                    CandidateSource::Keyword => {
                        (CompletionItemKind::KEYWORD, None, 4, c.name.clone())
                    }
                };
                CompletionItem {
                    label: c.name,
                    kind: Some(kind),
                    detail,
                    sort_text: Some(format!("{group}{}", c.lower)),
                    text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                        range: replace_range,
                        new_text: insert,
                    })),
                    ..Default::default()
                }
            })
            .collect();

        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        new_text
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    }
}

#[cfg(test)]
mod tests {
    use super::{
        collect_candidates, identifier_insert, identifier_prefix_before, CandidateSource,
        MAX_CATALOG_ITEMS, MAX_ITEMS, MAX_PREFIX_SCAN,
    };
    use crate::schema::{ColumnInfo, DatabaseInfo, NodeKind, TableInfo};
    use gpui_kit::component::input::Rope;

    fn catalog(table_count: usize) -> Vec<DatabaseInfo> {
        Vec::from([DatabaseInfo {
            name: "memory".into(),
            path: None,
            kind: "duckdb".into(),
            read_only: false,
            tables: (0..table_count)
                .map(|ix| TableInfo {
                    database: "memory".into(),
                    schema: "main".into(),
                    name: format!("orders_{ix}"),
                    kind: NodeKind::Table,
                    estimated_rows: None,
                    columns: Vec::from([ColumnInfo {
                        name: format!("amount_{ix}"),
                        data_type: "DOUBLE".into(),
                    }]),
                })
                .collect(),
        }])
    }

    #[test]
    fn candidates_match_prefix_case_insensitively() {
        let names: Vec<String> = collect_candidates(&catalog(2), "ord")
            .into_iter()
            .map(|c| c.name)
            .collect();
        // Catalog names first, then the statics that also match the prefix.
        assert_eq!(names, ["orders_0", "orders_1", "ORDER BY"]);

        // An uppercase prefix reaches the same lowercase catalog names.
        let upper: Vec<String> = collect_candidates(&catalog(1), "ORD")
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(upper, ["orders_0", "ORDER BY"]);
    }

    #[test]
    fn candidates_offer_catalog_before_keywords() {
        let found = collect_candidates(&catalog(1), "s");
        // "orders_0" does not start with "s", so only statics match here.
        assert!(found.iter().all(|c| matches!(
            c.source,
            CandidateSource::Function | CandidateSource::Keyword
        )));
        // Functions rank ahead of keywords.
        let first_keyword = found
            .iter()
            .position(|c| matches!(c.source, CandidateSource::Keyword));
        let last_function = found
            .iter()
            .rposition(|c| matches!(c.source, CandidateSource::Function));
        if let (Some(first_keyword), Some(last_function)) = (first_keyword, last_function) {
            assert!(last_function < first_keyword);
        }
    }

    #[test]
    fn candidates_are_capped_and_deduplicated() {
        // A wide catalog must not be walked into a menu larger than its share
        // of the cap; nothing static starts with "orders".
        let found = collect_candidates(&catalog(5_000), "orders");
        assert_eq!(found.len(), MAX_CATALOG_ITEMS);

        let mut names: Vec<&str> = found.iter().map(|c| c.name.as_str()).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "candidate names must be unique");
    }

    #[test]
    fn statics_keep_a_floor_when_the_catalog_fills_up() {
        // The catalog alone could fill the whole menu; functions and keywords
        // that match must still be offered on top of the catalog's share.
        let found = collect_candidates(&catalog(5_000), "ord");
        assert!(found.len() <= MAX_ITEMS);
        let catalog_count = found
            .iter()
            .filter(|c| {
                matches!(
                    c.source,
                    CandidateSource::Table { .. } | CandidateSource::Column { .. }
                )
            })
            .count();
        assert_eq!(catalog_count, MAX_CATALOG_ITEMS);
        assert!(
            found
                .iter()
                .any(|c| matches!(c.source, CandidateSource::Keyword) && c.name == "ORDER BY"),
            "ORDER BY must be offered even when the catalog is full"
        );

        // Same for functions: "sum" collides with nothing in this catalog.
        let found = collect_candidates(&catalog(5_000), "s");
        assert!(found
            .iter()
            .any(|c| matches!(c.source, CandidateSource::Function) && c.name == "sum"),);
    }

    #[test]
    fn plain_identifiers_stay_bare() {
        assert_eq!(identifier_insert("orders"), "orders");
        assert_eq!(identifier_insert("_dim_1"), "_dim_1");
    }

    #[test]
    fn special_identifiers_get_double_quoted() {
        assert_eq!(
            identifier_insert("amount-2026-08-12_2026-09-10"),
            "\"amount-2026-08-12_2026-09-10\""
        );
        assert_eq!(identifier_insert("2026logs"), "\"2026logs\"");
        assert_eq!(identifier_insert("my table"), "\"my table\"");
        assert_eq!(identifier_insert("数码配件"), "\"数码配件\"");
        assert_eq!(identifier_insert("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn prefix_scan_at_offset_zero_does_not_underflow() {
        let rope = Rope::from("SELECT 1");
        assert_eq!(identifier_prefix_before(&rope, 0), None);
        assert_eq!(identifier_prefix_before(&Rope::from(""), 0), None);
        assert_eq!(identifier_prefix_before(&Rope::from("数码配件"), 0), None);
    }

    #[test]
    fn prefix_scan_handles_ascii_and_cjk_identifiers() {
        let ascii = Rope::from("SELECT ord");
        assert_eq!(
            identifier_prefix_before(&ascii, ascii.len()),
            Some((7, 10, "ord".to_string()))
        );

        let cjk = Rope::from("SELECT 数码配件");
        assert_eq!(
            identifier_prefix_before(&cjk, cjk.len()),
            Some((7, cjk.len(), "数码配件".to_string()))
        );

        // CJK starting at byte 0.
        let at_start = Rope::from("数码_1");
        assert_eq!(
            identifier_prefix_before(&at_start, at_start.len()),
            Some((0, at_start.len(), "数码_1".to_string()))
        );

        // Non-char boundary offset snaps safely without panicking.
        let mid = identifier_prefix_before(&at_start, 4);
        assert_eq!(mid, Some((0, 3, "数".to_string())));

        // Long prefix stops at MAX_PREFIX_SCAN characters.
        let long: String = std::iter::repeat_n('数', MAX_PREFIX_SCAN + 5).collect();
        let long_rope = Rope::from(long.as_str());
        let (start, end, prefix) = identifier_prefix_before(&long_rope, long_rope.len()).unwrap();
        assert_eq!(end, long_rope.len());
        assert_eq!(prefix.chars().count(), MAX_PREFIX_SCAN);
        assert_eq!(start, 5 * '数'.len_utf8());
    }
}
