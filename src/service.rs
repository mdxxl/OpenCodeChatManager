use crate::catalog::{CatalogRow, SidebarCatalog};
use crate::discovery::{self, Cli};
use crate::language::{tr, trf, Language};
use crate::processes::{self, OpenCodeRunning};
use crate::{err, Result};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct Chat {
    pub id: String,
    name: Option<String>,
    pub cwd: Option<String>,
    pub updated_at: Option<i64>,
    parent_thread_id: Option<String>,
    active: bool,
    revision: i64,
    pub archived: bool,
    demo_english_title: Option<&'static str>,
}

impl Chat {
    pub fn title(&self) -> String {
        if let (Language::English, Some(title)) = (Language::current(), self.demo_english_title) {
            return title.to_owned();
        }
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| tr("Без названия", "Untitled"))
            .replace(['\r', '\n'], " ")
            .trim()
            .to_owned()
    }

    pub fn auxiliary(&self) -> bool {
        self.parent().is_some()
    }

    fn parent(&self) -> Option<&str> {
        self.parent_thread_id.as_deref().filter(|id| !id.is_empty())
    }
}

#[derive(Clone, Debug)]
pub struct Project {
    pub id: String,
    pub name: Option<String>,
    pub worktree: String,
    pub updated_at: Option<i64>,
    revision: i64,
    pub archived: bool,
    pub sessions: usize,
    demo_english_title: Option<&'static str>,
}

impl Project {
    pub fn title(&self) -> String {
        if let (Language::English, Some(title)) = (Language::current(), self.demo_english_title) {
            return title.to_owned();
        }
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                Path::new(&self.worktree)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty())
            })
            .unwrap_or_else(|| tr("Без названия", "Untitled").to_owned())
            .replace(['\r', '\n'], " ")
            .trim()
            .to_owned()
    }
}

#[derive(Debug)]
pub struct ProjectPlan {
    pub projects: Vec<Project>,
}

impl ProjectPlan {
    fn fingerprint(&self) -> BTreeMap<&str, (i64, bool, usize)> {
        self.projects
            .iter()
            .map(|project| {
                (
                    project.id.as_str(),
                    (project.revision, project.archived, project.sessions),
                )
            })
            .collect()
    }
}

pub fn make_project_plan(rows: &[Project], selected: &HashSet<String>) -> Result<ProjectPlan> {
    let by_id: BTreeMap<_, _> = rows.iter().map(|row| (row.id.as_str(), row)).collect();
    if selected.is_empty() || selected.iter().any(|id| !by_id.contains_key(id.as_str())) {
        return Err(err(tr(
            "Некоторые выбранные проекты уже недоступны. Обновите список.",
            "Some selected projects are no longer available. Refresh the list.",
        )));
    }
    let mut projects: Vec<_> = selected
        .iter()
        .map(|id| by_id[id.as_str()].clone())
        .collect();
    projects.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(ProjectPlan { projects })
}

#[derive(Debug)]
pub struct DeletePlan {
    pub roots: Vec<String>,
    pub affected: Vec<Chat>,
}

impl DeletePlan {
    fn fingerprint(&self) -> BTreeMap<&str, (i64, Option<&str>, bool)> {
        self.affected
            .iter()
            .map(|row| (row.id.as_str(), (row.revision, row.parent(), row.archived)))
            .collect()
    }
}

pub fn make_plan(rows: &[Chat], selected: &HashSet<String>) -> Result<DeletePlan> {
    let by_id: BTreeMap<_, _> = rows.iter().map(|row| (row.id.as_str(), row)).collect();
    if selected.is_empty() || selected.iter().any(|id| !by_id.contains_key(id.as_str())) {
        return Err(err(tr(
            "Некоторые выбранные чаты уже недоступны. Обновите список.",
            "Some selected chats are no longer available. Refresh the list.",
        )));
    }
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for row in rows {
        if let Some(parent) = row.parent() {
            children.entry(parent).or_default().push(&row.id);
        }
    }
    let mut pending: Vec<_> = selected.iter().map(String::as_str).collect();
    let mut affected = HashSet::new();
    while let Some(id) = pending.pop() {
        if affected.insert(id) {
            pending.extend(children.get(id).into_iter().flatten().copied());
        }
    }
    let mut roots = Vec::new();
    for id in selected {
        let mut seen = HashSet::from([id.as_str()]);
        let mut parent = by_id[id.as_str()].parent();
        let mut selected_ancestor = false;
        while let Some(ancestor) = parent.and_then(|ancestor| by_id.get(ancestor)) {
            if !seen.insert(&ancestor.id) {
                return Err(err(tr(
                    "Некорректные связи между чатами. Удаление остановлено.",
                    "The chats have invalid relationships. Deletion stopped.",
                )));
            }
            selected_ancestor |= selected.contains(&ancestor.id);
            parent = ancestor.parent();
        }
        if !selected_ancestor {
            roots.push(id.clone());
        }
    }
    roots.sort();
    let affected: Vec<_> = rows
        .iter()
        .filter(|row| affected.contains(row.id.as_str()))
        .cloned()
        .collect();
    Ok(DeletePlan { roots, affected })
}

