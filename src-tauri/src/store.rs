//! 工作区元数据（待办 / 快捷链接 / 链接分组）的持久化。
//!
//! 笔记自 0.4 起不再是「应用内实体」，而是磁盘上的普通 `.md` 文件，
//! 由 [`crate::library`] 管理；这里只保留与文件无关的那部分状态。

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::model::{QuickLink, QuickLinkGroup, Todo, WorkspaceData};

const MAX_TODOS: usize = 5000;
const MAX_LINKS: usize = 2000;
const MAX_LINK_GROUPS: usize = 100;
/// 落盘格式版本。
const WORKSPACE_VERSION: u32 = 8;

#[derive(Clone, Debug)]
pub struct AppPaths {
    pub root: PathBuf,
    pub workspace_file: PathBuf,
    /// 笔记库目录：里面就是一堆普通 `.md` 文件。
    pub library_dir: PathBuf,
}

impl AppPaths {
    /// 与旧版本保持一致，直接复用用户已有的数据目录。
    pub fn discover() -> Self {
        let home = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        let folder = if cfg!(debug_assertions) {
            ".qimu-workbench-dev"
        } else {
            ".qimu-workbench"
        };
        let root = home.join(folder);
        Self {
            workspace_file: root.join("workspace.json"),
            library_dir: root.join("notes"),
            root,
        }
    }
}

pub struct Store {
    pub paths: AppPaths,
    last: Mutex<Option<WorkspaceData>>,
    write_lock: AsyncMutex<()>,
}

impl Store {
    pub fn new(paths: AppPaths) -> Self {
        Self {
            paths,
            last: Mutex::new(None),
            write_lock: AsyncMutex::new(()),
        }
    }

    fn ensure_dirs(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.paths.library_dir)?;
        fs::create_dir_all(&self.paths.root)?;
        Ok(())
    }

    pub async fn load(&self) -> Result<WorkspaceData, String> {
        let _ = self.ensure_dirs();
        let raw = fs::read_to_string(&self.paths.workspace_file).ok();
        let parsed: Option<WorkspaceData> = raw
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .and_then(|text| serde_json::from_str(text).ok());

        let data = match parsed {
            Some(data) => {
                let link_groups = sanitize_link_groups(data.link_groups);
                let group_ids: HashSet<String> =
                    link_groups.iter().map(|group| group.id.clone()).collect();
                WorkspaceData {
                    version: 1,
                    todos: sanitize_todos(data.todos),
                    links: sanitize_links(data.links, &group_ids),
                    link_groups,
                }
            }
            None => WorkspaceData {
                version: 1,
                todos: Vec::new(),
                links: Vec::new(),
                link_groups: Vec::new(),
            },
        };

        if let Ok(mut last) = self.last.lock() {
            *last = Some(data.clone());
        }
        Ok(data)
    }

    pub async fn save(&self, data: WorkspaceData) -> Result<(), String> {
        let safe = sanitize_workspace(data);
        if let Ok(mut last) = self.last.lock() {
            *last = Some(safe.clone());
        }
        let _guard = self.write_lock.lock().await;
        write_workspace(&self.paths, &safe).await
    }

    pub fn flush_sync(&self) {
        let Some(snapshot) = self.last.lock().ok().and_then(|last| last.clone()) else {
            return;
        };
        if let Some(serialized) = serialize(&sanitize_workspace(snapshot)) {
            if let Err(error) = write_atomic_blocking(&self.paths.workspace_file, &serialized) {
                log_warn(format!("synchronous flush failed: {error}"));
            }
        }
    }
}

fn persist_shape(data: &WorkspaceData) -> serde_json::Value {
    serde_json::json!({
        "version": WORKSPACE_VERSION,
        "todos": data.todos,
        "links": data.links,
        "linkGroups": data.link_groups,
    })
}

fn serialize(data: &WorkspaceData) -> Option<String> {
    serde_json::to_string_pretty(&persist_shape(data)).ok()
}

