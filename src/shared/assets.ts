export const EXTERNAL_ASSET_SCHEME = 'qimu-file'
export const DOCUMENT_ASSET_HOST = 'doc'
export const LIBRARY_ASSET_HOST = 'library'

/**
 * Tauri 在 Windows 上把自定义协议暴露成 `http://<scheme>.localhost`，
 * 所以这里直接构造 WebView2 能识别的完整 URL。
 */
const EXTERNAL_ASSET_BASE = 'http://qimu-file.localhost'

/** Streams frozen screen frames into the capture overlay without copying them
 * through IPC. See `src/main/screenshot.ts`. */
export const SCREENSHOT_FRAME_SCHEME = 'qimu-shot'
export const SCREENSHOT_FRAME_HOST = 'frame'

// Local assets are resolved relative to the Markdown file that references
// them. Absolute paths, protocols, fragments and protocol-relative URLs are
// left to Chromium or ignored instead of being proxied through the app.
const NON_RELATIVE_SOURCE = /^(?:[a-z][a-z\d+.-]*:|[#/\\])/i

function createAssetUrl(host: string, id: string, source: string): string | null {
  const trimmed = source.trim()
  if (!trimmed || NON_RELATIVE_SOURCE.test(trimmed)) return null

  const path = trimmed.split(/[?#]/, 1)[0]?.replace(/\\/g, '/')
  if (!path) return null

  return `${EXTERNAL_ASSET_BASE}/${host}/${encodeURIComponent(id)}?path=${encodeURIComponent(path)}`
}

/**
 * 指向某个 md 文件旁边的图片。文档用绝对路径标识，图片走相对路径解析。
 * 例：http://qimu-file.localhost/doc/<encodeURIComponent(绝对路径)>?path=名字.assets/a.png
 */
export function createDocumentAssetUrl(documentPath: string, source: string): string | null {
  return createAssetUrl(DOCUMENT_ASSET_HOST, documentPath, source)
}

/** 打开笔记库目录本身（没有相对路径）。 */
export function createLibraryAssetUrl(source: string): string | null {
  return createAssetUrl(LIBRARY_ASSET_HOST, '', source)
}

/**
 * Builds a Markdown image reference for a path relative to the current file.
 * Angle brackets keep spaces and parentheses intact; `%`, `#` and `?` are
 * percent-encoded so the URL resolver always sees the real file name.
 */
export function createImageMarkdown(relativePath: string, alt = '图片'): string {
  const destination = relativePath
    .replace(/\\/g, '/')
    .replace(/%/g, '%25')
    .replace(/#/g, '%23')
    .replace(/\?/g, '%3F')
    .replace(/</g, '%3C')
    .replace(/>/g, '%3E')
  return `![${alt}](<${destination}>)`
}
