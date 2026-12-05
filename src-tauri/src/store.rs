//! 工作区持久化：`workspace.json` 只存元数据，每篇笔记是一个真实的 `.md` 文件。
//!
//! 与 Electron 版本相比的两处关键差异：
//! 1. 主进程只记录每篇笔记的内容**哈希**，不再把全部正文常驻内存；
//! 2. 图片清理移出保存关键路径，改为保存完成后在后台任务里执行。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::model::{
    MarkdownNote, PersistedNote, PersistedWorkspace, SavePastedImageResult, WorkspaceData,
};

pub const NOTE_FILE_EXTENSION: &str = ".md";
pub const MAX_NOTE_CHARS: usize = 2_000_000;
const MAX_STEM_CHARS: usize = 80;
const MAX_TODOS: usize = 5000;
const MAX_LINKS: usize = 2000;
const MAX_LINK_GROUPS: usize = 100;
const MAX_NOTES: usize = 2000;
/// 刚写入的图片在这么长时间内不会被清理，留给「先落盘、后插入引用」的窗口。
const PENDING_IMAGE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Clone, Debug)]
pub struct AppPaths {
    pub root: PathBuf,
    pub workspace_file: PathBuf,
    pub notes_dir: PathBuf,
}

impl AppPaths {
    /// 与 Electron 版本保持一致，直接复用用户已有的数据目录。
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
            notes_dir: root.join("notes"),
            root,
        }
    }

    pub fn note_path(&self, file: &str) -> PathBuf {
        self.notes_dir.join(file)
    }

    pub fn note_image_dir(&self, file: &str) -> PathBuf {
        self.notes_dir.join("img").join(note_file_stem(file))
    }
}

#[derive(Clone, Debug)]
struct TrackedNote {
    file: String,
    title: String,
    content_len: usize,
    content_hash: u64,
}

impl TrackedNote {
    fn matches(&self, content: &str) -> bool {
        self.content_len == content.len() && self.content_hash == hash_str(content)
    }
}

fn hash_str(value: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

// ------------------------------------------------------------------ 文件名规则

const RESERVED_WINDOWS_NAMES: [&str; 9] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5",
];

pub fn title_to_file_stem(title: &str) -> String {
    let mut stem: String = title
        .chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (ch as u32) < 0x20
            {
                ' '
            } else {
                ch
            }
        })
        .collect();
    stem = stem.split_whitespace().collect::<Vec<_>>().join(" ");
    stem = stem.trim_matches(|ch: char| ch == '.' || ch.is_whitespace()).to_string();

    if stem.is_empty() {
        return "无标题笔记".to_string();
    }
    let lowered = stem.to_lowercase();
    if RESERVED_WINDOWS_NAMES.contains(&lowered.as_str()) {
        stem = format!("_{stem}");
    }
    if stem.chars().count() > MAX_STEM_CHARS {
        stem = stem.chars().take(MAX_STEM_CHARS).collect::<String>();
        stem = stem.trim().to_string();
    }
    if stem.is_empty() {
        "无标题笔记".to_string()
    } else {
        stem
    }
}

pub fn note_file_stem(file: &str) -> String {
    Path::new(file)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| file.to_string())
}

pub fn file_key(file: &str) -> String {
    if cfg!(windows) {
        file.to_lowercase()
    } else {
        file.to_string()
    }
}

fn sanitize_stored_note_file(value: &str) -> Option<String> {
    let candidate = value.trim();
    if candidate.is_empty() || candidate.starts_with('.') || candidate.len() > 240 {
        return None;
    }
    match Path::new(candidate).file_name() {
        Some(name) if name.to_string_lossy() == candidate => {}
        _ => return None,
    }
    if !candidate.to_lowercase().ends_with(NOTE_FILE_EXTENSION) {
        return None;
    }
    if candidate
        .chars()
        .any(|ch| matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (ch as u32) < 0x20)
    {
        return None;
    }
    Some(candidate.to_string())
}

// ------------------------------------------------------------------ 状态

struct Inner {
    tracked: HashMap<String, TrackedNote>,
    pending_images: HashMap<String, Instant>,
    last_snapshot: Option<WorkspaceData>,
}

