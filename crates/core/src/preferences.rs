use std::collections::BTreeMap;

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::{Error, Result, Store};

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct ConnectionLabel {
    group: String,
    environment: String,
    favorite: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GrantTemplate {
    name: String,
    duration_seconds: Option<u32>,
    page_limit: u32,
    page_kib: u32,
    timeout_seconds: u32,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Preferences {
    pub silent_auto_start: bool,
    pub close_behavior: String,
    pub minimize_to_tray: bool,
    pub always_show_tray_icon: bool,
    pub background_reminder: bool,
    theme: String,
    density: String,
    font_size: u8,
    ui_font_size: u8,
    wrap_lines: bool,
    tab_size: u8,
    reduce_motion: bool,
    read_only_default: bool,
    remember_recent: bool,
    sidebar_width: u16,
    sidebar_open: bool,
    results_size: u8,
    recent: Vec<String>,
    labels: BTreeMap<String, ConnectionLabel>,
    grant_templates: Vec<GrantTemplate>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            silent_auto_start: false,
            close_behavior: "exit".into(),
            minimize_to_tray: false,
            always_show_tray_icon: false,
            background_reminder: true,
            theme: "system".into(),
            density: "compact".into(),
            font_size: 14,
            ui_font_size: 14,
            tab_size: 2,
            wrap_lines: false,
            reduce_motion: false,
            read_only_default: false,
            remember_recent: true,
            sidebar_width: 248,
            sidebar_open: true,
            results_size: 45,
            recent: Vec::new(),
            labels: BTreeMap::new(),
            grant_templates: Vec::new(),
        }
    }
}

