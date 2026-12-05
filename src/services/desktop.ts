import type {
  BrowserInfo,
  DocumentInfo,
  OpenResult,
  OpenedDocument,
  PdfExportResult,
  SavePastedImageResult,
  WorkspaceData
} from '@shared/types'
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
} from '@shared/screenshot'

/**
 * The only place in the renderer that talks to the desktop shell. Feature
 * modules use these small functions instead of reaching into window.workbench.
 */
function bridge(): NonNullable<Window['workbench']> {
  if (!window.workbench) {
    throw new Error('桌面桥接未加载，请重新启动应用。')
  }
  return window.workbench
}

export const desktop = {
  // ------------------------------------------------------------ 工作区
  loadWorkspace(): Promise<WorkspaceData> {
    return bridge().storage.load()
  },
  saveWorkspace(data: WorkspaceData): Promise<void> {
    return bridge().storage.save(data)
  },
  flushWorkspace(data: WorkspaceData): void {
    bridge().storage.flush(data)
  },
  listBrowsers(): Promise<BrowserInfo[]> {
    return bridge().browsers.list()
  },
  openLink(url: string, browserId: string | null): Promise<OpenResult> {
    return bridge().open.link(url, browserId)
  },
  openExternal(url: string): Promise<OpenResult> {
    return bridge().open.external(url)
  },
  copyText(text: string): Promise<OpenResult> {
    return bridge().clipboard.writeText(text)
  },

  // ------------------------------------------------------------ 文档（文件）
  listDocuments(): Promise<DocumentInfo[]> {
    return bridge().documents.list()
  },
  openDocument(path: string): Promise<OpenedDocument> {
    return bridge().documents.open(path)
  },
  saveDocument(path: string, content: string): Promise<DocumentInfo> {
    return bridge().documents.save(path, content)
  },
  createDocument(name: string): Promise<DocumentInfo> {
    return bridge().documents.create(name)
  },
  renameDocument(path: string, name: string): Promise<DocumentInfo> {
    return bridge().documents.rename(path, name)
  },
  /** 只把文档从侧栏列表移除，磁盘文件保持不动。 */
  hideDocument(path: string): Promise<void> {
    return bridge().documents.hide(path)
  },
  revealDocument(path: string): Promise<OpenResult> {
    return bridge().documents.reveal(path)
  },
  openLibrary(): Promise<OpenResult> {
    return bridge().documents.openLibrary()
  },
  takePendingDocuments(): Promise<string[]> {
    return bridge().documents.takePending()
  },
  onDocumentsAvailable(callback: () => void): () => void {
    return bridge().documents.onAvailable(callback)
  },

  // ------------------------------------------------------------ 图片
  saveImage(path: string, data: ArrayBuffer): Promise<SavePastedImageResult> {
    return bridge().images.save(path, data)
  },

  // ------------------------------------------------------------ 导出
  exportPdf(title: string, html: string): Promise<PdfExportResult> {
    return bridge().pdf.export(title, html)
  },
  pdfPayload(session: string): Promise<string | null> {
    return bridge().pdf.payload(session)
  },
  pdfReady(session: string): Promise<void> {
    return bridge().pdf.ready(session)
  }
}

export const screenshotBridge = {
  start(): Promise<OpenResult> {
    return bridge().screenshot.start()
  },
  getShortcut(): Promise<string | null> {
    return bridge().screenshot.getShortcut()
  },
  getOverlayContext(
    sessionId: string,
    displayId: number
  ): Promise<ScreenshotOverlayContext | null> {
    return bridge().screenshot.getOverlayContext(sessionId, displayId)
  },
  lockDisplay(sessionId: string, displayId: number): void {
    bridge().screenshot.lockDisplay(sessionId, displayId)
  },
  overlayReady(sessionId: string, displayId: number): void {
    bridge().screenshot.overlayReady(sessionId, displayId)
  },
  finish(input: ScreenshotFinishInput): Promise<ScreenshotActionResult> {
    return bridge().screenshot.finish(input)
  },
  cancel(sessionId: string): void {
    bridge().screenshot.cancel(sessionId)
  },
  copyText(text: string): Promise<OpenResult> {
    return bridge().screenshot.copyText(text)
  },
  getPinContext(id: string): Promise<ScreenshotPinContext | null> {
    return bridge().screenshot.getPinContext(id)
  },
  pinAction(input: ScreenshotPinActionInput): Promise<ScreenshotPinActionResult> {
    return bridge().screenshot.pinAction(input)
  },
  pinMove(input: ScreenshotPinMoveInput): void {
    bridge().screenshot.pinMove(input)
  },
  pinZoom(input: ScreenshotPinZoomInput): Promise<ScreenshotPinZoomResult> {
    return bridge().screenshot.pinZoom(input)
  }
}
