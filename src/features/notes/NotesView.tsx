import { useDeferredValue, useEffect, useMemo, useRef, useState } from 'react'
import {
  Check,
  ChevronRight,
  Columns2,
  Eye,
  FileDown,
  FileText,
  FolderOpen,
  ListTree,
  LoaderCircle,
  PanelLeftClose,
  PanelLeftOpen,
  PencilLine,
  Plus,
  EyeOff
} from 'lucide-react'
import { createDocumentAssetUrl, createImageMarkdown } from '@shared/assets'
import type { DocumentInfo } from '@shared/types'
import { useDocuments } from '../../app/DocumentsProvider'
import { Button } from '../../components/ui/Button'
import { ConfirmDialog } from '../../components/ui/ConfirmDialog'
import { EmptyState } from '../../components/ui/EmptyState'
import { IconButton } from '../../components/ui/IconButton'
import { Segmented, type SegmentedOption } from '../../components/ui/Segmented'
import { useToast } from '../../components/ui/Toast'
import { countCharacters, formatRelativeTime } from '../../lib/format'
import { renderMarkdown } from '../../lib/markdown'
import { parseOutline } from '../../lib/outline'
import { desktop } from '../../services/desktop'
import { MarkdownToolbar } from './MarkdownToolbar'
import './notes.css'

type EditorMode = 'edit' | 'split' | 'preview'
type RailMode = 'files' | 'outline'

const RAIL_MODE_KEY = 'qimu.notes.railMode'
const RAIL_COLLAPSED_KEY = 'qimu.notes.railCollapsed'

function readRailMode(): RailMode {
  try {
    return window.localStorage.getItem(RAIL_MODE_KEY) === 'outline' ? 'outline' : 'files'
  } catch {
    return 'files'
  }
}

function readRailPreference(): boolean {
  try {
    return window.localStorage.getItem(RAIL_COLLAPSED_KEY) === 'true'
  } catch {
    return false
  }
}

const MODE_OPTIONS: ReadonlyArray<SegmentedOption<EditorMode>> = [
  { value: 'edit', label: '编辑', icon: <PencilLine size={13} /> },
  { value: 'split', label: '双栏', icon: <Columns2 size={13} /> },
  { value: 'preview', label: '预览', icon: <Eye size={13} /> }
]

const CLIPBOARD_IMAGE_NAME = /\.(?:png|jpe?g|gif|webp|bmp|avif|ico)$/i

function clipboardImages(data: DataTransfer): File[] {
  const images: File[] = []
  for (const item of Array.from(data.items)) {
    if (item.kind !== 'file' || !item.type.startsWith('image/')) continue
    const file = item.getAsFile()
    if (file) images.push(file)
  }
  if (images.length > 0) return images

  for (const file of Array.from(data.files)) {
    if (file.type.startsWith('image/') || CLIPBOARD_IMAGE_NAME.test(file.name)) images.push(file)
  }
  return images
}

function documentStem(document: DocumentInfo): string {
  return document.name.replace(/\.(?:md|markdown)$/i, '')
}

