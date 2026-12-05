//! 粘贴图片的落盘与读取，以及 Markdown 里相对图片引用的安全解析。

use std::path::{Path, PathBuf};

use uuid::Uuid;

pub struct ImageAsset {
    pub data: Vec<u8>,
    pub content_type: String,
}

pub struct StoredImage {
    pub file_name: String,
}

/// 按文件头判断图片类型；未知类型直接拒绝，避免把任意字节写进笔记目录。
fn detect_content_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 2 && bytes.starts_with(b"BM") {
        return Some("image/bmp");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && (&bytes[8..12] == b"avif" || &bytes[8..12] == b"avis") {
        return Some("image/avif");
    }
    None
}

fn extension_for(content_type: &str) -> &'static str {
    match content_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/avif" => "avif",
        _ => "png",
    }
}

pub fn store_pasted_image(directory: &Path, data: &[u8]) -> Result<StoredImage, String> {
    if data.is_empty() {
        return Err("图片数据为空。".to_string());
    }
    let Some(content_type) = detect_content_type(data) else {
        return Err("暂不支持这种图片格式。".to_string());
    };
    std::fs::create_dir_all(directory).map_err(|error| format!("创建图片目录失败：{error}"))?;

    let file_name = format!(
        "img-{}.{}",
        &Uuid::new_v4().simple().to_string()[..12],
        extension_for(content_type)
    );
    let path = directory.join(&file_name);
    std::fs::write(&path, data).map_err(|error| format!("写入图片失败：{error}"))?;
    Ok(StoredImage { file_name })
}

/// 把 Markdown 里的相对路径解析到 `root` 之内。绝对路径、其它协议和越界路径一律拒绝。
pub fn read_asset_in(root: &Path, source: &str) -> Option<ImageAsset> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_lowercase();
    if lowered.starts_with("http:")
        || lowered.starts_with("https:")
        || lowered.starts_with("data:")
        || lowered.starts_with("blob:")
        || trimmed.starts_with('#')
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
    {
        return None;
    }
    // 去掉 query / fragment，统一分隔符
    let without_query = trimmed.split(['?', '#']).next()?;
    let relative = without_query.replace('\\', "/");
    let decoded = percent_decode(&relative);

    let candidate = root.join(decoded.replace('/', std::path::MAIN_SEPARATOR_STR));
    let canonical = candidate.canonicalize().ok()?;
    let root_canonical = root.canonicalize().ok()?;
    if !canonical.starts_with(&root_canonical) {
        return None;
    }
    if !canonical.is_file() {
        return None;
    }
    let bytes = std::fs::read(&canonical).ok()?;
    let content_type = detect_content_type(&bytes)?;
    Some(ImageAsset {
        data: bytes,
        content_type: content_type.to_string(),
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub fn image_root_for(path: &Path) -> PathBuf {
    path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
}