pub struct Store {
    pub paths: AppPaths,
    inner: Mutex<Inner>,
    /// 串行化写盘，避免两次保存交错。
    write_lock: AsyncMutex<()>,
}

impl Store {
    pub fn new(paths: AppPaths) -> Self {
        Self {
            paths,
            inner: Mutex::new(Inner {
                tracked: HashMap::new(),
                pending_images: HashMap::new(),
                last_snapshot: None,
            }),
            write_lock: AsyncMutex::new(()),
        }
    }

    fn ensure_dirs(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.paths.notes_dir)?;
        fs::create_dir_all(&self.paths.root)?;
        Ok(())
    }

    pub fn tracked_file(&self, note_id: &str) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.tracked.get(note_id).map(|item| item.file.clone()))
    }

    // -------------------------------------------------------------- 读取

    pub async fn load(&self) -> Result<WorkspaceData, String> {
        let _ = self.ensure_dirs();
        let root = fs::read_to_string(&self.paths.workspace_file).ok();
        let parsed: Option<PersistedWorkspace> = root
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .and_then(|text| serde_json::from_str(text).ok());

        // 兼容旧版本（2 / 3）与损坏文件：回退到笔记目录扫描。
        match parsed {
            Some(persisted) if persisted.version == 2 || persisted.version == 3 => {
                let notes = self.hydrate_notes(persisted.notes).await;
                let link_groups = sanitize_link_groups(persisted.link_groups);
                let group_ids: HashSet<String> =
                    link_groups.iter().map(|group| group.id.clone()).collect();
                let data = WorkspaceData {
                    version: 1,
                    todos: sanitize_todos(persisted.todos),
                    links: sanitize_links(persisted.links, &group_ids),
                    link_groups,
                    notes,
                };
                self.spawn_prune_all_notes();
                Ok(data)
            }
            _ => {
                let mut notes = self.recover_notes_from_directory().await;
                if notes.is_empty() {
                    notes = create_seed_notes(&self.paths).await;
                }
                let data = WorkspaceData {
                    version: 1,
                    todos: Vec::new(),
                    links: Vec::new(),
                    link_groups: Vec::new(),
                    notes,
                };
                let _ = self.save(data.clone()).await;
                self.spawn_prune_all_notes();
                Ok(data)
            }
        }
    }

    async fn hydrate_notes(&self, stored: Vec<PersistedNote>) -> Vec<MarkdownNote> {
        let mut notes = Vec::new();
        let mut tracked = HashMap::new();
        let mut used_files: HashSet<String> = HashSet::new();
        let mut used_ids: HashSet<String> = HashSet::new();

        for entry in stored.into_iter().take(MAX_NOTES) {
            let Some(file) = sanitize_stored_note_file(&entry.file) else {
                continue;
            };
            if used_files.contains(&file_key(&file)) {
                continue;
            }
            let mut id = entry.id;
            if id.is_empty() || used_ids.contains(&id) {
                id = Uuid::new_v4().to_string();
            }
            used_ids.insert(id.clone());

            let Some((content, updated_at)) = read_note_file(&self.paths, &file).await else {
                log_warn(format!("note file is missing, skipping note: {file}"));
                continue;
            };
            used_files.insert(file_key(&file));
            tracked.insert(
                id.clone(),
                TrackedNote {
                    file: file.clone(),
                    title: entry.title.clone(),
                    content_len: content.len(),
                    content_hash: hash_str(&content),
                },
            );
            notes.push(MarkdownNote {
                id,
                title: entry.title,
                content,
                created_at: entry.created_at,
                updated_at,
            });
        }

        if let Ok(mut inner) = self.inner.lock() {
            inner.tracked = tracked;
        }
        notes
    }

    async fn recover_notes_from_directory(&self) -> Vec<MarkdownNote> {
        let mut notes = Vec::new();
        let mut tracked = HashMap::new();
        let Ok(mut dir) = tokio::fs::read_dir(&self.paths.notes_dir).await else {
            return notes;
        };
        let mut files = Vec::new();
        while let Ok(Some(entry)) = dir.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || !name.to_lowercase().ends_with(NOTE_FILE_EXTENSION) {
                continue;
            }
            if entry.path().is_file() {
                files.push(name);
            }
        }
        files.sort();

        for file in files.into_iter().take(MAX_NOTES) {
            let Some((content, updated_at)) = read_note_file(&self.paths, &file).await else {
                continue;
            };
            let id = Uuid::new_v4().to_string();
            let title = note_file_stem(&file);
            tracked.insert(
                id.clone(),
                TrackedNote {
                    file: file.clone(),
                    title: title.clone(),
                    content_len: content.len(),
                    content_hash: hash_str(&content),
                },
            );
            notes.push(MarkdownNote {
                id,
                title,
                content,
                created_at: updated_at.clone(),
                updated_at,
            });
        }

        if let Ok(mut inner) = self.inner.lock() {
            inner.tracked = tracked;
        }
        notes
    }

    // -------------------------------------------------------------- 保存

    pub async fn save(&self, data: WorkspaceData) -> Result<(), String> {
        if let Ok(mut inner) = self.inner.lock() {
            inner.last_snapshot = Some(data.clone());
        }
        let _guard = self.write_lock.lock().await;
        self.persist(data).await
    }

    /// 关窗兜底：同步写一次，忽略清理类工作。
    pub fn flush_sync(&self) {
        let snapshot = self
            .inner
            .lock()
            .ok()
            .and_then(|inner| inner.last_snapshot.clone());
        let Some(data) = snapshot else { return };
        let safe = sanitize_workspace(data);
        let plans = self.plan_notes_blocking(&safe.notes);
        for plan in &plans {
            let unchanged = plan
                .previous
                .as_ref()
                .map(|prev| prev.matches(&plan.note.content))
                .unwrap_or(false);
            let path = self.paths.note_path(&plan.file);
            if !unchanged || !path.exists() {
                if let Err(error) = write_atomic_blocking(&path, &plan.note.content) {
                    log_warn(format!("synchronous flush could not write note: {error}"));
                }
            }
        }
        let persisted = build_persisted(&safe, &plans);
        if let Ok(serialized) = serde_json::to_string_pretty(&persisted) {
            if let Err(error) = write_atomic_blocking(&self.paths.workspace_file, &serialized) {
                log_warn(format!("synchronous flush could not write workspace: {error}"));
            }
        }
    }

    async fn persist(&self, data: WorkspaceData) -> Result<(), String> {
        self.ensure_dirs().map_err(|error| error.to_string())?;
        let safe = sanitize_workspace(data);
        let plans = self.plan_notes(&safe.notes).await;

        for plan in &plans {
            let unchanged = plan
                .previous
                .as_ref()
                .map(|prev| prev.matches(&plan.note.content))
                .unwrap_or(false);
            let path = self.paths.note_path(&plan.file);
            if unchanged && path.exists() {
                continue;
            }
            write_atomic(&path, &plan.note.content)
                .await
                .map_err(|error| format!("写入笔记失败：{error}"))?;
        }

        let persisted = build_persisted(&safe, &plans);
        let serialized = serde_json::to_string_pretty(&persisted)
            .map_err(|error| format!("序列化工作区失败：{error}"))?;
        write_atomic(&self.paths.workspace_file, &serialized)
            .await
            .map_err(|error| format!("写入工作区失败：{error}"))?;

        // 更新追踪表
        let live_ids: HashSet<String> = plans.iter().map(|plan| plan.note.id.clone()).collect();
        let mut next_tracked = HashMap::new();
        for plan in &plans {
            next_tracked.insert(
                plan.note.id.clone(),
                TrackedNote {
                    file: plan.file.clone(),
                    title: plan.note.title.clone(),
                    content_len: plan.note.content.len(),
                    content_hash: hash_str(&plan.note.content),
                },
            );
        }
        let mut removed_files = Vec::new();
        if let Ok(mut inner) = self.inner.lock() {
            let targets: HashSet<String> =
                plans.iter().map(|plan| file_key(&plan.file)).collect();
            for (id, tracked) in inner.tracked.iter() {
                if !targets.contains(&file_key(&tracked.file)) {
                    removed_files.push((id.clone(), tracked.file.clone(), live_ids.contains(id)));
                }
            }
            inner.tracked = next_tracked;
        }

        for (id, file, still_live) in removed_files {
            let _ = tokio::fs::remove_file(self.paths.note_path(&file)).await;
            if !still_live {
                let _ = tokio::fs::remove_dir_all(self.paths.note_image_dir(&file)).await;
                log_info(format!("removed note images for {id}"));
            }
        }

        self.spawn_prune_changed(plans);
        Ok(())
    }

    async fn plan_notes(&self, notes: &[MarkdownNote]) -> Vec<NotePlan> {
        let tracked = self
            .inner
            .lock()
            .map(|inner| inner.tracked.clone())
            .unwrap_or_default();
        let mut used: HashSet<String> = HashSet::new();
        let mut plans = Vec::with_capacity(notes.len());

        for note in notes {
            let previous = tracked.get(&note.id).cloned();
            let desired_stem = title_to_file_stem(&note.title);
            let mut file = previous.as_ref().map(|item| item.file.clone());

            let current_name_matches_title = previous.as_ref().is_some_and(|prev| {
                let current_stem = note_file_stem(&prev.file);
                file_key(&current_stem) == file_key(&title_to_file_stem(&prev.title))
                    && file_key(&current_stem) != file_key(&desired_stem)
            });
            let title_changed = previous
                .as_ref()
                .map(|prev| prev.title != note.title)
                .unwrap_or(false);

            match &file {
                None => {
                    file = Some(self.unique_note_file_name(&desired_stem, &used).await);
                }
                Some(existing) => {
                    if title_changed && current_name_matches_title {
                        file = Some(self.unique_note_file_name(&desired_stem, &used).await);
                    } else if used.contains(&file_key(existing)) {
                        file = Some(self.unique_note_file_name(&desired_stem, &used).await);
                    }
                }
            }

            let file = file.unwrap_or_else(|| format!("{desired_stem}{NOTE_FILE_EXTENSION}"));
            used.insert(file_key(&file));
            plans.push(NotePlan {
                note: note.clone(),
                file,
                previous,
            });
        }
        plans
    }

    fn plan_notes_blocking(&self, notes: &[MarkdownNote]) -> Vec<NotePlan> {
        let tracked = self
            .inner
            .lock()
            .map(|inner| inner.tracked.clone())
            .unwrap_or_default();
        let mut used: HashSet<String> = HashSet::new();
        let mut plans = Vec::with_capacity(notes.len());
        for note in notes {
            let previous = tracked.get(&note.id).cloned();
            let mut file = previous.as_ref().map(|item| item.file.clone());
            if file.is_none() {
                let desired = title_to_file_stem(&note.title);
                file = Some(self.unique_note_file_name_blocking(&desired, &used));
            }
            let file = file.unwrap_or_else(|| {
                format!("{}{}", title_to_file_stem(&note.title), NOTE_FILE_EXTENSION)
            });
            used.insert(file_key(&file));
            plans.push(NotePlan {
                note: note.clone(),
                file,
                previous,
            });
        }
        plans
    }

    async fn unique_note_file_name(&self, stem: &str, reserved: &HashSet<String>) -> String {
        let mut suffix = 1;
        loop {
            let candidate = if suffix == 1 {
                format!("{stem}{NOTE_FILE_EXTENSION}")
            } else {
                format!("{stem} ({suffix}){NOTE_FILE_EXTENSION}")
            };
            if !reserved.contains(&file_key(&candidate))
                && !self.paths.note_path(&candidate).exists()
            {
                return candidate;
            }
            suffix += 1;
        }
    }

    fn unique_note_file_name_blocking(&self, stem: &str, reserved: &HashSet<String>) -> String {
        let mut suffix = 1;
        loop {
            let candidate = if suffix == 1 {
                format!("{stem}{NOTE_FILE_EXTENSION}")
            } else {
                format!("{stem} ({suffix}){NOTE_FILE_EXTENSION}")
            };
            if !reserved.contains(&file_key(&candidate))
                && !self.paths.note_path(&candidate).exists()
            {
                return candidate;
            }
            suffix += 1;
        }
    }

    // -------------------------------------------------------------- 图片

    pub fn track_pending_image(&self, directory: &Path, file_name: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner
                .pending_images
                .insert(format!("{}\\{}", directory.display(), file_name), Instant::now());
        }
    }

    pub fn save_note_image(&self, note_id: &str, data: &[u8]) -> SavePastedImageResult {
        let Some(file) = self.tracked_file(note_id) else {
            return SavePastedImageResult {
                ok: false,
                message: Some("这篇笔记还没有写入本地文件，请稍后再粘贴图片。".into()),
                relative_path: None,
                file_name: None,
            };
        };
        let directory = self.paths.note_image_dir(&file);
        match crate::images::store_pasted_image(&directory, data) {
            Ok(stored) => {
                self.track_pending_image(&directory, &stored.file_name);
                SavePastedImageResult {
                    ok: true,
                    message: None,
                    relative_path: Some(format!(
                        "img/{}/{}",
                        note_file_stem(&file),
                        stored.file_name
                    )),
                    file_name: Some(stored.file_name),
                }
            }
            Err(message) => SavePastedImageResult {
                ok: false,
                message: Some(message),
                relative_path: None,
                file_name: None,
            },
        }
    }

    pub fn read_note_asset(&self, note_id: &str, source: &str) -> Option<crate::images::ImageAsset> {
        let file = self.tracked_file(note_id)?;
        let note_dir = self.paths.note_image_dir(&file);
        crate::images::read_asset_in(&note_dir, source)
    }

    // -------------------------------------------------------------- 后台清理

    fn spawn_prune_all_notes(&self) {
        let paths = self.paths.clone();
        let pending = self.pending_snapshot();
        std::thread::spawn(move || {
            let root = paths.notes_dir.join("img");
            let Ok(entries) = fs::read_dir(&root) else {
                return;
            };
            let directories: Vec<PathBuf> = entries
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .map(|entry| entry.path())
                .collect();
            if !directories.is_empty() {
                prune_images_blocking(&paths, &directories, &pending);
            }
        });
    }

    fn pending_snapshot(&self) -> HashMap<String, Instant> {
        self.inner
            .lock()
            .map(|inner| inner.pending_images.clone())
            .unwrap_or_default()
    }

    fn spawn_prune_changed(&self, plans: Vec<NotePlan>) {
        let mut directories = Vec::new();
        for plan in &plans {
            let changed = plan
                .previous
                .as_ref()
                .map(|prev| !prev.matches(&plan.note.content))
                .unwrap_or(true);
            if !changed {
                continue;
            }
            directories.push(self.paths.note_image_dir(&plan.file));
            if let Some(prev) = &plan.previous {
                if file_key(&prev.file) != file_key(&plan.file) {
                    directories.push(self.paths.note_image_dir(&prev.file));
                }
            }
        }
        if directories.is_empty() {
            return;
        }
        let store = self.paths.clone();
        let pending = self.pending_snapshot();
        // 正文只用于判断「图片是否仍被引用」；放在后台线程里做，避免阻塞保存。
        std::thread::spawn(move || {
            crate::store::prune_images_blocking(&store, &directories, &pending);
        });
    }
}

