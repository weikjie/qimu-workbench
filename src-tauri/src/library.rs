//! 以文件为中心的笔记库。
//!
//! 没有「内置笔记」与「外部文件」之分：`md` 文件就是唯一的实体，
//! 库目录里的文件 + 用户从系统打开过的文件共同构成侧栏列表。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use uuid::Uuid;

use crate::images::ImageAsset;
use crate::model::{DocumentInfo, OpenResult, SavePastedImageResult};

const MAX_STEM_CHARS: usize = 80;
const RESERVED_WINDOWS_NAMES: [&str; 9] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5",
];

/// 图片放在 `{文件名}.assets/` 里，和 md 同级。
pub fn assets_dir_for(document: &Path) -> PathBuf {
    let stem = document
        .file_stem()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "untitled".to_string());
    document
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("{stem}.assets"))
}

pub fn is_markdown(path: &Path) -> bool {
    path.extension()
        .map(|ext| {
            let ext = ext.to_string_lossy().to_lowercase();
            ext == "md" || ext == "markdown"
        })
        .unwrap_or(false)
}

/// 把标题清洗成安全的文件名主干。
pub fn sanitize_stem(input: &str) -> String {
    let mut stem: String = input
        .chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || (ch as u32) < 0x20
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
    if RESERVED_WINDOWS_NAMES.contains(&stem.to_lowercase().as_str()) {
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

fn ensure_md_extension(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.to_lowercase().ends_with(".md") || trimmed.to_lowercase().ends_with(".markdown") {
        trimmed.to_string()
    } else {
        format!("{trimmed}.md")
    }
}

/// 去掉 Windows 的 `\\?\` 前缀。
/// canonicalize 会返回 native 形式，而 read_dir 给的是普通形式，
/// 不统一的话同一文件会被当成两个不同路径（列表里出现重复项）。
fn strip_verbatim(path: PathBuf) -> PathBuf {
    const VERBATIM_UNC: &str = concat!("\\\\", "?", "\\", "UNC", "\\");
    const VERBATIM: &str = concat!("\\\\", "?", "\\");
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(VERBATIM_UNC) {
        return PathBuf::from(format!("\\\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(VERBATIM) {
        return PathBuf::from(rest);
    }
    path
}

fn normalize(path: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return strip_verbatim(canonical);
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => match parent.canonicalize() {
            Ok(canonical) => strip_verbatim(canonical).join(name),
            Err(_) => path.to_path_buf(),
        },
        _ => path.to_path_buf(),
    }
}

fn read_document(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let mut content = String::from_utf8_lossy(&bytes).to_string();
    if content.starts_with('\u{feff}') {
        content.remove(0);
    }
    Ok(content)
}

fn info_for(path: &Path) -> DocumentInfo {
    let metadata = std::fs::metadata(path).ok();
    DocumentInfo {
        path: path.to_string_lossy().to_string(),
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default(),
        dir: path
            .parent()
            .map(|parent| parent.to_string_lossy().to_string())
            .unwrap_or_default(),
        modified_at: metadata
            .as_ref()
            .and_then(|metadata| metadata.modified().ok())
            .map(|time| crate::store::format_iso(Some(time)))
            .unwrap_or_else(|| crate::store::format_iso(None)),
        bytes: metadata.map(|metadata| metadata.len()).unwrap_or(0),
    }
}

pub struct Library {
    pub dir: PathBuf,
    /// 允许访问的文档（库内文件 + 用户显式打开过的文件）。
    allowed: Mutex<HashSet<PathBuf>>,
    pending: Mutex<Vec<PathBuf>>,
    /// 用户从列表里移除、但文件仍在磁盘上的文档。
    hidden: Mutex<HashSet<PathBuf>>,
    /// hidden 集合的落盘位置。
    hidden_file: PathBuf,
}

impl Library {
    pub fn new(dir: PathBuf, hidden_file: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        let hidden = std::fs::read_to_string(&hidden_file)
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<String>>(&text).ok())
            .map(|list| {
                list.into_iter()
                    .map(|item| PathBuf::from(item))
                    .collect::<HashSet<PathBuf>>()
            })
            .unwrap_or_default();
        Self {
            dir,
            allowed: Mutex::new(HashSet::new()),
            pending: Mutex::new(Vec::new()),
            hidden: Mutex::new(hidden),
            hidden_file,
        }
    }

    fn is_hidden(&self, path: &Path) -> bool {
        let target = normalize(path);
        self.hidden
            .lock()
            .map(|hidden| hidden.contains(&target))
            .unwrap_or(false)
    }

    fn persist_hidden(&self) {
        let list: Vec<String> = match self.hidden.lock() {
            Ok(hidden) => hidden
                .iter()
                .map(|path| path.to_string_lossy().to_string())
                .collect(),
            Err(_) => return,
        };
        if let Ok(serialized) = serde_json::to_string_pretty(&list) {
            if let Err(error) = std::fs::write(&self.hidden_file, serialized) {
                crate::store::log_warn(format!("could not persist hidden list: {error}"));
            }
        }
    }

    /// 从列表里移除（**不碰磁盘文件**）。
    pub fn hide(&self, raw: &str) -> Result<(), String> {
        let path = self.require_allowed(raw)?;
        if let Ok(mut hidden) = self.hidden.lock() {
            hidden.insert(normalize(&path));
        }
        self.persist_hidden();
        Ok(())
    }

    /// 显式打开时让它重新出现在列表里。
    fn reveal_in_list(&self, path: &Path) {
        if let Ok(mut hidden) = self.hidden.lock() {
            if hidden.remove(&normalize(path)) {
                drop(hidden);
                self.persist_hidden();
            }
        }
    }

    fn allow(&self, path: &Path) {
        if let Ok(mut allowed) = self.allowed.lock() {
            allowed.insert(normalize(path));
        }
    }

    fn disallow(&self, path: &Path) {
        if let Ok(mut allowed) = self.allowed.lock() {
            allowed.remove(&normalize(path));
        }
    }

    fn is_allowed(&self, path: &Path) -> bool {
        let target = normalize(path);
        if let Ok(allowed) = self.allowed.lock() {
            if allowed.contains(&target) {
                return true;
            }
        }
        // 库目录里的文件天然可信。
        if let Ok(library_root) = self.dir.canonicalize().map(strip_verbatim) {
            if target.starts_with(&library_root) {
                return true;
            }
        }
        false
    }

    fn require_allowed(&self, raw: &str) -> Result<PathBuf, String> {
        let path = normalize(Path::new(raw));
        if !is_markdown(&path) {
            return Err("只能编辑 Markdown 文件。".to_string());
        }
        if !self.is_allowed(&path) {
            return Err("这个文件不在笔记库里。".to_string());
        }
        Ok(path)
    }

    // -------------------------------------------------------------- 列表

    pub fn list(&self) -> Vec<DocumentInfo> {
        let mut entries: Vec<DocumentInfo> = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();

        if let Ok(read_dir) = std::fs::read_dir(&self.dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if !path.is_file() || !is_markdown(&path) {
                    continue;
                }
                if self.is_hidden(&path) {
                    continue;
                }
                let normalized = normalize(&path);
                seen.insert(normalized);
                entries.push(info_for(&path));
            }
        }

        // 从系统打开过的外部文件也留在列表里。
        if let Ok(allowed) = self.allowed.lock() {
            for path in allowed.iter() {
                if seen.contains(path) || !path.is_file() || self.is_hidden(path) {
                    continue;
                }
                entries.push(info_for(path));
            }
        }

        entries.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));
        entries
    }

    pub fn open(&self, raw: &str) -> Result<(DocumentInfo, String), String> {
        let path = normalize(Path::new(raw));
        if !is_markdown(&path) {
            return Err("只能打开 Markdown 文件。".to_string());
        }
        if !path.is_file() {
            return Err("文件不存在。".to_string());
        }
        let content = read_document(&path).map_err(|error| format!("无法读取文件：{error}"))?;
        self.allow(&path);
        self.reveal_in_list(&path);
        Ok((info_for(&path), content))
    }

    pub fn queue_open(&self, path: PathBuf) {
        if !is_markdown(&path) {
            return;
        }
        if let Ok(mut pending) = self.pending.lock() {
            if !pending.iter().any(|item| item == &path) {
                pending.push(path);
            }
        }
    }

    pub fn take_pending(&self) -> Vec<String> {
        self.pending
            .lock()
            .map(|mut pending| {
                pending
                    .drain(..)
                    .map(|path| path.to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    // -------------------------------------------------------------- 写入

    pub async fn save(&self, raw: &str, content: &str) -> Result<DocumentInfo, String> {
        let path = self.require_allowed(raw)?;
        write_atomic(&path, content).await?;
        Ok(info_for(&path))
    }

    pub fn create(&self, name: &str) -> Result<DocumentInfo, String> {
        let stem = sanitize_stem(&ensure_md_extension(name));
        let stem = stem.trim_end_matches(".md").to_string();
        let mut candidate = self.dir.join(format!("{stem}.md"));
        let mut suffix = 2;
        while candidate.exists() {
            candidate = self.dir.join(format!("{stem} ({suffix}).md"));
            suffix += 1;
        }
        std::fs::create_dir_all(&self.dir)
            .map_err(|error| format!("无法创建笔记目录：{error}"))?;
        std::fs::write(&candidate, "").map_err(|error| format!("无法创建文件：{error}"))?;
        self.allow(&candidate);
        self.reveal_in_list(&candidate);
        Ok(info_for(&candidate))
    }

    pub fn rename(&self, raw: &str, new_name: &str) -> Result<DocumentInfo, String> {
        let old_path = self.require_allowed(raw)?;
        let old_stem = old_path
            .file_stem()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();
        let desired = sanitize_stem(&ensure_md_extension(new_name));
        let desired = desired
            .trim_end_matches(".md")
            .trim_end_matches(".markdown")
            .to_string();
        if desired == old_stem {
            return Ok(info_for(&old_path));
        }

        let parent = old_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.dir.clone());
        let mut target = parent.join(format!("{desired}.md"));
        let mut suffix = 2;
        while target.exists() && normalize(&target) != normalize(&old_path) {
            target = parent.join(format!("{desired} ({suffix}).md"));
            suffix += 1;
        }

        std::fs::rename(&old_path, &target).map_err(|error| format!("重命名失败：{error}"))?;

        // 图片目录跟着改，同时把正文里的引用一起换掉。
        let old_assets = assets_dir_for(&old_path);
        let new_assets = assets_dir_for(&target);
        if old_assets.is_dir() && old_assets != new_assets {
            let _ = std::fs::rename(&old_assets, &new_assets);
            if let Ok(content) = read_document(&target) {
                let old_ref = format!("{old_stem}.assets");
                let new_ref = format!("{desired}.assets");
                if content.contains(&old_ref) {
                    let _ = std::fs::write(&target, content.replace(&old_ref, &new_ref));
                }
            }
        }

        self.disallow(&old_path);
        self.allow(&target);
        if let Ok(mut hidden) = self.hidden.lock() {
            if hidden.remove(&normalize(&old_path)) {
                drop(hidden);
                self.persist_hidden();
            }
        }
        Ok(info_for(&target))
    }

    #[allow(dead_code)]
    pub fn delete(&self, raw: &str) -> Result<(), String> {
        let path = self.require_allowed(raw)?;
        if path.is_file() {
            std::fs::remove_file(&path).map_err(|error| format!("删除失败：{error}"))?;
        }
        let assets = assets_dir_for(&path);
        if assets.is_dir() {
            let _ = std::fs::remove_dir_all(&assets);
        }
        self.disallow(&path);
        Ok(())
    }

    pub fn reveal(&self, raw: &str) -> OpenResult {
        let path = Path::new(raw);
        let target = if path.is_dir() {
            path.to_path_buf()
        } else {
            path.parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.dir.clone())
        };
        crate::browsers::open_external(&target.to_string_lossy())
    }

    // -------------------------------------------------------------- 图片

    pub fn save_image(&self, raw: &str, data: &[u8]) -> SavePastedImageResult {
        let path = match self.require_allowed(raw) {
            Ok(path) => path,
            Err(message) => {
                return SavePastedImageResult {
                    ok: false,
                    message: Some(message),
                    relative_path: None,
                    file_name: None,
                }
            }
        };
        let directory = assets_dir_for(&path);
        let stem = path
            .file_stem()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();

        match crate::images::store_pasted_image(&directory, data) {
            Ok(stored) => SavePastedImageResult {
                ok: true,
                message: None,
                relative_path: Some(format!("{stem}.assets/{}", stored.file_name)),
                file_name: Some(stored.file_name),
            },
            Err(message) => SavePastedImageResult {
                ok: false,
                message: Some(message),
                relative_path: None,
                file_name: None,
            },
        }
    }

    /// 解析 Markdown 里的相对图片引用。
    ///
    /// 新规则：相对 md 所在目录（`{名字}.assets/xxx.png`）。
    /// 兼容旧数据：`img/<笔记名>/xxx.png` 相对笔记库根目录。
    pub fn read_asset(&self, raw: &str, source: &str) -> Option<ImageAsset> {
        let document = normalize(Path::new(raw));
        if !self.is_allowed(&document) {
            return None;
        }
        let trimmed = source.trim_start_matches("./");
        if trimmed.starts_with("img/") || trimmed.starts_with("img\\") {
            return crate::images::read_asset_in(&self.dir, trimmed);
        }
        let parent = document.parent()?;
        crate::images::read_asset_in(parent, trimmed)
    }

    /// 给「打开笔记文件夹」用。
    pub fn root(&self) -> String {
        self.dir.to_string_lossy().to_string()
    }
}

async fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| error.to_string())?;
    }
    let temp = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    tokio::fs::write(&temp, content)
        .await
        .map_err(|error| format!("写入文件失败：{error}"))?;
    match tokio::fs::rename(&temp, path).await {
        Ok(()) => Ok(()),
        Err(_) => {
            let result = tokio::fs::copy(&temp, path).await;
            let _ = tokio::fs::remove_file(&temp).await;
            result.map(|_| ()).map_err(|error| format!("写入文件失败：{error}"))
        }
    }
}
