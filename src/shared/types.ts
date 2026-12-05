import type { TodoPriority } from './priorities'

export type SectionId = 'overview' | 'todos' | 'links' | 'notes'

export interface Todo {
  id: string
  title: string
  done: boolean
  priority: TodoPriority
  createdAt: string
  completedAt: string | null
}

export interface QuickLinkGroup {
  id: string
  name: string
  createdAt: string
}

export interface QuickLink {
  id: string
  title: string
  url: string
  /** `null` means the operating system's default browser. */
  browserId: string | null
  /** `null` means the link does not belong to any group. */
  groupId: string | null
  createdAt: string
}

/** Values edited in the quick-link dialog. */
export interface QuickLinkInput {
  title: string
  url: string
  browserId: string | null
  groupId: string | null
}

/**
 * 笔记库里的一个 Markdown 文件。
 *
 * 0.4 起笔记就是磁盘上的普通 `.md` 文件，没有「内置笔记」和「外部文件」之分，
 * 所以这里只有文件本身的属性，正文由 `document_open` 按需读取。
 */
export interface DocumentInfo {
  /** 绝对路径，作为唯一标识。 */
  path: string
  /** 文件名，含 `.md` 后缀。 */
  name: string
  /** 所在目录。 */
  dir: string
  modifiedAt: string
  bytes: number
}

/** `openDocument` 的返回：文件信息 + 正文。 */
export interface OpenedDocument {
  info: DocumentInfo
  content: string
}

export interface WorkspaceData {
  version: 1
  todos: Todo[]
  links: QuickLink[]
  linkGroups: QuickLinkGroup[]
}

export interface BrowserInfo {
  id: string
  name: string
  family: 'chromium' | 'firefox' | 'other'
}

export interface OpenResult {
  ok: boolean
  message?: string
}

/** 粘贴图片的落盘结果。 */
export interface SavePastedImageResult extends OpenResult {
  /** 相对当前 md 文件的路径，形如 `名字.assets/img-xxxx.png`。 */
  relativePath?: string
  fileName?: string
}

export interface PdfExportResult extends OpenResult {
  /** 成功时写出的 PDF 绝对路径。 */
  path?: string
  /** 用户取消了保存对话框。 */
  canceled?: boolean
}

export type SaveState = 'loading' | 'saving' | 'saved' | 'error'