pub fn prune_images_blocking(
    paths: &AppPaths,
    directories: &[PathBuf],
    pending: &HashMap<String, Instant>,
) {
    // 收集所有笔记正文（小写），用于判断引用。
    let mut haystacks: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir(&paths.notes_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.to_lowercase().ends_with(NOTE_FILE_EXTENSION) || !entry.path().is_file() {
                continue;
            }
            if let Ok(bytes) = fs::read(entry.path()) {
                let text = String::from_utf8_lossy(&bytes).to_lowercase();
                haystacks.push(text);
            }
        }
    }

    for directory in directories {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.path().is_file() {
                continue;
            }
            let file_name = entry.file_name().to_string_lossy().to_string();
            let key = format!("{}\\{}", directory.display(), file_name);
            let recently_pending = pending
                .get(&key)
                .map(|at| at.elapsed() < PENDING_IMAGE_TTL)
                .unwrap_or(false);
            if recently_pending {
                continue;
            }
            let lower = file_name.to_lowercase();
            if haystacks.iter().any(|text| text.contains(&lower)) {
                continue;
            }
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[derive(Clone)]
struct NotePlan {
    note: MarkdownNote,
    file: String,
    previous: Option<TrackedNote>,
}

fn build_persisted(data: &WorkspaceData, plans: &[NotePlan]) -> PersistedWorkspace {
    PersistedWorkspace {
        version: 3,
        todos: data.todos.clone(),
        links: data.links.clone(),
        link_groups: data.link_groups.clone(),
        notes: plans
            .iter()
            .map(|plan| PersistedNote {
                id: plan.note.id.clone(),
                title: plan.note.title.clone(),
                file: plan.file.clone(),
                created_at: plan.note.created_at.clone(),
                updated_at: plan.note.updated_at.clone(),
            })
            .collect(),
    }
}

// ------------------------------------------------------------------ 读写工具

async fn read_note_file(paths: &AppPaths, file: &str) -> Option<(String, String)> {
    let path = paths.note_path(file);
    let metadata = tokio::fs::metadata(&path).await.ok()?;
    if !metadata.is_file() {
        return None;
    }
    let bytes = tokio::fs::read(&path).await.ok()?;
    let mut content = String::from_utf8_lossy(&bytes).to_string();
    if content.starts_with('\u{feff}') {
        content.remove(0);
    }
    if content.chars().count() > MAX_NOTE_CHARS {
        return None;
    }
    Some((content, format_iso(metadata.modified().ok())))
}

fn format_iso(time: Option<SystemTime>) -> String {
    let Some(time) = time else {
        return "1970-01-01T00:00:00.000Z".to_string();
    };
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(duration) => format_unix_millis(duration.as_millis() as i64),
        Err(_) => "1970-01-01T00:00:00.000Z".to_string(),
    }
}