#[derive(Default)]
pub struct DeleteResult {
    pub deleted: Vec<String>,
    pub failed: Vec<(String, String)>,
    pub rows: Option<Vec<Chat>>,
    pub refresh_error: Option<String>,
    pub sidebar_error: Option<String>,
    pub open_code_running: bool,
}

#[derive(Default)]
pub struct ProjectDeleteResult {
    pub deleted: Vec<String>,
    pub failed: Vec<(String, String)>,
    pub rows: Option<Vec<Project>>,
    pub refresh_error: Option<String>,
    pub sidebar_error: Option<String>,
    pub open_code_running: bool,
}

pub enum Service {
    Demo {
        chats: Vec<Chat>,
        links: HashSet<String>,
        projects: Vec<Project>,
    },
    Real {
        connection: Option<(Cli, PathBuf)>,
        override_path: Option<PathBuf>,
    },
}

impl Service {
    pub fn new(demo: bool) -> Self {
        if !demo {
            return Self::Real {
                connection: None,
                override_path: None,
            };
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let titles = [
            ("Обновить главную страницу", "Update the home page"),
            ("Исправить поиск", "Fix search"),
            ("Подготовить отчёт", "Prepare a report"),
            ("Проверить тесты", "Review the tests"),
            ("Настроить приложение", "Configure the app"),
            ("Идеи интерфейса", "Interface ideas"),
            ("Старая задача", "Old task"),
            ("Архив проекта", "Project archive"),
        ];
        let projects = [
            (
                "Основной проект",
                "Main project",
                "C:/Projects/example",
                6usize,
                false,
            ),
            (
                "Новый сайт",
                "Website refresh",
                "C:/Projects/website",
                0,
                false,
            ),
            (
                "Старый прототип",
                "Old prototype",
                "C:/Projects/old-prototype",
                12,
                true,
            ),
            (
                "Мобильное приложение",
                "Mobile app",
                "C:/Projects/mobile-app",
                3,
                false,
            ),
            ("Песочница", "Sandbox", "C:/Temp/sandbox", 8, false),
            (
                "Архив проектов",
                "Project archive",
                "C:/Projects/archive",
                24,
                true,
            ),
        ]
        .into_iter()
        .enumerate()
        .map(
            |(index, (russian, english, worktree, sessions, archived))| {
                let index = index as i64 + 1;
                Project {
                    id: format!("prj-demo-{index}"),
                    name: Some(russian.to_owned()),
                    worktree: worktree.to_owned(),
                    updated_at: Some(now - index * 7200),
                    revision: (now - index * 7200) * 1000,
                    archived,
                    sessions,
                    demo_english_title: Some(english),
                }
            },
        )
        .collect();
        Self::Demo {
            chats: titles
                .into_iter()
                .enumerate()
                .map(|(index, (russian, english))| {
                    let index = index as i64 + 1;
                    Chat {
                        id: format!("demo-{index}"),
                        name: Some(russian.to_owned()),
                        cwd: Some("C:/Projects/example".to_owned()),
                        updated_at: Some(now - index * 5400),
                        parent_thread_id: (index == 5).then(|| "demo-1".to_owned()),
                        active: false,
                        revision: (now - index * 5400) * 1000,
                        archived: index > 5,
                        demo_english_title: Some(english),
                    }
                })
                .collect(),
            links: HashSet::from(["ses_demoOldLink".to_owned()]),
            projects,
        }
    }

    pub fn executable(&self) -> Option<PathBuf> {
        match self {
            Self::Real {
                connection: Some((cli, _)),
                ..
            } => Some(cli.executable.clone()),
            _ => None,
        }
    }

    pub fn reconnect(&mut self, path: Option<PathBuf>) {
        if let Self::Real {
            connection,
            override_path,
        } = self
        {
            *connection = None;
            *override_path = path;
        }
    }

    fn connect(&mut self) -> Result<(&Cli, &Path)> {
        let Self::Real {
            connection,
            override_path,
        } = self
        else {
            unreachable!()
        };
        if connection.is_none() {
            let cli = discovery::find_opencode(override_path.clone())?;
            let path = cli.database()?;
            *connection = Some((cli, path));
        }
        let (cli, path) = connection.as_ref().expect("initialized connection");
        Ok((cli, path))
    }

    pub fn list_all(&mut self) -> Result<Vec<Chat>> {
        if let Self::Demo { chats, .. } = self {
            return Ok(chats.clone());
        }
        let (cli, path) = self.connect()?;
        list(path, cli.v2_or_newer())
    }

    pub fn list_projects(&mut self) -> Result<Vec<Project>> {
        if let Self::Demo { projects, .. } = self {
            return Ok(projects.clone());
        }
        let (cli, path) = self.connect()?;
        if !cli.v2_or_newer() {
            return Err(err(tr(
                "Проекты доступны в OpenCode 2.x и новее. Обновите OpenCode.",
                "Projects are available in OpenCode 2.x and newer. Update OpenCode.",
            )));
        }
        list_projects(path)
    }

    pub fn prepare_project_delete(&mut self, ids: &HashSet<String>) -> Result<ProjectPlan> {
        make_project_plan(&self.list_projects()?, ids)
    }

    pub fn stale_links(&mut self) -> Result<Vec<CatalogRow>> {
        if let Self::Demo { links, .. } = self {
            return Ok(links
                .iter()
                .map(|id| CatalogRow {
                    id: id.clone(),
                    title: tr("Старая ссылка (демо)", "Stale link (demo)").to_owned(),
                })
                .collect());
        }
        let (_, path) = self.connect()?;
        SidebarCatalog::for_database(path)?.stale()
    }

    pub fn clean_links(&mut self, ids: HashSet<String>) -> Result<usize> {
        if let Self::Demo { links, .. } = self {
            let before = links.len();
            links.retain(|id| !ids.contains(id));
            return Ok(before - links.len());
        }
        let (cli, path) = self.connect()?;
        check_target(cli, path)?;
        SidebarCatalog::for_database(path)?.clean(&ids)
    }

    pub fn close_opencode(&mut self, force: bool) -> Result<bool> {
        if matches!(self, Self::Demo { .. }) {
            return Ok(true);
        }
        let (cli, _) = self.connect()?;
        processes::close(cli, force)
    }

    pub fn delete(
        &mut self,
        plan: DeletePlan,
        progress: impl Fn(usize, usize),
    ) -> Result<DeleteResult> {
        if let Self::Demo { chats, .. } = self {
            let ids = plan.fingerprint();
            chats.retain(|row| !ids.contains_key(row.id.as_str()));
            return Ok(DeleteResult {
                deleted: plan.roots,
                rows: Some(chats.clone()),
                ..DeleteResult::default()
            });
        }
        let (cli, path) = self.connect()?;
        check_target(cli, path)?;
        let mut result = execute_delete(
            &plan,
            || list(path, cli.v2_or_newer()),
            |id| {
                processes::require_closed(&cli.executable)?;
                cli.delete(id)
            },
            progress,
        )?;
        if !result.deleted.is_empty() {
            let cleanup = (|| {
                let Some(catalog) = SidebarCatalog::default_profile(path) else {
                    return Ok(());
                };
                processes::require_closed(&cli.executable)?;
                let verified =
                    make_plan(&plan.affected, &result.deleted.iter().cloned().collect())?;
                let ids = verified.affected.into_iter().map(|row| row.id).collect();
                catalog.clean(&ids)?;
                Ok::<_, crate::Error>(())
            })();
            if let Err(error) = cleanup {
                result.open_code_running |= error.is::<OpenCodeRunning>();
                result.sidebar_error = Some(error.to_string());
            }
        }
        Ok(result)
    }

    pub fn delete_projects(
        &mut self,
        plan: ProjectPlan,
        progress: impl Fn(usize, usize),
    ) -> Result<ProjectDeleteResult> {
        if let Self::Demo { projects, .. } = self {
            let ids = plan.fingerprint();
            projects.retain(|project| !ids.contains_key(project.id.as_str()));
            return Ok(ProjectDeleteResult {
                deleted: plan
                    .projects
                    .into_iter()
                    .map(|project| project.id)
                    .collect(),
                rows: Some(projects.clone()),
                ..ProjectDeleteResult::default()
            });
        }
        let (cli, path) = self.connect()?;
        check_target(cli, path)?;
        let (mut result, sessions) = delete_projects_at(path, &plan, progress)?;
        if !result.deleted.is_empty() {
            let project_ids: HashSet<_> = result.deleted.iter().cloned().collect();
            let cleanup = (|| {
                let Some(catalog) = SidebarCatalog::default_profile(path) else {
                    return Ok(());
                };
                processes::require_closed(&cli.executable)?;
                if !sessions.is_empty() {
                    catalog.clean(&sessions)?;
                }
                catalog.clean_projects(&project_ids)?;
                Ok::<_, crate::Error>(())
            })();
            if let Err(error) = cleanup {
                result.open_code_running |= error.is::<OpenCodeRunning>();
                result.sidebar_error = Some(error.to_string());
            }
        }
        Ok(result)
    }
}

fn check_target(cli: &Cli, path: &Path) -> Result<()> {
    if cli.database()?.canonicalize()? != path.canonicalize()? {
        return Err(err(tr(
            "Путь к базе изменился. Переподключитесь и обновите список.",
            "The database path changed. Reconnect and refresh the list.",
        )));
    }
    processes::require_closed(&cli.executable)
}

fn execute_delete(
    plan: &DeletePlan,
    mut load: impl FnMut() -> Result<Vec<Chat>>,
    mut remove: impl FnMut(&str) -> Result<()>,
    progress: impl Fn(usize, usize),
) -> Result<DeleteResult> {
    let rows = load()?;
    let current = make_plan(&rows, &plan.roots.iter().cloned().collect())?;
    if current.fingerprint() != plan.fingerprint() {
        return Err(changed());
    }
    if current
        .affected
        .iter()
        .any(|row| row.active || !discovery::is_session_id(&row.id))
    {
        return Err(err(tr(
            "В выбранных чатах есть активная сессия или сессия с некорректным ID.",
            "The selection includes an active session or a session with an invalid ID.",
        )));
    }
    let mut result = DeleteResult::default();
    let mut latest = Some(rows);
    for (index, id) in plan.roots.iter().enumerate() {
        let selection = HashSet::from([id.clone()]);
        let expected = make_plan(&current.affected, &selection)?;
        let observed = make_plan(latest.as_deref().expect("verified list"), &selection);
        if !observed.is_ok_and(|observed| {
            observed.fingerprint() == expected.fingerprint()
                && observed.affected.iter().all(|row| !row.active)
        }) {
            result.failed.push((id.clone(), changed().to_string()));
            continue;
        }
        progress(index + 1, plan.roots.len());
        let command = remove(id);
        result.open_code_running |= command
            .as_ref()
            .is_err_and(|error| error.is::<OpenCodeRunning>());
        let verified = match load() {
            Ok(rows) => {
                let remains: HashSet<_> = rows.iter().map(|row| row.id.as_str()).collect();
                let verified = expected
                    .affected
                    .iter()
                    .all(|row| !remains.contains(row.id.as_str()));
                latest = Some(rows);
                verified
            }
            Err(error) => {
                result.refresh_error = Some(error.to_string());
                latest = None;
                false
            }
        };
        if verified {
            result.deleted.push(id.clone());
        } else {
            result.failed.push((id.clone(), command.as_ref().err().map_or_else(
                || tr("Не удалось подтвердить, что чат и его подзадачи исчезли из списка.",
                    "Could not verify that the chat and its subtasks disappeared from the list.").to_owned(),
                ToString::to_string,
            )));
        }
        if command.is_err() || latest.is_none() {
            result
                .failed
                .extend(plan.roots[index + 1..].iter().map(|id| {
                    (
                        id.clone(),
                        tr("Пропущено после ошибки.", "Skipped after an error.").to_owned(),
                    )
                }));
            break;
        }
    }
    result.rows = latest;
    Ok(result)
}

fn changed() -> crate::Error {
    err(tr(
        "Чаты изменились после предпросмотра. Обновите список и повторите выбор.",
        "The chats changed after preview. Refresh the list and select them again.",
    ))
}

pub fn open_database(path: &Path, flags: OpenFlags) -> Result<Connection> {
    let db = Connection::open_with_flags(path, flags).map_err(|error| {
        let path = path.display();
        err(trf!(
            "Не удалось открыть {path}. {error}",
            "Could not open {path}. {error}"
        ))
    })?;
    db.busy_timeout(Duration::from_secs(3))?;
    Ok(db)
}

pub fn has_table(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
        [name],
        |row| row.get(0),
    )?)
}

