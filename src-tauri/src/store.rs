//! 工作区持久化。
//!
//! 设计要点（0.3.1 起）：
//! * `workspace.json` 只存 **元数据 + 摘要**，正文永远是独立的 `.md` 文件；
//! * 主进程不持有任何笔记正文，只记录 `(file, title, excerpt, len, hash)`；
//! * 渲染进程只拿 `NoteSummary[]`，正文按需通过 `note_load` 取；
//! * 保存走两条独立通道：`save` 写元数据（很小），`note_save` 只写真正改动的那篇。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::model::{
    NoteSummary, PersistedNote, PersistedWorkspace, SavePastedImageResult, WorkspaceData,
};

pub const NOTE_FILE_EXTENSION: &str = ".md";
pub const MAX_NOTE_CHARS: usize = 2_000_000;
const MAX_STEM_CHARS: usize = 80;
const MAX_TODOS: usize = 5000;
const MAX_LINKS: usize = 2000;
const MAX_LINK_GROUPS: usize = 100;
const MAX_NOTES: usize = 2000;
/// 落盘格式版本。改动摘要算法或元数据形状时 +1，旧文件会在启动时重建。
const WORKSPACE_VERSION: u32 = 7;
/// 列表摘要保留的字符数，够两个视图分别截 78 / 96。
const EXCERPT_CHARS: usize = 160;
/// 刚落盘、还没来得及插入引用的图片，在这段时间内不参与清理。
const PENDING_IMAGE_TTL: std::time::Duration = std::time::Duration::from_secs(60);
/// 启动后延迟清理孤儿图片：不要和首屏抢 IO。
const STARTUP_PRUNE_DELAY: std::time::Duration = std::time::Duration::from_secs(20);

/// 首次启动（没有任何数据文件）时写入的示例笔记。
const WELCOME_NOTE: &str = "# 欢迎来到栖木

栖木是一间安静的数字工作台，把每天要做的事、常去的地方和正在生长的想法，收在同一个屋檐下。

## 三条小径

1. **待办清单**：写下今天真正重要的事，一次只做一件。
2. **快捷链接**：把常看的网页放在触手可及的地方，还能指定用哪个浏览器打开。
3. **Markdown 笔记**：左边书写，右边预览，文字会安静地自动保存。

> 所有内容都只保存在这台设备上。没有账号，也没有云端同步。

愿你的每一天，都有清晰的开始和从容的结束。
";

const CHEATSHEET_NOTE: &str = "# Markdown 语法速查

## 常用格式

**加粗**、*斜体*、~~删除线~~，以及 `行内代码`。

> 引用一段想记住的话。

## 列表

- 一件小事
- 另一件小事

1. 第一步
2. 第二步

## 代码块

```js
const greeting = '你好，栖木'
console.log(greeting)
```

## 图片

粘贴图片会自动存进笔记文件夹并插入引用。
";

#[derive(Clone, Debug)]
pub struct AppPaths {
    pub root: PathBuf,
    pub workspace_file: PathBuf,
    pub notes_dir: PathBuf,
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
    excerpt: String,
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

struct ExcerptPatterns {
    fence: regex::Regex,
    inline_code: regex::Regex,
    image_angle: regex::Regex,
    image_plain: regex::Regex,
    link: regex::Regex,
    heading: regex::Regex,
    bullet: regex::Regex,
    ordered: regex::Regex,
    quote: regex::Regex,
    emphasis: regex::Regex,
    whitespace: regex::Regex,
}

fn excerpt_patterns() -> &'static ExcerptPatterns {
    static PATTERNS: std::sync::OnceLock<ExcerptPatterns> = std::sync::OnceLock::new();
    PATTERNS.get_or_init(|| ExcerptPatterns {
        fence: regex::Regex::new(r"(?s)```.*?```").expect("fence regex"),
        inline_code: regex::Regex::new(r"`([^`]+)`").expect("inline code regex"),
        image_angle: regex::Regex::new(r"!\[[^\]]*\]\(<[^>]*>\)").expect("image regex"),
        image_plain: regex::Regex::new(r"!\[[^\]]*\]\([^)]*\)").expect("image regex"),
        link: regex::Regex::new(r"\[([^\]]+)\]\([^)]*\)").expect("link regex"),
        heading: regex::Regex::new(r"(?m)^#{1,6}\s+").expect("heading regex"),
        bullet: regex::Regex::new(r"(?m)^\s*[-*+]\s+").expect("bullet regex"),
        ordered: regex::Regex::new(r"(?m)^\s*\d+\.\s+").expect("ordered regex"),
        quote: regex::Regex::new(r"(?m)^>\s?").expect("quote regex"),
        emphasis: regex::Regex::new(r"[*_~#]").expect("emphasis regex"),
        whitespace: regex::Regex::new(r"\s+").expect("whitespace regex"),
    })
}