/// 极简的 ISO-8601 生成（UTC），避免为了时间格式引入额外依赖。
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
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

async fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let temp = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    tokio::fs::write(&temp, content).await?;
    match tokio::fs::rename(&temp, path).await {
        Ok(()) => Ok(()),
        Err(_) => {
            // Windows 上杀毒软件可能短暂占用目标文件。
            let result = tokio::fs::copy(&temp, path).await;
            let _ = tokio::fs::remove_file(&temp).await;
            result.map(|_| ())
        }
    }
}

fn write_atomic_blocking(path: &Path, content: &str) -> std::io::Result<()> {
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

async fn create_seed_notes(paths: &AppPaths) -> Vec<MarkdownNote> {
    let _ = tokio::fs::create_dir_all(&paths.notes_dir).await;
    let seed = [
        ("欢迎来到栖木", "欢迎来到栖木工作台。\n\n这是一篇笔记，直接写在这里，每次停笔后都会自动保存到本地文件。\n"),
        ("Markdown 语法速查", "# 标题\n\n**加粗**、*斜体*、`行内代码`\n\n- 列表项\n- 列表项\n\n> 引用一段话\n"),
    ];
    let mut notes = Vec::new();
    let now = format_iso(Some(SystemTime::now()));
    for (title, content) in seed {
        let file = format!("{}{}", title_to_file_stem(title), NOTE_FILE_EXTENSION);
        let path = paths.note_path(&file);
        if !path.exists() {
            let _ = write_atomic(&path, content).await;
        }
        notes.push(MarkdownNote {
            id: Uuid::new_v4().to_string(),
            title: title.to_string(),
            content: content.to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        });
    }
    notes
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
        notes: sanitize_notes(data.notes),
    }
}