async fn write_workspace(paths: &AppPaths, data: &WorkspaceData) -> Result<(), String> {
    let serialized = serialize(data).ok_or_else(|| "序列化工作区失败".to_string())?;
    if let Some(parent) = paths.workspace_file.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| error.to_string())?;
    }
    let temp = paths
        .workspace_file
        .with_extension(format!("{}.tmp", Uuid::new_v4()));
    tokio::fs::write(&temp, &serialized)
        .await
        .map_err(|error| error.to_string())?;
    match tokio::fs::rename(&temp, &paths.workspace_file).await {
        Ok(()) => Ok(()),
        Err(_) => {
            let result = tokio::fs::copy(&temp, &paths.workspace_file).await;
            let _ = tokio::fs::remove_file(&temp).await;
            result.map(|_| ()).map_err(|error| error.to_string())
        }
    }
}

fn write_atomic_blocking(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    fs::write(&temp, content)?;
    match fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            let result = fs::copy(&temp, path);
            let _ = fs::remove_file(&temp);
            result.map(|_| ())
        }
    }
}

// ------------------------------------------------------------------ 时间

pub fn format_iso(time: Option<SystemTime>) -> String {
    let Some(time) = time else {
        return "1970-01-01T00:00:00.000Z".to_string();
    };
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(duration) => format_unix_millis(duration.as_millis() as i64),
        Err(_) => "1970-01-01T00:00:00.000Z".to_string(),
    }
}

pub fn format_unix_millis(millis: i64) -> String {
    let total_seconds = millis.div_euclid(1000);
    let ms = millis.rem_euclid(1000);
    let days = total_seconds.div_euclid(86_400);
    let seconds_of_day = total_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3600;
    let minute = (seconds_of_day % 3600) / 60;
    let second = seconds_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z")
}

/// Howard Hinnant 的 `civil_from_days` 算法。
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (mp * 153 + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

// ------------------------------------------------------------------ 清洗

pub fn sanitize_workspace(data: WorkspaceData) -> WorkspaceData {
    let link_groups = sanitize_link_groups(data.link_groups);
    let group_ids: HashSet<String> = link_groups.iter().map(|g| g.id.clone()).collect();
    WorkspaceData {
        version: 1,
        todos: sanitize_todos(data.todos),
        links: sanitize_links(data.links, &group_ids),
        link_groups,
    }
}

fn sanitize_todos(input: Vec<Todo>) -> Vec<Todo> {
    input
        .into_iter()
        .take(MAX_TODOS)
        .filter_map(|mut todo| {
            todo.title = todo.title.trim().to_string();
            if todo.title.is_empty() {
                return None;
            }
            if todo.title.chars().count() > 500 {
                todo.title = todo.title.chars().take(500).collect();
            }
            // 优先级是 P0..P3 四档；未识别的值回落到 P2，和前端默认一致。
            if !matches!(todo.priority.as_str(), "P0" | "P1" | "P2" | "P3") {
                todo.priority = "P2".to_string();
            }
            Some(todo)
        })
        .collect()
}

fn sanitize_link_groups(input: Vec<QuickLinkGroup>) -> Vec<QuickLinkGroup> {
    let mut seen = HashSet::new();
    input
        .into_iter()
        .take(MAX_LINK_GROUPS)
        .filter_map(|mut group| {
            group.name = group.name.trim().chars().take(60).collect();
            if group.name.is_empty() {
                return None;
            }
            if group.id.is_empty() || !seen.insert(group.id.clone()) {
                group.id = Uuid::new_v4().to_string();
                seen.insert(group.id.clone());
            }
            Some(group)
        })
        .collect()
}

fn sanitize_links(input: Vec<QuickLink>, group_ids: &HashSet<String>) -> Vec<QuickLink> {
    input
        .into_iter()
        .take(MAX_LINKS)
        .filter_map(|mut link| {
            link.title = link.title.trim().chars().take(200).collect();
            let url = crate::browsers::normalize_http_url(&link.url)?;
            if link.title.is_empty() {
                link.title = url.clone();
            }
            link.url = url;
            if let Some(group) = &link.group_id {
                if !group_ids.contains(group) {
                    link.group_id = None;
                }
            }
            Some(link)
        })
        .collect()
}

pub fn log_warn(message: impl AsRef<str>) {
    eprintln!("[workbench] {}", message.as_ref());
}

pub fn log_info(message: impl AsRef<str>) {
    println!("[workbench] {}", message.as_ref());
}