/// 列表摘要：把 Markdown 语法剥成纯文本，规则与原来前端 `getExcerpt` 一致。
/// 摘要由主进程生成并缓存进 `workspace.json`，列表渲染不必再读正文。
pub fn make_excerpt(content: &str) -> String {
    let patterns = excerpt_patterns();
    let text = patterns.fence.replace_all(content, " ");
    let text = patterns.inline_code.replace_all(&text, "$1");
    let text = patterns.image_angle.replace_all(&text, " [图片] ");
    let text = patterns.image_plain.replace_all(&text, " [图片] ");
    let text = patterns.link.replace_all(&text, "$1");
    let text = patterns.heading.replace_all(&text, "");
    let text = patterns.bullet.replace_all(&text, "");
    let text = patterns.ordered.replace_all(&text, "");
    let text = patterns.quote.replace_all(&text, "");
    let text = patterns.emphasis.replace_all(&text, "");
    let text = patterns.whitespace.replace_all(&text, " ");
    let trimmed = text.trim();

    let mut out = String::with_capacity(EXCERPT_CHARS * 2);
    for (index, ch) in trimmed.chars().enumerate() {
        if index >= EXCERPT_CHARS {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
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
    stem = stem
        .trim_matches(|ch: char| ch == '.' || ch.is_whitespace())
        .to_string();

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
    if candidate.chars().any(|ch| {
        matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (ch as u32) < 0x20
    }) {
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

    fn tracked_snapshot(&self) -> HashMap<String, TrackedNote> {
        self.inner
            .lock()
            .map(|inner| inner.tracked.clone())
            .unwrap_or_default()
    }

    fn summaries(&self) -> Vec<NoteSummary> {
        let inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(_) => return Vec::new(),
        };
        let mut list: Vec<NoteSummary> = inner
            .tracked
            .iter()
            .map(|(id, tracked)| NoteSummary {
                id: id.clone(),
                title: tracked.title.clone(),
                excerpt: tracked.excerpt.clone(),
                created_at: String::new(),
                updated_at: String::new(),
            })
            .collect();
        list.sort_by(|a, b| a.title.cmp(&b.title));
        list
    }

    // -------------------------------------------------------------- 读取

    /// 启动只读 `workspace.json`；正文一律不碰。
    pub async fn load(&self) -> Result<WorkspaceData, String> {
        let _ = self.ensure_dirs();
        let raw = fs::read_to_string(&self.paths.workspace_file).ok();
        let parsed: Option<PersistedWorkspace> = raw
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .and_then(|text| serde_json::from_str(text).ok());

        match parsed {
            Some(persisted) if persisted.version >= 2 => {
                // 旧版本的摘要要么不存在，要么是按旧规则生成的：升级时统一重建。
                let needs_excerpt = persisted.version < WORKSPACE_VERSION
                    || persisted.notes.iter().any(|note| note.excerpt.is_empty());

                if needs_excerpt {
                    let force = persisted.version < WORKSPACE_VERSION;
                    let filled = self.backfill_excerpts(persisted.notes, force).await;
                    let data = self.finish_load(filled, persisted.todos, persisted.links, persisted.link_groups);
                    let _ = self.save(data.clone()).await;
                    self.spawn_startup_prune();
                    return Ok(data);
                }

                let data = self.finish_load(
                    persisted.notes,
                    persisted.todos,
                    persisted.links,
                    persisted.link_groups,
                );
                self.spawn_startup_prune();
                Ok(data)
            }
            _ => {
                let recovered = self.recover_from_directory().await;
                let notes = if recovered.is_empty() {
                    self.seed_notes().await
                } else {
                    recovered
                };
                let data = WorkspaceData {
                    version: 1,
                    todos: Vec::new(),
                    links: Vec::new(),
                    link_groups: Vec::new(),
                    notes,
                };
                let _ = self.save(data.clone()).await;
                self.spawn_startup_prune();
                Ok(data)
            }
        }
    }

    fn finish_load(
        &self,
        notes: Vec<PersistedNote>,
        todos: Vec<crate::model::Todo>,
        links: Vec<crate::model::QuickLink>,
        link_groups: Vec<crate::model::QuickLinkGroup>,
    ) -> WorkspaceData {
        let mut tracked = HashMap::new();
        let mut summaries = Vec::new();
        let mut used_files: HashSet<String> = HashSet::new();
        let mut used_ids: HashSet<String> = HashSet::new();

        for entry in notes.into_iter().take(MAX_NOTES) {
            let Some(file) = sanitize_stored_note_file(&entry.file) else {
                continue;
            };
            if !used_files.insert(file_key(&file)) {
                continue;
            }
            let mut id = entry.id;
            if id.is_empty() || !used_ids.insert(id.clone()) {
                id = Uuid::new_v4().to_string();
                used_ids.insert(id.clone());
            }

            tracked.insert(
                id.clone(),
                TrackedNote {
                    file: file.clone(),
                    title: entry.title.clone(),
                    excerpt: entry.excerpt.clone(),
                    content_len: 0,
                    content_hash: 0,
                },
            );
            summaries.push(NoteSummary {
                id,
                title: entry.title,
                excerpt: entry.excerpt,
                created_at: entry.created_at,
                updated_at: entry.updated_at,
            });
        }

        let link_groups = sanitize_link_groups(link_groups);
        let group_ids: HashSet<String> = link_groups.iter().map(|group| group.id.clone()).collect();
        let data = WorkspaceData {
            version: 1,
            todos: sanitize_todos(todos),
            links: sanitize_links(links, &group_ids),
            link_groups,
            notes: summaries,
        };

        if let Ok(mut inner) = self.inner.lock() {
            inner.tracked = tracked;
        }
        data
    }

    /// 给没有摘要缓存的老笔记补摘要（只在这一个版本升级里跑一次）。
    async fn backfill_excerpts(
        &self,
        notes: Vec<PersistedNote>,
        force: bool,
    ) -> Vec<PersistedNote> {
        let mut filled = Vec::with_capacity(notes.len());
        for mut entry in notes {
            if force || entry.excerpt.is_empty() {
                if let Some(file) = sanitize_stored_note_file(&entry.file) {
                    if let Some(content) = read_note_file(&self.paths, &file).await {
                        entry.excerpt = make_excerpt(&content.0);
                    }
                }
            }
            filled.push(entry);
        }
        filled
    }

    async fn recover_from_directory(&self) -> Vec<NoteSummary> {
        let mut summaries = Vec::new();
        let mut tracked = HashMap::new();
        let Ok(mut dir) = tokio::fs::read_dir(&self.paths.notes_dir).await else {
            return summaries;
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
            let excerpt = make_excerpt(&content);
            tracked.insert(
                id.clone(),
                TrackedNote {
                    file: file.clone(),
                    title: title.clone(),
                    excerpt: excerpt.clone(),
                    content_len: content.len(),
                    content_hash: hash_str(&content),
                },
            );
            summaries.push(NoteSummary {
                id,
                title,
                excerpt,
                created_at: updated_at.clone(),
                updated_at,
            });
        }

        if let Ok(mut inner) = self.inner.lock() {
            inner.tracked = tracked;
        }
        summaries
    }

    /// 首次启动写入两篇示例笔记；任何一篇失败都不影响启动。
    async fn seed_notes(&self) -> Vec<NoteSummary> {
        let seeds = [
            ("欢迎来到栖木", WELCOME_NOTE),
            ("Markdown 语法速查", CHEATSHEET_NOTE),
        ];
        let mut summaries = Vec::new();
        for (title, content) in seeds {
            let Ok(created) = self.note_create(title).await else {
                continue;
            };
            if self.note_save(&created.id, content).await.is_ok() {
                if let Some(updated) = self.summary_of(&created.id) {
                    summaries.push(updated);
                    continue;
                }
            }
            summaries.push(created);
        }
        summaries
    }

    fn summary_of(&self, note_id: &str) -> Option<NoteSummary> {
        let snapshot = self
            .inner
            .lock()
            .ok()
            .and_then(|inner| inner.last_snapshot.clone());
        let inner = self.inner.lock().ok()?;
        let tracked = inner.tracked.get(note_id)?;
        let created_at = snapshot
            .as_ref()
            .and_then(|data| data.notes.iter().find(|item| item.id == note_id))
            .map(|item| item.created_at.clone())
            .unwrap_or_default();
        Some(NoteSummary {
            id: note_id.to_string(),
            title: tracked.title.clone(),
            excerpt: tracked.excerpt.clone(),
            created_at,
            updated_at: String::new(),
        })
    }

    // -------------------------------------------------------------- 正文

    pub async fn note_load(&self, note_id: &str) -> Result<String, String> {
        let tracked = match self.inner.lock() {
            Ok(inner) => inner.tracked.get(note_id).cloned(),
            Err(_) => None,
        };
        let Some(tracked) = tracked else {
            return Err("这篇笔记不存在。".to_string());
        };
        read_note_file(&self.paths, &tracked.file)
            .await
            .map(|(content, _)| content)
            .ok_or_else(|| "无法读取笔记文件。".to_string())
    }

    /// 只写这一篇正文，返回更新后的摘要，交给前端合并进列表。
    pub async fn note_save(&self, note_id: &str, content: &str) -> Result<NoteSummary, String> {
        let tracked = match self.inner.lock() {
            Ok(inner) => inner.tracked.get(note_id).cloned(),
            Err(_) => None,
        };
        let Some(tracked) = tracked else {
            return Err("这篇笔记不存在。".to_string());
        };

        let _guard = self.write_lock.lock().await;
        let excerpt = make_excerpt(content);
        let updated_at = format_iso(Some(SystemTime::now()));

        if !tracked.matches(content) {
            write_atomic(&self.paths.note_path(&tracked.file), content)
                .await
                .map_err(|error| format!("写入笔记失败：{error}"))?;
        }

        if let Ok(mut inner) = self.inner.lock() {
            if let Some(entry) = inner.tracked.get_mut(note_id) {
                entry.excerpt = excerpt.clone();
                entry.content_len = content.len();
                entry.content_hash = hash_str(content);
            }
        }

        self.spawn_prune_for_note(tracked.file.clone(), content.to_string());

        Ok(NoteSummary {
            id: note_id.to_string(),
            title: tracked.title,
            excerpt,
            created_at: String::new(),
            updated_at,
        })
    }

    pub async fn note_create(&self, title: &str) -> Result<NoteSummary, String> {
        let clean = title.trim().chars().take(300).collect::<String>();
        let title = if clean.is_empty() {
            "无标题笔记".to_string()
        } else {
            clean
        };

        let _guard = self.write_lock.lock().await;
        let used: HashSet<String> = self
            .tracked_snapshot()
            .values()
            .map(|tracked| file_key(&tracked.file))
            .collect();
        let file = self
            .unique_note_file_name(&title_to_file_stem(&title), &used)
            .await;
        write_atomic(&self.paths.note_path(&file), "")
            .await
            .map_err(|error| format!("无法创建笔记文件：{error}"))?;

        let id = Uuid::new_v4().to_string();
        let now = format_iso(Some(SystemTime::now()));
        let summary = NoteSummary {
            id: id.clone(),
            title: title.clone(),
            excerpt: String::new(),
            created_at: now.clone(),
            updated_at: now,
        };

        if let Ok(mut inner) = self.inner.lock() {
            inner.tracked.insert(
                id,
                TrackedNote {
                    file,
                    title,
                    excerpt: String::new(),
                    content_len: 0,
                    content_hash: hash_str(""),
                },
            );
        }
        self.persist_metadata_now().await;
        Ok(summary)
    }

    pub async fn note_remove(&self, note_id: &str) -> Result<(), String> {
        let _guard = self.write_lock.lock().await;
        let removed = match self.inner.lock() {
            Ok(mut inner) => inner.tracked.remove(note_id),
            Err(_) => None,
        };
        if let Some(tracked) = removed {
            let _ = tokio::fs::remove_file(self.paths.note_path(&tracked.file)).await;
            let _ = tokio::fs::remove_dir_all(self.paths.note_image_dir(&tracked.file)).await;
        }
        self.persist_metadata_now().await;
        Ok(())
    }

    // -------------------------------------------------------------- 元数据

    pub async fn save(&self, data: WorkspaceData) -> Result<(), String> {
        if let Ok(mut inner) = self.inner.lock() {
            inner.last_snapshot = Some(data.clone());
        }
        let _guard = self.write_lock.lock().await;

        // 备注：正文由 note_save 负责，这里只落元数据 + 摘要。
        let safe = sanitize_workspace(data);
        let mut tracked = self.tracked_snapshot();
        let mut used: HashSet<String> = HashSet::new();
        let mut renames: Vec<(String, String)> = Vec::new();

        for note in &safe.notes {
            let Some(entry) = tracked.get_mut(&note.id) else {
                continue;
            };
            let desired = title_to_file_stem(&note.title);
            let current = note_file_stem(&entry.file);
            let renamed = file_key(&current) != file_key(&desired)
                && file_key(&current) == file_key(&title_to_file_stem(&entry.title));
            if entry.title != note.title && renamed && !used.contains(&file_key(&desired)) {
                let next = self.unique_note_file_name(&desired, &used).await;
                renames.push((entry.file.clone(), next.clone()));
                entry.file = next;
            }
            used.insert(file_key(&entry.file));
            entry.title = note.title.clone();
            entry.excerpt = note.excerpt.clone();
        }

        // 文件名跟着标题走，保持 "笔记文件夹" 对用户可读。
        for (old_file, new_file) in renames {
            let from = self.paths.note_path(&old_file);
            let to = self.paths.note_path(&new_file);
            if from.exists() {
                if let Err(error) = tokio::fs::rename(&from, &to).await {
                    log_warn(format!("could not rename note file: {error}"));
                }
            }
        }

        if let Ok(mut inner) = self.inner.lock() {
            inner.tracked = tracked;
        }
        self.write_metadata_file()
            .await
            .map_err(|error| format!("写入工作区失败：{error}"))
    }

    async fn persist_metadata_now(&self) {
        if let Err(error) = self.write_metadata_file().await {
            log_warn(format!("could not persist workspace metadata: {error}"));
        }
    }

    async fn write_metadata_file(&self) -> std::io::Result<()> {
        let tracked = self.tracked_snapshot();
        let snapshot = self
            .inner
            .lock()
            .ok()
            .and_then(|inner| inner.last_snapshot.clone());

        let mut notes: Vec<PersistedNote> = tracked
            .iter()
            .map(|(id, entry)| PersistedNote {
                id: id.clone(),
                title: entry.title.clone(),
                file: entry.file.clone(),
                excerpt: entry.excerpt.clone(),
                created_at: String::new(),
                updated_at: String::new(),
            })
            .collect();
        notes.sort_by(|a, b| a.file.cmp(&b.file));

        // 时间戳沿用上一次快照里的值，保证列表排序稳定。
        if let Some(snapshot) = &snapshot {
            for note in notes.iter_mut() {
                if let Some(found) = snapshot.notes.iter().find(|item| item.id == note.id) {
                    note.created_at = found.created_at.clone();
                    note.updated_at = found.updated_at.clone();
                }
            }
        }

        let (todos, links, link_groups) = match snapshot {
            Some(snapshot) => (snapshot.todos, snapshot.links, snapshot.link_groups),
            None => (Vec::new(), Vec::new(), Vec::new()),
        };

        let persisted = PersistedWorkspace {
            version: WORKSPACE_VERSION,
            todos,
            links,
            link_groups,
            notes,
        };
        let serialized = serde_json::to_string_pretty(&persisted)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::Other, error))?;
        write_atomic(&self.paths.workspace_file, &serialized).await
    }

    /// 关窗兜底：同步把元数据落盘（正文在 note_save 时已经写过）。
    pub fn flush_sync(&self) {
        let tracked = self.tracked_snapshot();
        let snapshot = self
            .inner
            .lock()
            .ok()
            .and_then(|inner| inner.last_snapshot.clone());

        let mut notes: Vec<PersistedNote> = tracked
            .iter()
            .map(|(id, entry)| PersistedNote {
                id: id.clone(),
                title: entry.title.clone(),
                file: entry.file.clone(),
                excerpt: entry.excerpt.clone(),
                created_at: String::new(),
                updated_at: String::new(),
            })
            .collect();
        notes.sort_by(|a, b| a.file.cmp(&b.file));
        if let Some(snapshot) = &snapshot {
            for note in notes.iter_mut() {
                if let Some(found) = snapshot.notes.iter().find(|item| item.id == note.id) {
                    note.created_at = found.created_at.clone();
                    note.updated_at = found.updated_at.clone();
                }
            }
        }
        let (todos, links, link_groups) = match snapshot {
            Some(snapshot) => (snapshot.todos, snapshot.links, snapshot.link_groups),
            None => (Vec::new(), Vec::new(), Vec::new()),
        };
        let persisted = PersistedWorkspace {
            version: WORKSPACE_VERSION,
            todos,
            links,
            link_groups,
            notes,
        };
        if let Ok(serialized) = serde_json::to_string_pretty(&persisted) {
            if let Err(error) = write_atomic_blocking(&self.paths.workspace_file, &serialized) {
                log_warn(format!("synchronous flush could not write workspace: {error}"));
            }
        }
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

    // -------------------------------------------------------------- 图片

    pub fn track_pending_image(&self, directory: &Path, file_name: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner
                .pending_images
                .insert(format!("{}\\{}", directory.display(), file_name), Instant::now());
        }
    }

    fn pending_snapshot(&self) -> HashMap<String, Instant> {
        self.inner
            .lock()
            .map(|inner| inner.pending_images.clone())
            .unwrap_or_default()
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
        // 相对路径是相对 notes 目录的（img/<笔记名>/xxx.png）。
        // 笔记改名后旧目录仍然存在，所以不能限制在单个笔记目录里找。
        self.tracked_file(note_id)?;
        crate::images::read_asset_in(&self.paths.notes_dir, source)
    }

    // -------------------------------------------------------------- 后台清理

    /// 只清理刚落盘那篇笔记的图片目录，不再扫全库。
    fn spawn_prune_for_note(&self, file: String, content: String) {
        let directory = self.paths.note_image_dir(&file);
        let pending = self.pending_snapshot();
        std::thread::spawn(move || {
            prune_directory(&directory, &content, &pending);
        });
    }

    /// 启动后延迟清理孤儿图片（不在首屏路径上，也不读全库正文）。
    fn spawn_startup_prune(&self) {
        let paths = self.paths.clone();
        let pending = self.pending_snapshot();
        std::thread::spawn(move || {
            std::thread::sleep(STARTUP_PRUNE_DELAY);
            let root = paths.notes_dir.join("img");
            let Ok(entries) = fs::read_dir(&root) else {
                return;
            };
            for entry in entries.flatten() {
                if !entry.path().is_dir() {
                    continue;
                }
                // 目录名就是笔记文件名 stem，据此定位正文。
                let stem = entry.file_name().to_string_lossy().to_string();
                let note_path = paths.note_path(&format!("{stem}{NOTE_FILE_EXTENSION}"));
                let Ok(bytes) = fs::read(&note_path) else {
                    continue;
                };
                let content = String::from_utf8_lossy(&bytes).to_lowercase();
                prune_directory(&entry.path(), &content, &pending);
            }
        });
    }
}

