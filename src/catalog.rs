use crate::discovery::is_session_id;
use crate::language::tr;
use crate::service::{existing_ids, open_database};
use crate::{err, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct CatalogRow {
    pub id: String,
    pub title: String,
}

pub struct SidebarCatalog {
    sessions: PathBuf,
    desktop: PathBuf,
}

struct Entry {
    name: String,
    key: String,
    original: String,
    updated_at: i64,
    value: Value,
}

impl SidebarCatalog {
    pub fn default_profile(sessions: &Path) -> Option<Self> {
        let home = PathBuf::from(std::env::var_os("USERPROFILE")?);
        let default_db = home
            .join(".local/share/opencode/opencode.db")
            .canonicalize()
            .ok()?;
        if sessions.canonicalize().ok()? != default_db {
            return None;
        }
        let desktop =
            PathBuf::from(std::env::var_os("APPDATA")?).join("ai.opencode.desktop/drafts.sqlite");
        Some(Self {
            sessions: default_db,
            desktop,
        })
    }

    pub fn for_database(sessions: &Path) -> Result<Self> {
        Self::default_profile(sessions).ok_or_else(|| {
            err(tr(
                "Очистка ссылок Desktop доступна для стандартного локального профиля OpenCode.",
                "Desktop link cleanup is available for the default local OpenCode profile.",
            ))
        })
    }

    pub fn stale(&self) -> Result<Vec<CatalogRow>> {
        if !self.exists()? {
            return Ok(Vec::new());
        }
        let existing = existing_ids(&self.sessions)?;
        let db = open_database(&self.desktop, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let entries = load_entries(&db)?;
        Ok(candidates(&entries, &existing)
            .into_iter()
            .map(|(id, title)| CatalogRow { id, title })
            .collect())
    }

    pub fn clean(&self, selected: &HashSet<String>) -> Result<usize> {
        if selected.is_empty() || !self.exists()? {
            return Ok(0);
        }
        let mut db = open_database(&self.desktop, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = existing_ids(&self.sessions)?;
        let mut entries = load_entries(&transaction)?;
        let candidates = candidates(&entries, &existing);
        let remove: HashSet<_> = selected
            .iter()
            .filter(|id| candidates.contains_key(*id))
            .map(String::as_str)
            .collect();
        if remove.is_empty() {
            return Ok(0);
        }
        let changes: Vec<_> = entries
            .iter_mut()
            .filter_map(|entry| prune(entry, &remove).then_some(entry))
            .collect();
        let millis = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        write_backup(&self.desktop, &changes, millis)?;
        for entry in changes {
            if entry.value.is_null() {
                transaction.execute(
                    "DELETE FROM state WHERE name = ?1 AND key = ?2",
                    (&entry.name, &entry.key),
                )?;
            } else {
                transaction.execute(
                    "UPDATE state SET value = ?3, updated_at = ?4 WHERE name = ?1 AND key = ?2",
                    (
                        &entry.name,
                        &entry.key,
                        entry.value.to_string(),
                        millis as i64,
                    ),
                )?;
            }
        }
        transaction.commit()?;
        Ok(remove.len())
    }

    fn exists(&self) -> Result<bool> {
        Ok(self.desktop.try_exists()?)
    }

    pub fn clean_projects(&self, ids: &HashSet<String>) -> Result<usize> {
        if ids.is_empty() || !self.exists()? {
            return Ok(0);
        }
        let mut db = open_database(&self.desktop, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored = transaction
            .query_row(
                "SELECT value, updated_at FROM state
                 WHERE name = 'opencode.global.dat' AND key = 'server'",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?;
        let Some((original, updated_at)) = stored else {
            return Ok(0);
        };
        let mut value: Value = serde_json::from_str(&original)?;
        let mut removed = 0;
        let mut changed = false;
        if let Some(scopes) = value["usedProjectIDs"].as_object_mut() {
            for projects in scopes.values_mut() {
                if let Some(projects) = projects.as_array_mut() {
                    let before = projects.len();
                    projects.retain(|id| !id.as_str().is_some_and(|id| ids.contains(id)));
                    removed += before - projects.len();
                    changed |= projects.len() != before;
                }
            }
        }
        if let Some(scopes) = value["lastProjectID"].as_object_mut() {
            let before = scopes.len();
            scopes.retain(|_, id| !id.as_str().is_some_and(|id| ids.contains(id)));
            changed |= scopes.len() != before;
        }
        if !changed {
            return Ok(0);
        }
        let millis = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        let mut entry = Entry {
            name: "opencode.global.dat".to_owned(),
            key: "server".to_owned(),
            original,
            updated_at,
            value,
        };
        write_backup(&self.desktop, &[&mut entry], millis)?;
        transaction.execute(
            "UPDATE state SET value = ?3, updated_at = ?4 WHERE name = ?1 AND key = ?2",
            (
                &entry.name,
                &entry.key,
                entry.value.to_string(),
                millis as i64,
            ),
        )?;
        transaction.commit()?;
        Ok(removed)
    }
}

fn load_entries(db: &Connection) -> Result<Vec<Entry>> {
    let mut statement = db.prepare(
        "SELECT name, key, value, updated_at FROM state
         WHERE (name GLOB 'opencode.window.*.dat'
                AND key IN ('tabs', 'tabs.closed', 'tabs.info', 'tabs.panes', 'tabs.recent'))
            OR name = 'opencode.browser.dat|sidecar'",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;
    let mut entries = Vec::new();
    for row in rows {
        let (name, key, original, updated_at) = row?;
        let value = serde_json::from_str(&original)?;
        entries.push(Entry {
            name,
            key,
            original,
            updated_at,
            value,
        });
    }
    Ok(entries)
}

fn tab_id(value: &Value) -> Option<&str> {
    if value["type"].as_str() == Some("session") && value["server"].as_str() == Some("sidecar") {
        return value["sessionId"].as_str().filter(|id| is_session_id(id));
    }
    None
}

fn local_key_id(key: &str) -> Option<&str> {
    key.strip_prefix("sidecar\n/server/c2lkZWNhcg/session/")
        .filter(|id| is_session_id(id))
}

fn candidates(entries: &[Entry], existing: &HashSet<String>) -> BTreeMap<String, String> {
    let mut links = BTreeMap::<String, String>::new();
    let mut add = |id: &str, title: Option<&str>| {
        if !existing.contains(id) {
            let current = links.entry(id.to_owned()).or_default();
            if let Some(title) = title.filter(|title| current.is_empty() && !title.is_empty()) {
                *current = title.to_owned();
            }
        }
    };
    for entry in entries {
        if entry.name == "opencode.browser.dat|sidecar" {
            if is_session_id(&entry.key) {
                add(&entry.key, None);
            }
            continue;
        }
        match entry.key.as_str() {
            "tabs" | "tabs.closed" => {
                for value in entry.value.as_array().into_iter().flatten() {
                    if let Some(id) = tab_id(value.get("tab").unwrap_or(value)) {
                        add(id, value["info"]["title"].as_str());
                    }
                }
            }
            "tabs.info" | "tabs.panes" => {
                if let Some(map) = entry.value.as_object() {
                    for (key, value) in map {
                        if let Some(id) = local_key_id(key) {
                            add(id, value["title"].as_str());
                        }
                    }
                }
            }
            "tabs.recent" => {
                if let Some(id) = entry.value["key"].as_str().and_then(local_key_id) {
                    add(id, None);
                }
            }
            _ => {}
        }
    }
    links
}

fn prune(entry: &mut Entry, remove: &HashSet<&str>) -> bool {
    if entry.name == "opencode.browser.dat|sidecar" {
        if remove.contains(entry.key.as_str()) {
            entry.value = Value::Null;
            return true;
        }
        return false;
    }
    match entry.key.as_str() {
        "tabs" | "tabs.closed" => entry.value.as_array_mut().is_some_and(|tabs| {
            let before = tabs.len();
            tabs.retain(|value| {
                !tab_id(value.get("tab").unwrap_or(value)).is_some_and(|id| remove.contains(id))
            });
            tabs.len() != before
        }),
        "tabs.info" | "tabs.panes" => entry.value.as_object_mut().is_some_and(|map| {
            let before = map.len();
            map.retain(|key, _| !local_key_id(key).is_some_and(|id| remove.contains(id)));
            map.len() != before
        }),
        "tabs.recent"
            if entry.value["key"]
                .as_str()
                .and_then(local_key_id)
                .is_some_and(|id| remove.contains(id)) =>
        {
            let map = entry.value.as_object_mut().expect("object with a key");
            map.remove("key");
            if map.is_empty() {
                entry.value = Value::Null;
            }
            true
        }
        _ => false,
    }
}

fn write_backup(desktop: &Path, entries: &[&mut Entry], millis: u128) -> Result<()> {
    let directory = desktop.with_file_name("chat-manager-backups");
    fs::create_dir_all(&directory)?;
    let name = format!("desktop-links-{millis}-{}.json", std::process::id());
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(name))?;
    let mut writer = BufWriter::new(file);
    serde_json::to_writer_pretty(&mut writer, &entries.iter().map(|entry| json!({
        "name": entry.name, "key": entry.key, "value": entry.original, "updated_at": entry.updated_at,
    })).collect::<Vec<_>>())?;
    writer.flush()?;
    writer.get_ref().sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_confirmed_local_links_and_keeps_remote_tabs_and_drafts() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let catalog = SidebarCatalog {
            sessions: directory.path().join("opencode.db"),
            desktop: directory.path().join("drafts.sqlite"),
        };
        let sessions = Connection::open(&catalog.sessions)?;
        sessions.execute_batch(
            "CREATE TABLE session_v2(id TEXT);
             CREATE TABLE session(id TEXT);
             INSERT INTO session VALUES ('ses_legacy');",
        )?;
        let desktop = Connection::open(&catalog.desktop)?;
        desktop.execute_batch(
            "CREATE TABLE state(name TEXT, key TEXT, value TEXT, updated_at INT, PRIMARY KEY(name, key));
             CREATE TABLE document(key TEXT, value TEXT);
             INSERT INTO document VALUES ('opencode.workspace.test.dat:session:ses_missing:prompt','unsent message');",
        )?;
        let window = "opencode.window.test.dat";
        desktop.execute(
            "INSERT INTO state VALUES (?1, 'tabs', ?2, 1)",
            (
                window,
                json!([
                    {"type":"session","server":"sidecar","sessionId":"ses_missing"},
                    {"type":"session","server":"remote","sessionId":"ses_missing"},
                    {"type":"session","server":"sidecar","sessionId":"ses_restored"},
                    {"type":"session","server":"sidecar","sessionId":"ses_legacy"},
                    {"type":"draft","server":"sidecar","draftID":"draft"}
                ])
                .to_string(),
            ),
        )?;
        desktop.execute(
            "INSERT INTO state VALUES (?1, 'tabs.info', ?2, 1)",
            (
                window,
                json!({"sidecar\n/server/c2lkZWNhcg/session/ses_missing":{"title":"Missing"}})
                    .to_string(),
            ),
        )?;
        let scan = catalog.stale()?;
        assert_eq!(scan.len(), 2);
        assert_eq!(scan[0].title, "Missing");
        sessions.execute("INSERT INTO session_v2 VALUES ('ses_restored')", [])?;
        assert_eq!(
            catalog.clean(&scan.into_iter().map(|row| row.id).collect())?,
            1
        );
        assert!(catalog.stale()?.is_empty());
        let tabs: String =
            desktop.query_row("SELECT value FROM state WHERE key = 'tabs'", [], |row| {
                row.get(0)
            })?;
        let tabs: Vec<Value> = serde_json::from_str(&tabs)?;
        assert_eq!(tabs.len(), 4);
        assert_eq!(tabs[0]["server"], "remote");
        assert_eq!(tabs[1]["sessionId"], "ses_restored");
        let draft: String =
            desktop.query_row("SELECT value FROM document", [], |row| row.get(0))?;
        assert_eq!(draft, "unsent message");
        assert_eq!(
            fs::read_dir(directory.path().join("chat-manager-backups"))?.count(),
            1
        );
        Ok(())
    }

    #[test]
    fn removes_deleted_project_ids_from_desktop_state() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let catalog = SidebarCatalog {
            sessions: directory.path().join("opencode.db"),
            desktop: directory.path().join("drafts.sqlite"),
        };
        let desktop = Connection::open(&catalog.desktop)?;
        desktop.execute_batch(
            "CREATE TABLE state(name TEXT, key TEXT, value TEXT, updated_at INT, PRIMARY KEY(name, key));
             INSERT INTO state VALUES ('opencode.global.dat', 'server',
                 '{\"usedProjectIDs\":{\"local\":[\"prj_a\",\"prj_b\"]},\"lastProjectID\":{\"local\":\"prj_a\"},\"hostnames\":{\"sidecar\":\"pc\"}}',
                 1);",
        )?;
        assert_eq!(
            catalog.clean_projects(&HashSet::from(["prj_a".to_owned()]))?,
            1
        );
        let value: String = desktop.query_row(
            "SELECT value FROM state WHERE name = 'opencode.global.dat' AND key = 'server'",
            [],
            |row| row.get(0),
        )?;
        let value: Value = serde_json::from_str(&value)?;
        assert_eq!(value["usedProjectIDs"]["local"], json!(["prj_b"]));
        assert!(value["lastProjectID"]
            .as_object()
            .is_some_and(|map| map.is_empty()));
        assert_eq!(value["hostnames"]["sidecar"], "pc");
        assert_eq!(
            fs::read_dir(directory.path().join("chat-manager-backups"))?.count(),
            1
        );
        Ok(())
    }
}