impl Preferences {
    fn validate(&self) -> Result<()> {
        let mut names = std::collections::BTreeSet::new();
        for template in &self.grant_templates {
            let name = &template.name;
            if name.is_empty()
                || name.trim() != name
                || name.chars().count() > 40
                || name.chars().any(char::is_control)
                || !names.insert(name.to_lowercase())
                || template.duration_seconds == Some(0)
            {
                return Err(Error::Invalid(
                    "请检查授权模板名称、重复项和有效期。".into(),
                ));
            }
            crate::agent::validate_limits(
                template.page_limit,
                template.page_kib,
                template.timeout_seconds,
            )?;
        }
        if !matches!(self.close_behavior.as_str(), "exit" | "tray" | "ask")
            || !matches!(self.theme.as_str(), "system" | "light" | "dark")
            || !matches!(self.density.as_str(), "compact" | "comfortable")
            || !(12..=22).contains(&self.font_size)
            || !(13..=16).contains(&self.ui_font_size)
            || !matches!(self.tab_size, 2 | 4 | 8)
            || !(172..=420).contains(&self.sidebar_width)
            || !(25..=70).contains(&self.results_size)
            || self.recent.len() > 5
            || (!self.remember_recent && !self.recent.is_empty())
            || self
                .recent
                .iter()
                .chain(self.labels.keys())
                .any(|id| uuid::Uuid::parse_str(id).is_err())
            || self.labels.values().any(|entry| {
                entry.group.chars().count() > 40 || entry.environment.chars().count() > 24
            })
        {
            return Err(Error::Invalid(
                "工作台偏好超出支持范围，请检查设置。".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub struct PreferencesSnapshot {
    pub preferences: Preferences,
    pub revision: i64,
}

impl Store {
    pub fn preferences(&self) -> Result<PreferencesSnapshot> {
        let (json, revision): (String, i64) = self.db()?.query_row(
            "SELECT preferences, revision FROM workspace_settings WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let preferences: Preferences = serde_json::from_str(&json)?;
        preferences.validate()?;
        Ok(PreferencesSnapshot {
            preferences,
            revision,
        })
    }

    pub fn save_preferences(&self, preferences: &Preferences, revision: i64) -> Result<i64> {
        preferences.validate()?;
        let count = self.db()?.execute(
            "UPDATE workspace_settings SET preferences = ?, revision = revision + 1 WHERE id = 1 AND revision = ?",
            params![serde_json::to_string(preferences)?, revision],
        )?;
        if count != 1 {
            return Err(Error::Invalid(
                "其他窗口已修改设置，请重新加载后再试。".into(),
            ));
        }
        Ok(revision + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_preferences_upgrade_without_registering_startup() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite3")).unwrap();
        let mut prefs: Preferences = serde_json::from_str(r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(prefs.close_behavior, "exit");
        assert!(prefs.background_reminder);
        assert!(
            !prefs.silent_auto_start && !prefs.minimize_to_tray && !prefs.always_show_tray_icon
        );
        assert!(serde_json::from_str::<Preferences>(r#"{"autoStart":true}"#).is_err());

        prefs.close_behavior = "invalid".into();
        assert!(store.save_preferences(&prefs, 0).is_err());
        prefs.silent_auto_start = true;
        prefs.minimize_to_tray = true;
        prefs.always_show_tray_icon = true;
        prefs.background_reminder = false;
        let mut revision = 0;
        for behavior in ["tray", "ask", "exit"] {
            prefs.close_behavior = behavior.into();
            revision = store.save_preferences(&prefs, revision).unwrap();
            let stored = serde_json::to_value(store.preferences().unwrap().preferences).unwrap();
            assert_eq!(stored["theme"], "dark");
            assert_eq!(stored["closeBehavior"], behavior);
            assert_eq!(stored["silentAutoStart"], true);
            assert_eq!(stored["minimizeToTray"], true);
            assert_eq!(stored["alwaysShowTrayIcon"], true);
            assert_eq!(stored["backgroundReminder"], false);
            assert!(stored.get("autoStart").is_none());
        }
    }

    #[test]
    fn grant_templates_are_limited_preferences_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite3")).unwrap();
        let item = serde_json::json!({"name":"排查","durationSeconds":3600,"pageLimit":10,"pageKib":20,"timeoutSeconds":2});
        let prefs = |items| {
            serde_json::from_value::<Preferences>(serde_json::json!({"grantTemplates":items}))
        };
        let saved = prefs(vec![item.clone()]).unwrap();
        store.save_preferences(&saved, 0).unwrap();
        assert!(store.save_preferences(&saved, 0).is_err());
        let latest = store.preferences().unwrap();
        assert_eq!(latest.preferences.grant_templates[0].page_kib, 20);
        assert!(store.agent_grants().unwrap().is_empty());
        assert!(
            prefs(vec![item.clone(), item.clone()])
                .unwrap()
                .validate()
                .is_err()
        );
        for (field, value) in [
            ("durationSeconds", 0),
            ("pageKib", 257),
            ("timeoutSeconds", 0),
            ("pageLimit", 101),
        ] {
            let mut invalid = item.clone();
            invalid[field] = value.into();
            assert!(prefs(vec![invalid]).unwrap().validate().is_err());
        }
        let mut extra = item;
        extra["objects"] = serde_json::json!([]);
        assert!(prefs(vec![extra]).is_err());
        store
            .save_preferences(&Preferences::default(), latest.revision)
            .unwrap();
        assert!(
            store
                .preferences()
                .unwrap()
                .preferences
                .grant_templates
                .is_empty()
        );
    }

    #[test]
    fn only_desktop_initializes_and_recovers_empty_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v1/workspace.sqlite3");
        assert!(Store::open_for_agent(path.clone()).is_err());
        assert!(!path.exists());
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("BEGIN; PRAGMA application_id = 123; CREATE TABLE partial (id TEXT);")
            .unwrap();
        assert!(Store::open_for_agent(path.clone()).is_err());
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| Store::open(path.clone()).unwrap());
            }
        });
        let store = Store::open_for_agent(path.clone()).unwrap();
        assert!(store.agent_grants().unwrap().is_empty());
        store
            .db()
            .unwrap()
            .execute_batch("PRAGMA user_version = 999")
            .unwrap();
        assert!(Store::open_for_agent(path.clone()).is_err());
        assert!(Store::open(path.clone()).is_err());
        assert_eq!(
            rusqlite::Connection::open(path)
                .unwrap()
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            999
        );
    }

    #[test]
    fn workspace_errors_preserve_unknown_files_and_hide_details() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private-workspace.sqlite3");
        let check = |expected: &str| {
            let before = std::fs::read(&path).unwrap();
            for open in [Store::open, Store::open_for_agent] {
                let Err(error) = open(path.clone()) else {
                    panic!("不应打开陌生或损坏的工作区");
                };
                let text = crate::workspace_open_error(&error);
                assert!(text.contains(expected) && text.contains("保留原文件"));
                assert!(!text.contains("private"));
                assert_eq!(std::fs::read(&path).unwrap(), before);
            }
        };
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE private_data (id TEXT)")
            .unwrap();
        check("无法识别");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("PRAGMA application_id=0x44425350; PRAGMA user_version=1")
            .unwrap();
        check("无法识别");
        std::fs::write(&path, b"private invalid data").unwrap();
        check("损坏");
    }

    #[test]
    fn incomplete_agent_workspace_is_rejected_without_changes() {
        let dir = tempfile::tempdir().unwrap();
        for (index, change) in [
            "DROP TABLE agent_groups",
            "DROP TABLE agent_scope_policies",
            "DROP TABLE agent_write_requests",
            "DROP TABLE agent_write_leases",
            "DROP TRIGGER remove_profile_scope_policy",
            "DROP TRIGGER remove_group_scope_policy",
            "ALTER TABLE profiles DROP COLUMN group_id",
            "ALTER TABLE agent_scope_policies DROP COLUMN parent_revision",
            "ALTER TABLE agent_write_requests DROP COLUMN execution_started_at",
            "ALTER TABLE agent_write_leases DROP COLUMN session",
        ]
        .iter()
        .enumerate()
        {
            let path = dir.path().join(format!("workspace-{index}.sqlite3"));
            let store = Store::open(path.clone()).unwrap();
            store.db().unwrap().execute_batch(change).unwrap();
            let before = std::fs::read(&path).unwrap();
            for open in [Store::open, Store::open_for_agent] {
                let Err(error) = open(path.clone()) else {
                    panic!("工作区结构不完整时仍可打开，{change}");
                };
                assert!(crate::workspace_open_error(&error).contains("无法识别"));
                assert_eq!(std::fs::read(&path).unwrap(), before);
            }
        }
    }

    #[test]
    fn preferences_are_validated_versioned_and_independent_of_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace.sqlite3");
        let store = Store::open(path.clone()).unwrap();
        let mut p = store.preferences().unwrap();
        assert_eq!(p.preferences.ui_font_size, 14);
        p.preferences.ui_font_size = 17;
        assert!(store.save_preferences(&p.preferences, p.revision).is_err());
        p.preferences.ui_font_size = 16;
        assert_eq!(p.preferences.theme, "system");
        p.preferences.theme = "dark".into();
        store.set_query_history_enabled(false).unwrap();
        let revision = store.save_preferences(&p.preferences, p.revision).unwrap();
        assert!(
            store
                .save_preferences(&Preferences::default(), p.revision)
                .is_err()
        );
        p.preferences.font_size = 0;
        assert!(store.save_preferences(&p.preferences, revision).is_err());
        let reopened = Store::open(path).unwrap();
        assert_eq!(reopened.preferences().unwrap().preferences.theme, "dark");
        assert_eq!(reopened.preferences().unwrap().preferences.ui_font_size, 16);
        assert!(!reopened.query_history_enabled().unwrap());
        assert!(serde_json::from_str::<Preferences>(r#"{"token":"x"}"#).is_err());
    }
}