fn prune_directory(directory: &Path, content_lower: &str, pending: &HashMap<String, Instant>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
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
        if content_lower.contains(&file_name.to_lowercase()) {
            continue;
        }
        let _ = fs::remove_file(entry.path());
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

// ------------------------------------------------------------------ 清洗

pub fn sanitize_workspace(data: WorkspaceData) -> WorkspaceData {
    let link_groups = sanitize_link_groups(data.link_groups);
    let group_ids: HashSet<String> = link_groups.iter().map(|g| g.id.clone()).collect();
    WorkspaceData {
        version: 1,
        todos: sanitize_todos(data.todos),
        links: sanitize_links(data.links, &group_ids),
        link_groups,
        notes: sanitize_summaries(data.notes),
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

fn sanitize_link_groups(
    input: Vec<crate::model::QuickLinkGroup>,
) -> Vec<crate::model::QuickLinkGroup> {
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

fn sanitize_summaries(input: Vec<NoteSummary>) -> Vec<NoteSummary> {
    input
        .into_iter()
        .take(MAX_NOTES)
        .filter_map(|mut note| {
            note.title = note.title.trim().chars().take(300).collect();
            if note.title.is_empty() {
                note.title = "无标题笔记".to_string();
            }
            if note.id.is_empty() {
                note.id = Uuid::new_v4().to_string();
            }
            note.excerpt = note.excerpt.chars().take(EXCERPT_CHARS).collect();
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
