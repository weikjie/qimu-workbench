//! 从系统或命令行打开的外部 Markdown 文档。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use uuid::Uuid;

use crate::model::{
    ExternalFileOpenRequest, ExternalFileSaveResult, ExternalFileFlushInput, ExternalMarkdownDocument,
};

struct OpenDocument {
    path: PathBuf,
    content: String,
    modified_at: String,
}

#[derive(Default)]
pub struct ExternalFiles {
    documents: Mutex<HashMap<String, OpenDocument>>,
    pending: Mutex<Vec<PathBuf>>,
}

fn is_markdown(path: &std::path::Path) -> bool {
    path.extension()
        .map(|ext| {
            let ext = ext.to_string_lossy().to_lowercase();
            ext == "md" || ext == "markdown"
        })
        .unwrap_or(false)
}

fn iso_from_metadata(metadata: &std::fs::Metadata) -> String {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| crate::store::format_unix_millis(duration.as_millis() as i64))
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_string())
}

impl ExternalFiles {
    pub fn queue(&self, path: PathBuf) {
        if !is_markdown(&path) {
            return;
        }
        if let Ok(mut pending) = self.pending.lock() {
            if !pending.iter().any(|item| item == &path) {
                pending.push(path);
            }
        }
    }

    pub fn has_pending(&self) -> bool {
        self.pending
            .lock()
            .map(|pending| !pending.is_empty())
            .unwrap_or(false)
    }

    pub fn take_requests(&self) -> Vec<ExternalFileOpenRequest> {
        let queued: Vec<PathBuf> = self
            .pending
            .lock()
            .map(|mut pending| pending.drain(..).collect())
            .unwrap_or_default();

        let mut requests = Vec::with_capacity(queued.len());
        for path in queued {
            match std::fs::read_to_string(&path) {
                Ok(content) => {
                    let modified_at = std::fs::metadata(&path)
                        .map(|metadata| iso_from_metadata(&metadata))
                        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".to_string());
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| "未命名.md".to_string());
                    let id = Uuid::new_v4().to_string();
                    if let Ok(mut documents) = self.documents.lock() {
                        documents.insert(
                            id.clone(),
                            OpenDocument {
                                path: path.clone(),
                                content,
                                modified_at: modified_at.clone(),
                            },
                        );
                    }
                    let display = path.display().to_string();
                    // 内容通过读取再回填，避免在 IPC 里重复一次大字符串：
                    // 前端随后会用 files_save 覆盖，这里仍然给出初始内容。
                    let content = self
                        .documents
                        .lock()
                        .ok()
                        .and_then(|documents| documents.get(&id).map(|doc| doc.content.clone()))
                        .unwrap_or_default();
                    requests.push(ExternalFileOpenRequest::Ok {
                        ok: true,
                        document: ExternalMarkdownDocument {
                            id,
                            name,
                            path: display,
                            content,
                            modified_at,
                        },
                    });
                }
                Err(error) => {
                    crate::store::log_warn(format!("could not read external markdown: {error}"));
                    requests.push(ExternalFileOpenRequest::Err {
                        ok: false,
                        message: format!("无法读取文件：{}", path.display()),
                    });
                }
            }
        }
        requests
    }

    pub fn save(&self, id: &str, content: &str) -> ExternalFileSaveResult {
        let path = self
            .documents
            .lock()
            .ok()
            .and_then(|documents| documents.get(id).map(|doc| doc.path.clone()));

        let Some(path) = path else {
            return ExternalFileSaveResult {
                ok: false,
                message: Some("这个文件已经关闭。".to_string()),
                modified_at: None,
            };
        };

        match std::fs::write(&path, content) {
            Ok(()) => {
                let modified_at = std::fs::metadata(&path)
                    .map(|metadata| iso_from_metadata(&metadata))
                    .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".to_string());
                if let Ok(mut documents) = self.documents.lock() {
                    if let Some(document) = documents.get_mut(id) {
                        document.content = content.to_string();
                        document.modified_at = modified_at.clone();
                    }
                }
                ExternalFileSaveResult {
                    ok: true,
                    message: None,
                    modified_at: Some(modified_at),
                }
            }
            Err(error) => ExternalFileSaveResult {
                ok: false,
                message: Some(format!("写入文件失败：{error}")),
                modified_at: None,
            },
        }
    }

    pub fn close(&self, id: &str) {
        if let Ok(mut documents) = self.documents.lock() {
            documents.remove(id);
        }
    }

    pub fn flush(&self, inputs: Vec<ExternalFileFlushInput>) {
        let documents = self
            .documents
            .lock()
            .map(|documents| {
                documents
                    .iter()
                    .map(|(id, doc)| (id.clone(), doc.path.clone()))
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();

        for input in inputs {
            if let Some(path) = documents.get(&input.id) {
                if let Err(error) = std::fs::write(path, &input.content) {
                    crate::store::log_warn(format!("flush could not write {}: {error}", path.display()));
                }
            }
        }
    }

    /// 文档的绝对路径。
    pub fn document_path(&self, id: &str) -> Option<PathBuf> {
        self.documents
            .lock()
            .ok()
            .and_then(|documents| documents.get(id).map(|doc| doc.path.clone()))
    }

    /// 文档所在目录，用于解析 Markdown 里的相对图片引用。
    pub fn document_root(&self, id: &str) -> Option<PathBuf> {
        self.documents
            .lock()
            .ok()
            .and_then(|documents| documents.get(id).map(|doc| doc.path.clone()))
            .and_then(|path| path.parent().map(|parent| parent.to_path_buf()))
    }
}