export function NotesView(): React.JSX.Element {
  const {
    documents,
    activePath,
    activeDocument,
    content,
    loading,
    saveState,
    open,
    create,
    rename,
    hide,
    reveal,
    updateContent,
    saveNow,
    openLibraryFolder
  } = useDocuments()
  const { notify } = useToast()

  const [mode, setMode] = useState<EditorMode>('split')
  const [railMode, setRailMode] = useState<RailMode>(readRailMode)
  const [railCollapsed, setRailCollapsed] = useState(readRailPreference)
  const [deleteTarget, setDeleteTarget] = useState<DocumentInfo | null>(null)
  const [busy, setBusy] = useState(false)

  const titleRef = useRef<HTMLInputElement>(null)
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  const selectionRef = useRef({ start: 0, end: 0 })
  const contentRef = useRef('')
  const activePathRef = useRef<string | null>(null)
  const imagePasteQueue = useRef<Promise<void>>(Promise.resolve())

  contentRef.current = content
  activePathRef.current = activePath

  const outline = useMemo(() => parseOutline(content), [content])
  const deferredContent = useDeferredValue(content)
  const previewHtml = useMemo(() => {
    if (!activePath) return ''
    return renderMarkdown(deferredContent, {
      resolveImageSource: (source) => createDocumentAssetUrl(activePath, source)
    })
  }, [deferredContent, activePath])

  const characterCount = countCharacters(content)
  const lineCount = content ? content.split('\n').length : 0

  // 切换文件后把选择位置重置。
  useEffect(() => {
    selectionRef.current = { start: 0, end: 0 }
  }, [activePath])

  function setRail(next: RailMode): void {
    setRailMode(next)
    try {
      window.localStorage.setItem(RAIL_MODE_KEY, next)
    } catch {
      // 持久化失败不影响使用。
    }
  }

  function toggleRail(): void {
    const next = !railCollapsed
    setRailCollapsed(next)
    try {
      window.localStorage.setItem(RAIL_COLLAPSED_KEY, String(next))
    } catch {
      // 同上。
    }
  }

  function commitContent(next: string): void {
    contentRef.current = next
    updateContent(next)
  }

  function rememberSelection(): void {
    const textarea = textareaRef.current
    if (!textarea) return
    selectionRef.current = { start: textarea.selectionStart, end: textarea.selectionEnd }
  }

  function applyWrap(before: string, after: string, placeholder: string): void {
    const textarea = textareaRef.current
    const start = Math.min(textarea?.selectionStart ?? selectionRef.current.start, content.length)
    const end = Math.min(textarea?.selectionEnd ?? selectionRef.current.end, content.length)
    const selected = content.slice(start, end)
    const inner = selected || placeholder
    const next = `${content.slice(0, start)}${before}${inner}${after}${content.slice(end)}`
    commitContent(next)
    const nextStart = start + before.length
    const nextEnd = nextStart + inner.length
    selectionRef.current = { start: nextStart, end: nextEnd }
    window.requestAnimationFrame(() => {
      const target = textareaRef.current
      if (!target) return
      target.focus()
      target.setSelectionRange(nextStart, nextEnd)
    })
  }

  function applyPrefix(prefix: string): void {
    const textarea = textareaRef.current
    const start = Math.min(textarea?.selectionStart ?? selectionRef.current.start, content.length)
    const end = Math.min(textarea?.selectionEnd ?? selectionRef.current.end, content.length)
    const lineStart = content.lastIndexOf('\n', Math.max(0, start - 1)) + 1
    const lineBreak = content.indexOf('\n', end)
    const lineEnd = lineBreak === -1 ? content.length : lineBreak
    const segment = content.slice(lineStart, lineEnd)
    const affected = segment.split('\n').length
    const updated = segment
      .split('\n')
      .map((line) => (line.startsWith(prefix) ? line : `${prefix}${line}`))
      .join('\n')
    const next = `${content.slice(0, lineStart)}${updated}${content.slice(lineEnd)}`
    commitContent(next)
    const nextStart = start + prefix.length
    const nextEnd = end + prefix.length * affected
    selectionRef.current = { start: nextStart, end: nextEnd }
    window.requestAnimationFrame(() => {
      const target = textareaRef.current
      if (!target) return
      target.focus()
      target.setSelectionRange(nextStart, nextEnd)
    })
  }

  function insertTab(): void {
    const textarea = textareaRef.current
    const start = textarea?.selectionStart ?? content.length
    const end = textarea?.selectionEnd ?? content.length
    const next = `${content.slice(0, start)}  ${content.slice(end)}`
    commitContent(next)
    const position = start + 2
    selectionRef.current = { start: position, end: position }
    window.requestAnimationFrame(() => {
      const target = textareaRef.current
      target?.focus()
      target?.setSelectionRange(position, position)
    })
  }

  function handleEditorKeyDown(event: React.KeyboardEvent<HTMLTextAreaElement>): void {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
      event.preventDefault()
      void saveNow()
      return
    }
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'b') {
      event.preventDefault()
      applyWrap('**', '**', '加粗文字')
      return
    }
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'i') {
      event.preventDefault()
      applyWrap('*', '*', '斜体文字')
      return
    }
    if (event.key === 'Tab') {
      event.preventDefault()
      insertTab()
    }
  }

  async function insertPastedImages(images: File[], targetPath: string): Promise<void> {
    const snippets: string[] = []
    for (const image of images) {
      try {
        const data = await image.arrayBuffer()
        const result = await desktop.saveImage(targetPath, data)
        if (!result.ok || !result.relativePath) {
          notify(result.message ?? '图片保存失败。', 'error')
          continue
        }
        snippets.push(createImageMarkdown(result.relativePath))
      } catch (error) {
        console.error('Unable to save pasted image:', error)
        notify('图片保存失败，请稍后重试。', 'error')
      }
    }
    if (snippets.length === 0) return
    if (activePathRef.current !== targetPath) {
      notify('图片已保存，但当前文档已经切换，未插入正文。', 'info')
      return
    }

    const current = contentRef.current
    const textarea = textareaRef.current
    const sameView = textarea !== null && textarea.value === current
    const start = Math.min(
      sameView ? textarea.selectionStart : selectionRef.current.start,
      current.length
    )
    const end = Math.min(
      Math.max(sameView ? textarea.selectionEnd : selectionRef.current.end, start),
      current.length
    )
    const before = current.slice(0, start)
    const after = current.slice(end)
    const block = snippets.join('\n\n')
    const prefix = before && !before.endsWith('\n\n') ? (before.endsWith('\n') ? '\n' : '\n\n') : ''
    const suffix = after && !after.startsWith('\n\n') ? (after.startsWith('\n') ? '\n' : '\n\n') : ''
    commitContent(`${before}${prefix}${block}${suffix}${after}`)

    const caret = start + prefix.length + block.length
    selectionRef.current = { start: caret, end: caret }
    window.requestAnimationFrame(() => {
      const element = textareaRef.current
      if (!element) return
      element.focus()
      element.setSelectionRange(caret, caret)
    })
  }

  async function handleEditorPaste(event: React.ClipboardEvent<HTMLTextAreaElement>): Promise<void> {
    const images = clipboardImages(event.clipboardData)
    if (images.length === 0) return
    const target = activePathRef.current
    if (!target) return
    event.preventDefault()
    const task = imagePasteQueue.current
      .catch(() => undefined)
      .then(() => insertPastedImages(images, target))
    imagePasteQueue.current = task.catch(() => undefined)
    await task
  }

  /** 大纲点击：把光标移到对应行并滚动过去。 */
  function jumpToLine(line: number): void {
    const textarea = textareaRef.current
    if (!textarea || mode === 'preview') {
      setMode('split')
      window.requestAnimationFrame(() => jumpToLine(line))
      return
    }
    const lines = content.split('\n')
    let offset = 0
    for (let index = 0; index < line && index < lines.length; index += 1) {
      offset += (lines[index] ?? '').length + 1
    }
    textarea.focus()
    textarea.setSelectionRange(offset, offset)
    const ratio = line / Math.max(1, lines.length)
    textarea.scrollTop = ratio * Math.max(0, textarea.scrollHeight - textarea.clientHeight)
  }

  async function handleCreate(): Promise<void> {
    setBusy(true)
    try {
      await create()
      setRailMode('files')
    } finally {
      setBusy(false)
    }
  }

  async function commitTitle(): Promise<void> {
    const input = titleRef.current
    if (!input || !activeDocument) return
    const next = input.value.trim()
    if (!next || next === documentStem(activeDocument)) return
    await rename(next)
  }

  async function exportPdf(): Promise<void> {
    if (!activeDocument) return
    setBusy(true)
    try {
      // previewHtml 是正文的 HTML 片段，打印页负责套上排版样式。
      const result = await desktop.exportPdf(documentStem(activeDocument), previewHtml)
      if (result.canceled) return
      if (!result.ok) {
        notify(result.message ?? '导出 PDF 失败。', 'error')
        return
      }
      notify(`已导出到 ${result.path ?? ''}`, 'success')
    } catch (error) {
      console.error('Unable to export PDF:', error)
      notify('导出 PDF 失败。', 'error')
    } finally {
      setBusy(false)
    }
  }

  function handlePreviewClick(event: React.MouseEvent<HTMLDivElement>): void {
    const anchor = (event.target as HTMLElement).closest('a')
    if (!anchor) return
    event.preventDefault()
    const href = anchor.getAttribute('href')
    if (!href || !/^https?:\/\//i.test(href)) return
    void desktop.openExternal(href).then((result) => {
      if (!result.ok) notify(result.message ?? '暂时无法打开这个链接。', 'error')
    })
  }

  async function confirmDelete(): Promise<void> {
    if (!deleteTarget) return
    const target = deleteTarget
    setDeleteTarget(null)
    await hide(target.path)
    notify('已从列表移除，文件仍在磁盘上', 'success')
  }

  const activeStem = activeDocument ? documentStem(activeDocument) : ''

  return (
    <div className="notes-page">
      {documents.length === 0 && !loading ? (
        <div className="notes-empty-screen">
          <EmptyState
            icon={<FileText size={25} strokeWidth={1.65} />}
            title="列表里还没有文件"
            description="新建一页空白文档开始书写，或用系统里的 Markdown 文件打开它。列表只是视图，文件始终在磁盘上，从文件夹里打开就会回到列表。"
            action={
              <Button variant="soft" icon={<Plus size={15} />} onClick={() => void handleCreate()}>
                新建第一篇文档
              </Button>
            }
          />
        </div>
      ) : (
        <div className={`notes-workbench${railCollapsed ? ' is-rail-collapsed' : ''}`}>
          <aside className="note-rail" aria-label="文件与大纲" aria-hidden={railCollapsed}>
            <div className="note-rail__top">
              <div className="note-rail__tabs" role="tablist" aria-label="侧栏视图">
                <button
                  type="button"
                  role="tab"
                  aria-selected={railMode === 'files'}
                  className={`note-rail__tab${railMode === 'files' ? ' is-active' : ''}`}
                  onClick={() => setRail('files')}
                >
                  <FileText size={13} />
                  文件
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={railMode === 'outline'}
                  className={`note-rail__tab${railMode === 'outline' ? ' is-active' : ''}`}
                  onClick={() => setRail('outline')}
                >
                  <ListTree size={13} />
                  大纲
                </button>
              </div>
              <IconButton
                label="收起侧栏"
                icon={<PanelLeftClose size={17} />}
                onClick={toggleRail}
              />
            </div>

            <div className="note-rail__list" role="list" aria-label="文档列表">
              {railMode === 'files' ? (
                <>
                  {documents.map((document) => (
                    <button
                      key={document.path}
                      type="button"
                      role="listitem"
                      className={`note-rail-item${document.path === activePath ? ' is-active' : ''}`}
                      title={document.path}
                      onClick={() => void open(document.path)}
                    >
                      <span className="note-rail-item__title-row">
                        <span className="note-rail-item__title">{documentStem(document)}</span>
                        <span className="note-rail-item__time">
                          {formatRelativeTime(document.modifiedAt)}
                        </span>
                      </span>
                      <span className="note-rail-item__excerpt">{document.dir}</span>
                    </button>
                  ))}
                  <button
                    type="button"
                    className="note-rail__add"
                    onClick={() => void handleCreate()}
                    disabled={busy}
                  >
                    <Plus size={13} />
                    新建文件
                  </button>
                </>
              ) : outline.length > 0 ? (
                <div className="note-outline">
                  {outline.map((item, index) => (
                    <button
                      key={`${item.line}-${index}`}
                      type="button"
                      className="note-outline__item"
                      style={{ paddingLeft: 10 + (item.level - 1) * 14 }}
                      title={item.text}
                      onClick={() => jumpToLine(item.line)}
                    >
                      <ChevronRight size={11} className="note-outline__bullet" />
                      <span>{item.text}</span>
                    </button>
                  ))}
                </div>
              ) : (
                <p className="note-outline__empty">这篇文档还没有标题。</p>
              )}
            </div>

            <div className="note-rail__footer">
              <span>
                {documents.length} 个文件
                {railMode === 'outline' ? ` · ${outline.length} 个标题` : ''}
              </span>
              <button
                type="button"
                className="note-rail__folder"
                title="打开笔记库文件夹"
                onClick={() => void openLibraryFolder()}
              >
                <FolderOpen size={11} aria-hidden="true" />
                笔记库
              </button>
            </div>
          </aside>

          <section className="note-editor">
            {activeDocument ? (
              <>
                <header className="note-editor__header">
                  <div className="note-editor__heading">
                    {railCollapsed ? (
                      <IconButton
                        label="展开侧栏"
                        icon={<PanelLeftOpen size={17} />}
                        className="note-editor__rail-open"
                        onClick={toggleRail}
                      />
                    ) : null}
                    <div className="note-editor__title-wrap" title={activeDocument.path}>
                      <input
                        ref={titleRef}
                        key={activeDocument.path}
                        defaultValue={activeStem}
                        maxLength={120}
                        className="note-editor__title"
                        placeholder="文件名"
                        aria-label="文件名"
                        onBlur={() => void commitTitle()}
                        onKeyDown={(event) => {
                          if (event.key === 'Enter') {
                            event.preventDefault()
                            event.currentTarget.blur()
                          }
                        }}
                      />
                      <span className="note-editor__meta note-editor__meta--path">
                        {activeDocument.dir}
                      </span>
                    </div>
                  </div>
                  <div className="note-editor__actions">
                    <IconButton
                      label="新建文件"
                      icon={<Plus size={16} />}
                      variant="soft"
                      onClick={() => void handleCreate()}
                    />
                    <IconButton
                      label="导出 PDF"
                      icon={<FileDown size={16} />}
                      onClick={() => void exportPdf()}
                    />
                    <IconButton
                      label="在文件夹中显示"
                      icon={<FolderOpen size={16} />}
                      onClick={() => void reveal(activeDocument.path)}
                    />
                    <IconButton
                      label="从列表中移除"
                      icon={<EyeOff size={15} />}
                      variant="danger"
                      onClick={() => setDeleteTarget(activeDocument)}
                    />
                  </div>
                </header>

                <div className="note-editor__toolbar">
                  <MarkdownToolbar
                    onWrap={applyWrap}
                    onPrefix={applyPrefix}
                    disabled={mode === 'preview'}
                  />
                  <Segmented
                    value={mode}
                    options={MODE_OPTIONS}
                    onChange={setMode}
                    label="编辑视图"
                    compact
                  />
                </div>

                <div className={`note-surface note-surface--${mode}`}>
                  {mode !== 'preview' ? (
                    <div className="editor-pane">
                      <textarea
                        ref={textareaRef}
                        value={content}
                        className="note-textarea"
                        placeholder="从这里开始书写…"
                        aria-label="Markdown 内容"
                        spellCheck={false}
                        onSelect={rememberSelection}
                        onClick={rememberSelection}
                        onKeyUp={rememberSelection}
                        onPaste={(event) => {
                          void handleEditorPaste(event)
                        }}
                        onChange={(event) => {
                          commitContent(event.target.value)
                          rememberSelection()
                        }}
                        onKeyDown={handleEditorKeyDown}
                      />
                    </div>
                  ) : null}

                  {mode !== 'edit' ? (
                    <div className="preview-pane" onClick={handlePreviewClick}>
                      {previewHtml ? (
                        <div
                          className="markdown-body"
                          dangerouslySetInnerHTML={{ __html: previewHtml }}
                        />
                      ) : (
                        <div className="preview-empty">
                          <Eye size={20} strokeWidth={1.55} />
                          <p>预览会在这里出现</p>
                          <span>开始书写，看见文字逐渐成形。</span>
                        </div>
                      )}
                    </div>
                  ) : null}
                </div>

                <footer className="note-editor__footer">
                  <span>{characterCount} 字</span>
                  <span className="note-editor__footer-dot">·</span>
                  <span>{lineCount} 行</span>
                  <span className="note-editor__footer-spacer" />
                  <span className={`note-save-state note-save-state--${saveState}`} aria-live="polite">
                    {saveState === 'saving' ? (
                      <LoaderCircle size={12} className="spin" />
                    ) : saveState === 'error' ? (
                      <span className="note-save-state__dot is-error" />
                    ) : (
                      <Check size={12} />
                    )}
                    {saveState === 'saving' ? '写入文件' : saveState === 'error' ? '保存失败' : '已保存到文件'}
                  </span>
                  <span className="note-editor__footer-dot">·</span>
                  <span className="note-editor__shortcut">
                    <kbd>Ctrl</kbd> + <kbd>S</kbd> 保存
                  </span>
                </footer>
              </>
            ) : (
              <div className="note-editor__placeholder">
                {loading ? '正在读取…' : '从左侧选择一个文件'}
              </div>
            )}
          </section>
        </div>
      )}

      <ConfirmDialog
        open={deleteTarget !== null}
        title="从列表中移除？"
        description={
          deleteTarget
            ? `「${documentStem(deleteTarget)}」只会从左侧列表消失，磁盘上的 .md 和图片目录都会保留；以后从笔记库文件夹再打开就会回到列表。`
            : ''
        }
        onConfirm={() => void confirmDelete()}
        onClose={() => setDeleteTarget(null)}
      />

    </div>
  )
}
