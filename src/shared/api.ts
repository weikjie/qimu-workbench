import type {
  BrowserInfo,
  DocumentInfo,
  OpenResult,
  OpenedDocument,
  PdfExportResult,
  SavePastedImageResult,
  WorkspaceData
} from './types'
import type {
  ScreenshotActionResult,
  ScreenshotFinishInput,
  ScreenshotOverlayContext,
  ScreenshotPinActionInput,
  ScreenshotPinActionResult,
  ScreenshotPinContext,
  ScreenshotPinMoveInput,
  ScreenshotPinZoomInput,
  ScreenshotPinZoomResult
} from './screenshot'

/** The small, typed surface exposed to the renderer by the desktop bridge. */
export interface WorkbenchApi {
  storage: {
    load(): Promise<WorkspaceData>
    save(data: WorkspaceData): Promise<void>
    /** Best-effort flush used when the window is closing. */
    flush(data: WorkspaceData): void
  }
  browsers: {
    list(): Promise<BrowserInfo[]>
  }
  documents: {
    /** 笔记库文件 + 本次会话打开过的外部文件。 */
    list(): Promise<DocumentInfo[]>
    /** 读取一篇文档；会把外部文件加入允许列表。 */
    open(path: string): Promise<OpenedDocument>
    save(path: string, content: string): Promise<DocumentInfo>
    create(name: string): Promise<DocumentInfo>
    rename(path: string, name: string): Promise<DocumentInfo>
    /** 只从列表移除，不动磁盘文件。 */
    hide(path: string): Promise<void>
    reveal(path: string): Promise<OpenResult>
    /** 打开笔记库文件夹。 */
    openLibrary(): Promise<OpenResult>
    /** 消费系统（双击 / 命令行）排队的待打开文件。 */
    takePending(): Promise<string[]>
    /** 系统请求打开文件时触发。 */
    onAvailable(callback: () => void): () => void
  }
  images: {
    /** 把剪贴板图片存进 `{文件名}.assets/`，返回可嵌入 Markdown 的相对路径。 */
    save(path: string, data: ArrayBuffer): Promise<SavePastedImageResult>
  }
  pdf: {
    /** 导出当前文档为 PDF。 */
    export(title: string, html: string): Promise<PdfExportResult>
    /** 隐藏的打印窗口取走待导出 HTML。 */
    payload(session: string): Promise<string | null>
    /** 打印窗口渲染完成。 */
    ready(session: string): Promise<void>
  }
  open: {
    link(url: string, browserId: string | null): Promise<OpenResult>
    external(url: string): Promise<OpenResult>
  }
  clipboard: {
    writeText(text: string): Promise<OpenResult>
  }
  screenshot: {
    start(): Promise<OpenResult>
    getShortcut(): Promise<string | null>
    getOverlayContext(sessionId: string, displayId: number): Promise<ScreenshotOverlayContext | null>
    lockDisplay(sessionId: string, displayId: number): void
    overlayReady(sessionId: string, displayId: number): void
    finish(input: ScreenshotFinishInput): Promise<ScreenshotActionResult>
    cancel(sessionId: string): void
    copyText(text: string): Promise<OpenResult>
    getPinContext(id: string): Promise<ScreenshotPinContext | null>
    pinAction(input: ScreenshotPinActionInput): Promise<ScreenshotPinActionResult>
    pinMove(input: ScreenshotPinMoveInput): void
    pinZoom(input: ScreenshotPinZoomInput): Promise<ScreenshotPinZoomResult>
  }
}
