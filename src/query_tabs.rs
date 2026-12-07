//! Open query tabs persistence across launches (title + SQL, without results).

use serde::{Deserialize, Serialize};

pub const SETTING: &str = "query_tabs";

/// Persisted JSON fields — keep names stable for backward compatibility.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryTabState {
    pub title: String,
    pub sql: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryTabs {
    pub tabs: Vec<QueryTabState>,
    pub active: Option<usize>,
}

pub fn remember(tabs: &QueryTabs) {
    crate::history::set_json_setting(SETTING, tabs, "the open query tabs");
}

pub fn restore() -> QueryTabs {
    normalize(crate::history::get_json_setting(
        SETTING,
        "the open query tabs",
    ))
}

fn normalize(mut tabs: QueryTabs) -> QueryTabs {
    tabs.active = tabs.active.filter(|&ix| ix < tabs.tabs.len());
    tabs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remembered_set_reads_back_and_drops_an_active_tab_past_the_end() {
        let tabs = QueryTabs {
            tabs: vec![
                QueryTabState {
                    title: "Revenue".into(),
                    sql: "SELECT 1".into(),
                },
                QueryTabState {
                    title: "Query 2".into(),
                    sql: String::new(),
                },
            ],
            active: Some(1),
        };
        assert_eq!(
            normalize(serde_json::from_str(&serde_json::to_string(&tabs).unwrap()).unwrap()),
            tabs
        );

        let past_the_end = QueryTabs {
            active: Some(5),
            ..tabs
        };
        assert_eq!(normalize(past_the_end).active, None);
    }
}