fn list(path: &Path, v2: bool) -> Result<Vec<Chat>> {
    let db = open_database(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let query = if v2 && has_table(&db, "session_v2")? {
        "SELECT id, title, directory, time_updated, parent_id, time_archived IS NOT NULL,
                coalesce(time_busy > coalesce(time_idle, 0), 0)
         FROM session_v2 ORDER BY time_updated DESC, id"
    } else if !v2 && has_table(&db, "session")? {
        "SELECT id, title, directory, time_updated, parent_id, time_archived IS NOT NULL, 0
         FROM session ORDER BY time_updated DESC, id"
    } else {
        return Err(err(tr(
            "В базе нет таблицы сессий для выбранной версии CLI. Откройте OpenCode в этом профиле или укажите другой CLI.",
            "The database has no session table for the selected CLI version. Open OpenCode in this profile or select another CLI.",
        )));
    };
    let mut statement = db.prepare(query)?;
    let rows = statement.query_map([], |row| {
        let revision: i64 = row.get(3)?;
        Ok(Chat {
            id: row.get(0)?,
            name: row.get(1)?,
            cwd: row.get(2)?,
            updated_at: Some(revision.div_euclid(1000)),
            revision,
            parent_thread_id: row.get(4)?,
            archived: row.get(5)?,
            active: row.get(6)?,
            demo_english_title: None,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn list_projects(path: &Path) -> Result<Vec<Project>> {
    let db = open_database(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if !has_table(&db, "project")? {
        return Err(err(tr(
            "В базе нет таблицы проектов. Обновите OpenCode до версии 2.x.",
            "The database has no project table. Update OpenCode to version 2.x.",
        )));
    }
    let counts = if has_table(&db, "session_v2")? {
        "(SELECT count(*) FROM session_v2 WHERE project_id = project.id)"
    } else {
        "0"
    };
    let query = format!(
        "SELECT id, name, worktree, time_updated, time_archived IS NOT NULL, {counts}
         FROM project ORDER BY time_updated DESC, id"
    );
    let mut statement = db.prepare(&query)?;
    let rows = statement.query_map([], |row| {
        let revision: i64 = row.get(3)?;
        let sessions: i64 = row.get(5)?;
        Ok(Project {
            id: row.get(0)?,
            name: row.get(1)?,
            worktree: row.get(2)?,
            updated_at: Some(revision.div_euclid(1000)),
            revision,
            archived: row.get(4)?,
            sessions: sessions.max(0) as usize,
            demo_english_title: None,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn project_changed() -> crate::Error {
    err(tr(
        "Проекты изменились после предпросмотра. Обновите список и повторите выбор.",
        "The projects changed after preview. Refresh the list and select them again.",
    ))
}

fn delete_projects_at(
    path: &Path,
    plan: &ProjectPlan,
    progress: impl Fn(usize, usize),
) -> Result<(ProjectDeleteResult, HashSet<String>)> {
    let rows = list_projects(path)?;
    let selected = plan
        .projects
        .iter()
        .map(|project| project.id.clone())
        .collect();
    let current = make_project_plan(&rows, &selected)?;
    if current.fingerprint() != plan.fingerprint() {
        return Err(project_changed());
    }
    let mut result = ProjectDeleteResult::default();
    let mut sessions = HashSet::new();
    for (index, project) in plan.projects.iter().enumerate() {
        progress(index + 1, plan.projects.len());
        match delete_project(path, project) {
            Ok(ids) => {
                sessions.extend(ids);
                result.deleted.push(project.id.clone());
            }
            Err(error) => result.failed.push((project.id.clone(), error.to_string())),
        }
    }
    match list_projects(path) {
        Ok(rows) => {
            let remaining: HashSet<_> = rows.iter().map(|project| project.id.as_str()).collect();
            let deleted = std::mem::take(&mut result.deleted);
            for id in deleted {
                if remaining.contains(id.as_str()) {
                    result.failed.push((
                        id,
                        tr(
                            "Не удалось подтвердить, что проект удалён из OpenCode.",
                            "Could not verify that the project was removed from OpenCode.",
                        )
                        .to_owned(),
                    ));
                } else {
                    result.deleted.push(id);
                }
            }
            result.rows = Some(rows);
        }
        Err(error) => {
            result.refresh_error = Some(error.to_string());
            result.rows = None;
        }
    }
    Ok((result, sessions))
}

fn delete_project(path: &Path, planned: &Project) -> Result<HashSet<String>> {
    let mut db = open_database(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.pragma_update(None, "foreign_keys", "ON")?;
    let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let exists: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM project WHERE id = ?1)",
        [&planned.id],
        |row| row.get(0),
    )?;
    if !exists {
        return Err(project_changed());
    }
    let mut sessions = HashSet::new();
    let has_sessions = has_table(&transaction, "session_v2")?;
    if has_sessions {
        let mut statement =
            transaction.prepare("SELECT id FROM session_v2 WHERE project_id = ?1")?;
        for id in statement.query_map([&planned.id], |row| row.get::<_, String>(0))? {
            sessions.insert(id?);
        }
    }
    if has_table(&transaction, "automation")? {
        if has_sessions {
            transaction.execute(
                "DELETE FROM automation
                 WHERE project_id = ?1
                    OR session_id IN (SELECT id FROM session_v2 WHERE project_id = ?1)",
                [&planned.id],
            )?;
        } else {
            transaction.execute(
                "DELETE FROM automation WHERE project_id = ?1",
                [&planned.id],
            )?;
        }
    }
    if has_sessions && has_table(&transaction, "job")? {
        transaction.execute(
            "DELETE FROM job
             WHERE session_id IN (SELECT id FROM session_v2 WHERE project_id = ?1)
                OR child_session_id IN (SELECT id FROM session_v2 WHERE project_id = ?1)",
            [&planned.id],
        )?;
    }
    if has_sessions && has_table(&transaction, "blob_v2")? {
        transaction.execute(
            "DELETE FROM blob_v2
             WHERE session_id IN (SELECT id FROM session_v2 WHERE project_id = ?1)",
            [&planned.id],
        )?;
    }
    let removed = transaction.execute("DELETE FROM project WHERE id = ?1", [&planned.id])?;
    if removed != 1 {
        return Err(project_changed());
    }
    transaction.commit()?;
    Ok(sessions)
}

pub fn existing_ids(path: &Path) -> Result<HashSet<String>> {
    let db = open_database(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut ids = HashSet::new();
    let mut known = false;
    for (table, query) in [
        ("session_v2", "SELECT id FROM session_v2"),
        ("session", "SELECT id FROM session"),
    ] {
        if has_table(&db, table)? {
            known = true;
            let mut statement = db.prepare(query)?;
            for id in statement.query_map([], |row| row.get::<_, String>(0))? {
                ids.insert(id?);
            }
        }
    }
    if !known {
        return Err(err(tr(
            "В базе отсутствует таблица сессий.",
            "The database has no session table.",
        )));
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn chat(id: &str, parent: Option<&str>) -> Chat {
        Chat {
            id: id.to_owned(),
            name: None,
            cwd: None,
            updated_at: Some(5),
            parent_thread_id: parent.map(str::to_owned),
            active: false,
            revision: 5123,
            archived: false,
            demo_english_title: None,
        }
    }

    #[test]
    fn reads_archived_and_auxiliary_rows_in_both_schemas() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("opencode.db");
        let db = Connection::open(&path)?;
        db.execute_batch(
            "CREATE TABLE session(id TEXT, title TEXT, directory TEXT, time_updated INT,
             parent_id TEXT, time_archived INT);
             CREATE TABLE session_v2 AS SELECT * FROM session;
             ALTER TABLE session_v2 ADD time_busy INT;
             ALTER TABLE session_v2 ADD time_idle INT;
             INSERT INTO session VALUES ('ses_old', 'Old', 'C:/Old', 1700000100000, NULL, NULL);
             INSERT INTO session_v2 VALUES ('ses_parent', 'Parent', 'C:/New', 1700000200010, NULL, NULL, NULL, NULL);
             INSERT INTO session_v2 VALUES ('ses_child', NULL, 'C:/New', 1700000200050, 'ses_parent', 1700000210000, 1700000200000, NULL);",
        )?;
        let v2 = list(&path, true)?;
        assert_eq!(v2.len(), 2);
        assert_eq!(v2[0].id, "ses_child");
        assert!(v2[0].auxiliary() && v2[0].archived && v2[0].active);
        assert_eq!(v2[0].updated_at, Some(1_700_000_200));
        assert_eq!(v2[0].revision, 1_700_000_200_050);
        assert_eq!(list(&path, false)?[0].id, "ses_old");
        assert_eq!(existing_ids(&path)?.len(), 3);
        Ok(())
    }

    #[test]
    fn groups_children_and_checks_that_each_one_disappeared() -> Result<()> {
        let rows = RefCell::new(vec![
            chat("ses_a", None),
            chat("ses_child", Some("ses_a")),
            chat("ses_grandchild", Some("ses_child")),
            chat("ses_other", None),
        ]);
        let plan = make_plan(
            &rows.borrow(),
            &HashSet::from(["ses_a".into(), "ses_child".into()]),
        )?;
        assert_eq!(plan.roots, ["ses_a"]);
        assert_eq!(plan.affected.len(), 3);
        let result = execute_delete(
            &plan,
            || Ok(rows.borrow().clone()),
            |id| {
                rows.borrow_mut().retain(|row| row.id != id);
                Ok(())
            },
            |_, _| {},
        )?;
        assert!(result.deleted.is_empty());
        assert_eq!(result.failed[0].0, "ses_a");
        assert_eq!(result.rows.unwrap().len(), 3);
        Ok(())
    }

    #[test]
    fn detects_changes_in_the_same_second_before_deleting() -> Result<()> {
        let mut rows = vec![chat("ses_a", None)];
        let plan = make_plan(&rows, &HashSet::from(["ses_a".into()]))?;
        rows[0].revision += 1;
        assert!(execute_delete(
            &plan,
            || Ok(rows.clone()),
            |_| panic!("unexpected deletion"),
            |_, _| {}
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn keeps_partial_results_and_stops_after_a_command_error() -> Result<()> {
        let rows = RefCell::new(vec![
            chat("ses_a", None),
            chat("ses_b", None),
            chat("ses_c", None),
        ]);
        let plan = make_plan(
            &rows.borrow(),
            &["ses_a", "ses_b", "ses_c"]
                .map(str::to_owned)
                .into_iter()
                .collect(),
        )?;
        let result = execute_delete(
            &plan,
            || Ok(rows.borrow().clone()),
            |id| match id {
                "ses_a" => {
                    rows.borrow_mut().remove(0);
                    Ok(())
                }
                "ses_b" => Err(err("connection lost")),
                _ => panic!("a new deletion was attempted after the connection failed"),
            },
            |_, _| {},
        )?;
        assert_eq!(result.deleted, ["ses_a"]);
        assert_eq!(result.failed.len(), 2);
        assert_eq!(result.rows.unwrap().len(), 2);
        Ok(())
    }

    #[test]
    fn lists_projects_and_removes_metadata_without_touching_folders() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("opencode.db");
        let folder = directory.path().join("alpha");
        std::fs::create_dir(&folder)?;
        std::fs::write(folder.join("notes.txt"), "keep me")?;
        let db = Connection::open(&path)?;
        db.execute_batch(
            "CREATE TABLE project(
                 id TEXT PRIMARY KEY, worktree TEXT NOT NULL, name TEXT,
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL,
                 time_archived INTEGER);
             CREATE TABLE session_v2(
                 id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
                 FOREIGN KEY(project_id) REFERENCES project(id) ON DELETE CASCADE);
             CREATE TABLE automation(id TEXT PRIMARY KEY, project_id TEXT NOT NULL, session_id TEXT);
             CREATE TABLE job(id TEXT PRIMARY KEY, session_id TEXT NOT NULL, child_session_id TEXT);
             CREATE TABLE blob_v2(id TEXT PRIMARY KEY, session_id TEXT);
             CREATE TABLE project_directory(
                 project_id TEXT NOT NULL, directory TEXT NOT NULL,
                 PRIMARY KEY(project_id, directory),
                 FOREIGN KEY(project_id) REFERENCES project(id) ON DELETE CASCADE);
             CREATE TABLE permission(
                 id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
                 FOREIGN KEY(project_id) REFERENCES project(id) ON DELETE CASCADE);
             CREATE TABLE worktree(
                 project_id TEXT NOT NULL, directory TEXT NOT NULL,
                 PRIMARY KEY(project_id, directory),
                 FOREIGN KEY(project_id) REFERENCES project(id) ON DELETE CASCADE);
             INSERT INTO project VALUES ('prj_a', 'C:/alpha', 'Alpha', 1, 1000, NULL);
             INSERT INTO project VALUES ('prj_b', 'C:/beta', NULL, 1, 2000, NULL);
             INSERT INTO session_v2 VALUES ('ses_a', 'prj_a'), ('ses_b', 'prj_b');
             INSERT INTO automation VALUES ('auto_a', 'prj_a', 'ses_a'), ('auto_b', 'prj_b', 'ses_b');
             INSERT INTO job VALUES ('job_a', 'ses_a', NULL), ('job_b', 'ses_b', NULL);
             INSERT INTO blob_v2 VALUES ('blob_a', 'ses_a'), ('blob_b', 'ses_b');
             INSERT INTO project_directory VALUES ('prj_a', 'C:/alpha'), ('prj_b', 'C:/beta');
             INSERT INTO permission VALUES ('perm_a', 'prj_a'), ('perm_b', 'prj_b');
             INSERT INTO worktree VALUES ('prj_a', 'C:/alpha'), ('prj_b', 'C:/beta');",
        )?;
        let rows = list_projects(&path)?;
        assert_eq!(rows.len(), 2);
        let alpha = rows
            .iter()
            .find(|project| project.id == "prj_a")
            .expect("project alpha");
        assert_eq!(alpha.title(), "Alpha");
        assert_eq!(alpha.sessions, 1);
        let plan = make_project_plan(&rows, &HashSet::from(["prj_a".to_owned()]))?;
        let (result, sessions) = delete_projects_at(&path, &plan, |_, _| {})?;
        assert!(result.failed.is_empty(), "{:?}", result.failed);
        assert_eq!(result.deleted, ["prj_a"]);
        assert_eq!(sessions, HashSet::from(["ses_a".to_owned()]));
        assert_eq!(result.rows.as_ref().map(Vec::len), Some(1));
        assert_eq!(
            std::fs::read_to_string(folder.join("notes.txt"))?,
            "keep me"
        );

        let count = |table: &str, where_sql: &str| -> Result<i64> {
            Ok(db.query_row(
                &format!("SELECT count(*) FROM {table} WHERE {where_sql}"),
                [],
                |row| row.get(0),
            )?)
        };
        assert_eq!(count("project", "id = 'prj_a'")?, 0);
        assert_eq!(count("session_v2", "project_id = 'prj_a'")?, 0);
        assert_eq!(count("automation", "project_id = 'prj_a'")?, 0);
        assert_eq!(count("job", "session_id = 'ses_a'")?, 0);
        assert_eq!(count("blob_v2", "session_id = 'ses_a'")?, 0);
        assert_eq!(count("project_directory", "project_id = 'prj_a'")?, 0);
        assert_eq!(count("permission", "project_id = 'prj_a'")?, 0);
        assert_eq!(count("worktree", "project_id = 'prj_a'")?, 0);
        assert_eq!(count("project", "id = 'prj_b'")?, 1);
        assert_eq!(count("session_v2", "project_id = 'prj_b'")?, 1);
        assert_eq!(count("automation", "project_id = 'prj_b'")?, 1);
        assert_eq!(count("job", "session_id = 'ses_b'")?, 1);
        assert_eq!(count("blob_v2", "session_id = 'ses_b'")?, 1);
        Ok(())
    }
}