fn sanitize_todos(input: Vec<crate::model::Todo>) -> Vec<crate::model::Todo> {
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

fn sanitize_link_groups(input: Vec<crate::model::QuickLinkGroup>) -> Vec<crate::model::QuickLinkGroup> {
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

fn sanitize_links(
    input: Vec<crate::model::QuickLink>,
    group_ids: &HashSet<String>,
) -> Vec<crate::model::QuickLink> {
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

fn sanitize_notes(input: Vec<MarkdownNote>) -> Vec<MarkdownNote> {
    input
        .into_iter()
        .take(MAX_NOTES)
        .filter_map(|mut note| {
            if note.content.chars().count() > MAX_NOTE_CHARS {
                note.content = note.content.chars().take(MAX_NOTE_CHARS).collect();
            }
            note.title = note.title.trim().chars().take(300).collect();
            if note.title.is_empty() {
                note.title = "无标题笔记".to_string();
            }
            if note.id.is_empty() {
                note.id = Uuid::new_v4().to_string();
            }
            Some(note)
        })
        .collect()
}

pub fn log_warn(message: impl AsRef<str>) {
    eprintln!("[workbench] {}", message.as_ref());
}

pub fn log_info(message: impl AsRef<str>) {
    println!("[workbench] {}", message.as_ref());
}
