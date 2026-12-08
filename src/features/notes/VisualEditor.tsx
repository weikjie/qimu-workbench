import {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useRef,
  useState
} from 'react'
import {
  caretTextOffset,
  closestWithin,
  createEditorHtml,
  directBlock,
  insertNodeAtCaret,
  insertTextAtCaret,
  isCaretAtEnd,
  placeCaret,
  placeCaretAtTextOffset,
  placeCaretInText,
  selectElementContents,
  serializeEditorMarkdown,
  type VisualCommand,
  type VisualEditorApi
} from './visual-editor'

interface HistoryEntry {
  markdown: string
  offset: number
}

interface VisualEditorProps {
  markdown: string
  onChange: (next: string) => void
  resolveImageSource?: (source: string) => string | null
  /** 返回图片相对笔记库的路径；用于把粘贴的图片插进正文。 */
  onPasteImages?: (files: File[]) => Promise<string[]>
  onOpenLink?: (href: string) => void
  placeholder?: string
}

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

function parsePipeCells(text: string): string[] | null {
  const trimmed = text.trim()
  if (trimmed.includes('\n')) return null
  if (!trimmed.startsWith('|') || !trimmed.endsWith('|')) return null
  return trimmed
    .slice(1, -1)
    .split('|')
    .map((cell) => cell.trim())
}

function createCell(tag: 'th' | 'td', text = ''): HTMLTableCellElement {
  const cell = document.createElement(tag)
  if (text) cell.textContent = text
  else cell.appendChild(document.createElement('br'))
  return cell
}

function buildTable(columns: number, bodyRows: number, headers: string[] = []): HTMLTableElement {
  const table = document.createElement('table')
  const headRow = table.createTHead().insertRow()
  for (let index = 0; index < columns; index += 1) {
    headRow.appendChild(createCell('th', headers[index] ?? ''))
  }
  const body = table.createTBody()
  for (let row = 0; row < bodyRows; row += 1) {
    const tr = body.insertRow()
    for (let column = 0; column < columns; column += 1) tr.appendChild(createCell('td'))
  }
  return table
}

function appendTableRow(table: HTMLTableElement): HTMLTableRowElement {
  const body = table.tBodies[0] ?? table.createTBody()
  const columns = table.rows[0]?.cells.length ?? 1
  const row = body.insertRow()
  for (let index = 0; index < columns; index += 1) row.appendChild(createCell('td'))
  return row
}

function tableCells(table: HTMLTableElement): HTMLTableCellElement[] {
  return Array.from(table.rows).flatMap((row) => Array.from(row.cells))
}

function focusTableCell(cell: Element | null | undefined): void {
  if (!(cell instanceof HTMLTableCellElement)) return
  if (!cell.firstChild) cell.appendChild(document.createElement('br'))
  placeCaret(cell, true)
}

function createTaskCheckbox(checked: boolean): HTMLInputElement {
  const input = document.createElement('input')
  input.type = 'checkbox'
  input.checked = checked
  input.setAttribute('contenteditable', 'false')
  return input
}

function createTaskItem(checked: boolean): HTMLLIElement {
  const item = document.createElement('li')
  const input = createTaskCheckbox(checked)
  item.append(input, document.createTextNode(' '), document.createElement('br'))
  return item
}

export const VisualEditor = forwardRef<VisualEditorApi, VisualEditorProps>(function VisualEditor(
  {
    markdown,
    onChange,
    resolveImageSource,
    onPasteImages,
    onOpenLink,
    placeholder = '从这里开始书写…'
  },
  ref
): React.JSX.Element {
  const rootRef = useRef<HTMLDivElement | null>(null)
  const onChangeRef = useRef(onChange)
  const onPasteImagesRef = useRef(onPasteImages)
  const onOpenLinkRef = useRef(onOpenLink)
  const resolveImageSourceRef = useRef(resolveImageSource)
  const lastMarkdownRef = useRef(markdown)
  const composingRef = useRef(false)
  const emptyRef = useRef(markdown.trim().length === 0)
  const caretOffsetRef = useRef(0)
  const historyPastRef = useRef<HistoryEntry[]>([])
  const historyFutureRef = useRef<HistoryEntry[]>([])
  const historyBatchRef = useRef({ last: 0, start: 0 })
  const [empty, setEmpty] = useState(emptyRef.current)
  const [html, setHtml] = useState(() =>
    createEditorHtml(markdown, { resolveImageSource })
  )

  onChangeRef.current = onChange
  onPasteImagesRef.current = onPasteImages
  onOpenLinkRef.current = onOpenLink
  resolveImageSourceRef.current = resolveImageSource

  const updateEmpty = useCallback((next: boolean): void => {
    if (emptyRef.current === next) return
    emptyRef.current = next
    setEmpty(next)
  }, [])

  // 外部改内容（切换文件、切回默认模式）时重渲染；自己输入引起的更新不回写 DOM。
  useEffect(() => {
    if (markdown === lastMarkdownRef.current) return
    lastMarkdownRef.current = markdown
    const nextHtml = createEditorHtml(markdown, { resolveImageSource })
    // 直接重置 DOM：用户改过内容后，React 的 html 字符串可能恰好与上次相同，
    // 只靠 dangerouslySetInnerHTML diff 不足以清掉旧内容。
    if (rootRef.current) rootRef.current.innerHTML = nextHtml
    setHtml(nextHtml)
    updateEmpty(!markdown.trim())
  }, [markdown, resolveImageSource, updateEmpty])

  const sync = useCallback((): string => {
    const root = rootRef.current
    if (!root) return lastMarkdownRef.current
    const next = serializeEditorMarkdown(root)
    const changed = next !== lastMarkdownRef.current
    lastMarkdownRef.current = next
    updateEmpty(next.trim().length === 0)
    if (changed) onChangeRef.current(next)
    return next
  }, [updateEmpty])

  /**
   * contentEditable 原生的撤销栈不认识我们手动做的块转换，所以在 Markdown 层自己
   * 记历史：连续输入合并成一批（最多 4 秒），块级操作单独一批。
   */
  const recordHistory = useCallback((force: boolean): void => {
    const now = performance.now()
    const batch = historyBatchRef.current
    const withinBatch = batch.last !== 0 && now - batch.last < 600 && now - batch.start < 4000
    if (!force && withinBatch) {
      historyBatchRef.current = { start: batch.start, last: now }
      return
    }
    historyBatchRef.current = { start: now, last: now }
    historyPastRef.current.push({
      markdown: lastMarkdownRef.current,
      offset: caretOffsetRef.current
    })
    if (historyPastRef.current.length > 120) historyPastRef.current.shift()
    let total = historyPastRef.current.reduce((sum, entry) => sum + entry.markdown.length, 0)
    while (total > 4_000_000 && historyPastRef.current.length > 8) {
      const removed = historyPastRef.current.shift()
      total -= removed?.markdown.length ?? 0
    }
    historyFutureRef.current = []
  }, [])

  const restoreHistory = useCallback(
    (entry: HistoryEntry): void => {
      const root = rootRef.current
      if (!root) return
      const nextHtml = createEditorHtml(entry.markdown, {
        resolveImageSource: resolveImageSourceRef.current
      })
      root.innerHTML = nextHtml
      setHtml(nextHtml)
      lastMarkdownRef.current = entry.markdown
      updateEmpty(!entry.markdown.trim())
      onChangeRef.current(entry.markdown)
      placeCaretAtTextOffset(root, entry.offset)
      caretOffsetRef.current = entry.offset
      historyBatchRef.current = { last: 0, start: 0 }
      // React 提交新 html 后可能再写一次 innerHTML，插入点放到下一帧再确认一次。
      window.requestAnimationFrame(() => {
        const current = rootRef.current
        if (!current) return
        placeCaretAtTextOffset(current, entry.offset)
        caretOffsetRef.current = entry.offset
      })
    },
    [updateEmpty]
  )

  const undoEdit = useCallback((): void => {
    const entry = historyPastRef.current.pop()
    if (!entry) return
    historyFutureRef.current.push({
      markdown: lastMarkdownRef.current,
      offset: caretOffsetRef.current
    })
    restoreHistory(entry)
  }, [restoreHistory])

  const redoEdit = useCallback((): void => {
    const entry = historyFutureRef.current.pop()
    if (!entry) return
    historyPastRef.current.push({
      markdown: lastMarkdownRef.current,
      offset: caretOffsetRef.current
    })
    restoreHistory(entry)
  }, [restoreHistory])

  // 记住光标位置，供历史快照恢复时使用。
  useEffect(() => {
    const update = (): void => {
      const root = rootRef.current
      if (!root) return
      const selection = window.getSelection()
      if (!selection || selection.rangeCount === 0) return
      if (!root.contains(selection.anchorNode)) return
      caretOffsetRef.current = caretTextOffset(root)
    }
    document.addEventListener('selectionchange', update)
    return () => document.removeEventListener('selectionchange', update)
  }, [])

  const ensureBlock = useCallback((): HTMLElement | null => {
    const root = rootRef.current
    if (!root) return null
    root.focus()
    const selection = window.getSelection()
    const block =
      selection && selection.rangeCount > 0 && selection.anchorNode
        ? directBlock(selection.anchorNode, root)
        : null
    if (block) return block
    const last = root.lastElementChild
    if (last instanceof HTMLElement) {
      placeCaret(last, false)
      return last
    }
    const paragraph = document.createElement('p')
    paragraph.appendChild(document.createElement('br'))
    root.appendChild(paragraph)
    placeCaret(paragraph, true)
    return paragraph
  }, [])

  const replaceWithParagraph = useCallback((block: HTMLElement): void => {
    if (block.tagName === 'P') return
    const paragraph = document.createElement('p')
    while (block.firstChild) paragraph.appendChild(block.firstChild)
    if (!paragraph.firstChild) paragraph.appendChild(document.createElement('br'))
    block.replaceWith(paragraph)
    placeCaret(paragraph, false)
  }, [])

  const setHeading = useCallback(
    (level: number): void => {
      const block = ensureBlock()
      if (!block || !block.parentElement) return
      const isHeading = /^H[1-6]$/.test(block.tagName)
      const editable = block.tagName === 'P' || block.tagName === 'DIV' || isHeading
      if (level === 0 ? !isHeading : !editable) return
      recordHistory(true)
      if (level === 0) {
        replaceWithParagraph(block)
      } else if (isHeading && block.tagName === `H${level}`) {
        replaceWithParagraph(block)
      } else if (editable) {
        const heading = document.createElement(`h${level}`)
        while (block.firstChild) heading.appendChild(block.firstChild)
        if (!heading.firstChild) heading.appendChild(document.createElement('br'))
        block.replaceWith(heading)
        placeCaret(heading, false)
      } else {
        return
      }
      sync()
    },
    [ensureBlock, recordHistory, replaceWithParagraph, sync]
  )

  const convertToList = useCallback(
    (kind: 'ul' | 'ol' | 'task'): void => {
      const block = ensureBlock()
      if (!block || !block.parentElement) return
      recordHistory(true)
      const tag = kind === 'ol' ? 'OL' : 'UL'

      if (block.tagName === 'UL' || block.tagName === 'OL') {
        if (kind === 'task') {
          for (const item of Array.from(block.querySelectorAll(':scope > li'))) {
            if (!(item instanceof HTMLElement) || item.querySelector('input[type="checkbox"]')) {
              continue
            }
            item.insertBefore(createTaskCheckbox(false), item.firstChild)
            item.insertBefore(document.createTextNode(' '), item.firstChild?.nextSibling ?? null)
          }
          const firstItem = block.querySelector('li')
          if (firstItem) placeCaret(firstItem, false)
        } else if (block.tagName !== tag) {
          const list = document.createElement(tag)
          while (block.firstChild) list.appendChild(block.firstChild)
          block.replaceWith(list)
          const firstItem = list.querySelector('li')
          if (firstItem) placeCaret(firstItem, false)
        }
        sync()
        return
      }

      if (!['P', 'DIV', 'H1', 'H2', 'H3', 'H4', 'H5', 'H6'].includes(block.tagName)) return

      const list = document.createElement(tag)
      const item = document.createElement('li')
      while (block.firstChild) item.appendChild(block.firstChild)
      if (kind === 'task') {
        item.insertBefore(createTaskCheckbox(false), item.firstChild)
        item.insertBefore(document.createTextNode(' '), item.firstChild?.nextSibling ?? null)
      }
      if (!item.firstChild) item.appendChild(document.createElement('br'))
      list.appendChild(item)
      block.replaceWith(list)
      placeCaret(item, false)
      sync()
    },
    [ensureBlock, recordHistory, sync]
  )

  const toggleQuote = useCallback((): void => {
    const block = ensureBlock()
    if (!block || !block.parentElement) return
    if (block.tagName === 'BLOCKQUOTE') {
      recordHistory(true)
      const source = block.querySelector('p') ?? block
      const paragraph = document.createElement('p')
      while (source.firstChild) paragraph.appendChild(source.firstChild)
      if (!paragraph.firstChild) paragraph.appendChild(document.createElement('br'))
      block.replaceWith(paragraph)
      placeCaret(paragraph, false)
      sync()
      return
    }
    if (!['P', 'DIV', 'H1', 'H2', 'H3', 'H4', 'H5', 'H6'].includes(block.tagName)) return
    recordHistory(true)
    const quote = document.createElement('blockquote')
    const paragraph = document.createElement('p')
    while (block.firstChild) paragraph.appendChild(block.firstChild)
    if (!paragraph.firstChild) paragraph.appendChild(document.createElement('br'))
    quote.appendChild(paragraph)
    block.replaceWith(quote)
    placeCaret(paragraph, false)
    sync()
  }, [ensureBlock, recordHistory, sync])

  const wrapSelection = useCallback(
    (wrapped: HTMLElement): boolean => {
      const root = rootRef.current
      const selection = window.getSelection()
      if (!root || !selection || selection.rangeCount === 0) return false
      const range = selection.getRangeAt(0)
      if (range.collapsed || !root.contains(range.commonAncestorContainer)) return false
      if (directBlock(range.startContainer, root) !== directBlock(range.endContainer, root)) {
        return false
      }
      wrapped.appendChild(range.extractContents())
      range.insertNode(wrapped)
      selectElementContents(wrapped)
      return true
    },
    []
  )

  const insertLink = useCallback((): void => {
    const root = rootRef.current
    if (!root) return
    root.focus()
    const href = window.prompt('链接地址', 'https://')
    const trimmed = href?.trim() ?? ''
    if (!trimmed) return
    recordHistory(true)
    const selection = window.getSelection()
    const selectedText =
      selection && selection.rangeCount > 0 && !selection.getRangeAt(0).collapsed
        ? selection.getRangeAt(0).toString()
        : ''
    const anchor = document.createElement('a')
    anchor.setAttribute('href', trimmed)
    anchor.setAttribute('title', trimmed)
    if (selectedText && wrapSelection(anchor)) {
      sync()
      return
    }
    anchor.textContent = '链接文字'
    insertNodeAtCaret(anchor)
    selectElementContents(anchor)
    sync()
  }, [recordHistory, sync, wrapSelection])

  const insertInlineCode = useCallback((): void => {
    const root = rootRef.current
    if (!root) return
    root.focus()
    recordHistory(true)
    const code = document.createElement('code')
    if (!wrapSelection(code)) {
      code.textContent = '代码'
      insertNodeAtCaret(code)
      selectElementContents(code)
    }
    sync()
  }, [recordHistory, sync, wrapSelection])

  const applyInlineCommand = useCallback(
    (command: 'bold' | 'italic' | 'strikeThrough'): void => {
      const root = rootRef.current
      if (!root) return
      root.focus()
      ensureBlock()
      recordHistory(true)
      try {
        document.execCommand(command)
      } catch {
        // 某些环境禁用 execCommand 时忽略，正文仍可继续输入。
      }
      sync()
    },
    [ensureBlock, recordHistory, sync]
  )

  const insertTable = useCallback(
    (rows: number, columns: number): void => {
      const root = rootRef.current
      if (!root) return
      root.focus()
      const block = ensureBlock()
      recordHistory(true)
      const columnCount = Math.max(1, Math.min(12, Math.round(columns)))
      const rowCount = Math.max(1, Math.min(50, Math.round(rows)))
      const table = buildTable(columnCount, Math.max(1, rowCount - 1))
      if (!block || !block.parentElement) {
        root.appendChild(table)
        const paragraph = document.createElement('p')
        paragraph.appendChild(document.createElement('br'))
        root.appendChild(paragraph)
      } else if (
        (block.tagName === 'P' || block.tagName === 'DIV') &&
        !(block.textContent ?? '').replace(/\u200b/g, '').trim()
      ) {
        block.replaceWith(table)
      } else {
        block.after(table)
      }
      const next = table.nextElementSibling
      if (!(next instanceof HTMLElement) || !['P', 'DIV'].includes(next.tagName)) {
        const paragraph = document.createElement('p')
        paragraph.appendChild(document.createElement('br'))
        table.after(paragraph)
      }
      focusTableCell(table.tHead?.rows[0]?.cells[0])
      sync()
    },
    [ensureBlock, recordHistory, sync]
  )

  const runCommand = useCallback(
    (command: VisualCommand): void => {
      switch (command) {
        case 'bold':
          applyInlineCommand('bold')
          break
        case 'italic':
          applyInlineCommand('italic')
          break
        case 'strike':
          applyInlineCommand('strikeThrough')
          break
        case 'inline-code':
          insertInlineCode()
          break
        case 'link':
          insertLink()
          break
        case 'quote':
          toggleQuote()
          break
        case 'unordered-list':
          convertToList('ul')
          break
        case 'ordered-list':
          convertToList('ol')
          break
        case 'task-list':
          convertToList('task')
          break
      }
    },
    [applyInlineCommand, convertToList, insertInlineCode, insertLink, toggleQuote]
  )

  const jumpToLine = useCallback((line: number): void => {
    const root = rootRef.current
    if (!root) return
    const blocks = Array.from(root.children).filter(
      (element): element is HTMLElement => element instanceof HTMLElement
    )
    let target: HTMLElement | null = blocks[0] ?? null
    for (const block of blocks) {
      const start = Number.parseInt(block.dataset.mdLine ?? '', 10)
      if (!Number.isFinite(start)) continue
      if (start <= line) target = block
      else break
    }
    if (!target) return
    root.focus()
    if (target.tagName === 'UL' || target.tagName === 'OL') {
      const item = target.querySelector('li')
      if (item instanceof HTMLElement) placeCaret(item, true)
    } else if (target.tagName === 'TABLE') {
      focusTableCell(target.querySelector('td, th'))
    } else if (target.tagName === 'PRE') {
      const code = target.querySelector('code') ?? target
      if (code instanceof HTMLElement) placeCaret(code, true)
    } else {
      placeCaret(target, true)
    }
    target.scrollIntoView({ block: 'center', behavior: 'smooth' })
  }, [])

  useImperativeHandle(
    ref,
    () => ({
      focus: () => {
        rootRef.current?.focus()
      },
      jumpToLine,
      command: runCommand,
      setHeading,
      insertTable
    }),
    [jumpToLine, runCommand, setHeading, insertTable]
  )

  const applySpaceRule = useCallback((): void => {
    const root = rootRef.current
    const selection = window.getSelection()
    if (!root || !selection || selection.rangeCount === 0 || !selection.isCollapsed) return
    const anchor = selection.anchorNode
    if (!anchor) return

    // `- ` 先变成列表；继续输入 `[ ]` 再按空格时补上复选框。
    const listItem = closestWithin(anchor, 'li', root)
    if (listItem && isCaretAtEnd(listItem)) {
      const text = (listItem.textContent ?? '').replace(/[\u00a0\u200b]/g, ' ').trim()
      if (/^\[[ xX]?\]$/.test(text)) {
        const checked = /\[[xX]\]/.test(text)
        listItem.textContent = ''
        const space = document.createTextNode(' ')
        listItem.append(createTaskCheckbox(checked), space, document.createElement('br'))
        placeCaretInText(space, 1)
        return
      }
    }

    const block = directBlock(anchor, root)
    if (!block || block.parentElement !== root) return
    if (!isCaretAtEnd(block)) return
    const text = (block.textContent ?? '').replace(/[\u00a0\u200b]/g, ' ').trim()

    const heading = /^(#{1,6})$/.exec(text)
    if (heading) {
      const element = document.createElement(`h${heading[1].length}`)
      element.appendChild(document.createElement('br'))
      block.replaceWith(element)
      placeCaret(element, true)
      return
    }

    if (text === '>') {
      const quote = document.createElement('blockquote')
      const paragraph = document.createElement('p')
      paragraph.appendChild(document.createElement('br'))
      quote.appendChild(paragraph)
      block.replaceWith(quote)
      placeCaret(paragraph, true)
      return
    }

    if (text === '-' || text === '*' || text === '+') {
      if (block.tagName !== 'P' && block.tagName !== 'DIV') return
      const list = document.createElement('ul')
      const item = document.createElement('li')
      item.appendChild(document.createElement('br'))
      list.appendChild(item)
      block.replaceWith(list)
      placeCaret(item, true)
      return
    }

    const ordered = /^(\d{1,9})\.$/.exec(text)
    if (ordered) {
      if (block.tagName !== 'P' && block.tagName !== 'DIV') return
      const list = document.createElement('ol')
      if (ordered[1] !== '1') list.setAttribute('start', ordered[1]!)
      const item = document.createElement('li')
      item.appendChild(document.createElement('br'))
      list.appendChild(item)
      block.replaceWith(list)
      placeCaret(item, true)
      return
    }
  }, [])

  const handleEnter = useCallback(
    (event: React.KeyboardEvent<HTMLDivElement>): boolean => {
      const root = rootRef.current
      const selection = window.getSelection()
      if (!root || !selection || selection.rangeCount === 0 || !selection.anchorNode) return false
      const anchor = selection.anchorNode

      const cell = closestWithin(anchor, 'td, th', root)
      if (cell) {
        const table = cell.closest('table')
        if (!(table instanceof HTMLTableElement)) return false
        event.preventDefault()
        const row = cell.parentElement as HTMLTableRowElement
        const column = Array.from(row.cells).indexOf(cell as HTMLTableCellElement)
        const rows = Array.from(table.rows)
        const rowIndex = rows.indexOf(row)
        const targetRow = rows[rowIndex + 1] ?? appendTableRow(table)
        focusTableCell(targetRow.cells[column] ?? targetRow.cells[targetRow.cells.length - 1])
        sync()
        return true
      }

      const pre = closestWithin(anchor, 'pre', root)
      if (pre) {
        event.preventDefault()
        insertTextAtCaret('\n')
        sync()
        return true
      }

      const listItem = closestWithin(anchor, 'li', root)
      if (listItem) {
        const hasCheckbox = Array.from(listItem.children).some(
          (child) => child instanceof HTMLInputElement && child.type === 'checkbox'
        )
        if (hasCheckbox) {
          event.preventDefault()
          const next = createTaskItem(false)
          listItem.after(next)
          const space = next.childNodes[1]
          if (space instanceof Text) placeCaretInText(space, space.length)
          sync()
          return true
        }
        return false
      }

      const block = directBlock(anchor, root)
      if (!block) return false
      const text = (block.textContent ?? '').replace(/\u200b/g, '').trim()

      if ((block.tagName === 'P' || block.tagName === 'DIV') && text.startsWith('|')) {
        const cells = parsePipeCells(text)
        if (cells && cells.length > 0) {
          event.preventDefault()
          const table = buildTable(cells.length, 1, cells)
          block.replaceWith(table)
          const paragraph = document.createElement('p')
          paragraph.appendChild(document.createElement('br'))
          table.after(paragraph)
          focusTableCell(table.tBodies[0]?.rows[0]?.cells[0])
          sync()
          return true
        }
      }

      if ((block.tagName === 'P' || block.tagName === 'DIV') && /^```[\w#+.-]*$/.test(text)) {
        event.preventDefault()
        const language = text.slice(3).trim()
        const codeBlock = document.createElement('pre')
        const code = document.createElement('code')
        if (language) code.className = `language-${language}`
        code.appendChild(document.createElement('br'))
        codeBlock.appendChild(code)
        block.replaceWith(codeBlock)
        const paragraph = document.createElement('p')
        paragraph.appendChild(document.createElement('br'))
        codeBlock.after(paragraph)
        placeCaret(code, true)
        sync()
        return true
      }

      if (/^H[1-6]$/.test(block.tagName)) {
        event.preventDefault()
        if (!(block.textContent ?? '').replace(/\u200b/g, '').trim()) {
          const paragraph = document.createElement('p')
          paragraph.appendChild(document.createElement('br'))
          block.replaceWith(paragraph)
          placeCaret(paragraph, true)
        } else {
          const range = selection.getRangeAt(0)
          const tail = range.cloneRange()
          tail.selectNodeContents(block)
          tail.setStart(range.endContainer, range.endOffset)
          const fragment = tail.extractContents()
          const paragraph = document.createElement('p')
          paragraph.appendChild(fragment)
          if (!paragraph.firstChild) paragraph.appendChild(document.createElement('br'))
          block.after(paragraph)
          placeCaret(paragraph, true)
        }
        sync()
        return true
      }

      return false
    },
    [sync]
  )

  const handleTab = useCallback(
    (event: React.KeyboardEvent<HTMLDivElement>): boolean => {
      const root = rootRef.current
      const selection = window.getSelection()
      if (!root || !selection || selection.rangeCount === 0 || !selection.anchorNode) return false
      const anchor = selection.anchorNode

      const cell = closestWithin(anchor, 'td, th', root)
      if (cell) {
        const table = cell.closest('table')
        if (!(table instanceof HTMLTableElement)) return false
        event.preventDefault()
        recordHistory(true)
        const cells = tableCells(table)
        const index = cells.indexOf(cell as HTMLTableCellElement)
        if (index < 0) return false
        if (event.shiftKey) {
          if (index > 0) focusTableCell(cells[index - 1])
        } else if (index === cells.length - 1) {
          const row = appendTableRow(table)
          focusTableCell(row.cells[0])
        } else {
          focusTableCell(cells[index + 1])
        }
        return true
      }

      const pre = closestWithin(anchor, 'pre', root)
      if (pre) {
        event.preventDefault()
        recordHistory(true)
        insertTextAtCaret('  ')
        sync()
        return true
      }

      const listItem = closestWithin(anchor, 'li', root)
      if (listItem) {
        event.preventDefault()
        recordHistory(true)
        try {
          document.execCommand(event.shiftKey ? 'outdent' : 'indent')
        } catch {
          // 缩进失败就不处理。
        }
        sync()
        return true
      }

      return false
    },
    [recordHistory, sync]
  )

  const handleKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLDivElement>): void => {
      if (event.nativeEvent.isComposing || composingRef.current) return
      const modifier = event.ctrlKey || event.metaKey
      if (modifier && !event.altKey && event.key.toLowerCase() === 'z') {
        event.preventDefault()
        if (event.shiftKey) redoEdit()
        else undoEdit()
        return
      }
      if (modifier && !event.altKey && event.key.toLowerCase() === 'y') {
        event.preventDefault()
        redoEdit()
        return
      }
      if (
        ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown'].includes(
          event.key
        )
      ) {
        historyBatchRef.current = { last: 0, start: 0 }
      }
      if (modifier && !event.altKey && !event.shiftKey && /^[0-6]$/.test(event.key)) {
        event.preventDefault()
        setHeading(Number(event.key))
        return
      }
      if (modifier && !event.altKey && event.key.toLowerCase() === 'b') {
        event.preventDefault()
        applyInlineCommand('bold')
        return
      }
      if (modifier && !event.altKey && event.key.toLowerCase() === 'i') {
        event.preventDefault()
        applyInlineCommand('italic')
        return
      }
      if (modifier && !event.altKey && event.key.toLowerCase() === 'k') {
        event.preventDefault()
        insertLink()
        return
      }
      if (event.key === 'Enter' && !event.shiftKey && !modifier) {
        recordHistory(true)
        handleEnter(event)
        return
      }
      if (event.key === 'Tab') {
        handleTab(event)
      }
    },
    [
      applyInlineCommand,
      handleEnter,
      handleTab,
      insertLink,
      recordHistory,
      redoEdit,
      setHeading,
      undoEdit
    ]
  )

  const applyInlineRule = useCallback((): boolean => {
    const root = rootRef.current
    const selection = window.getSelection()
    if (!root || !selection || !selection.isCollapsed) return false
    const node = selection.anchorNode
    if (!(node instanceof Text)) return false
    // 代码块/行内代码里不再做 Markdown 自动格式化。
    if (closestWithin(node, 'pre, code', root)) return false
    const offset = selection.anchorOffset
    const text = node.nodeValue ?? ''
    if (offset <= 0) return false
    const before = text.slice(0, offset)

    const rules: Array<{ pattern: RegExp; tag: string }> = [
      { pattern: /\*\*(\S(?:[^*\n]*\S)?)\*\*$/, tag: 'strong' },
      { pattern: /~~(\S(?:[^~\n]*\S)?)~~$/, tag: 'del' },
      { pattern: /`(\S(?:[^`\n]*\S)?)`$/, tag: 'code' },
      { pattern: /\*(\S(?:[^*\n]*\S)?)\*$/, tag: 'em' }
    ]

    const apply = (match: RegExpExecArray, tag: string, inner: string, href?: string): boolean => {
      if (!root.contains(node)) return false
      const range = document.createRange()
      range.setStart(node, offset - match[0].length)
      range.setEnd(node, offset)
      range.deleteContents()
      const wrapper = document.createElement(tag)
      if (tag === 'a' && href) wrapper.setAttribute('href', href)
      wrapper.textContent = inner
      range.insertNode(wrapper)
      // 浏览器会把「元素末尾的插入点」归一化进元素内部，导致后续输入继续加粗/斜体。
      // 用零宽空格把插入点撑到元素外，序列化时会剔除它。
      const spacer = document.createTextNode('\u200b')
      wrapper.after(spacer)
      const after = document.createRange()
      after.setStart(spacer, 1)
      after.collapse(true)
      selection.removeAllRanges()
      selection.addRange(after)
      return true
    }

    for (const rule of rules) {
      const match = rule.pattern.exec(before)
      if (match) return apply(match, rule.tag, match[1] ?? '')
    }

    const link = /\[([^\]\n]+)\]\(([^()\s]+)\)$/.exec(before)
    if (link) return apply(link, 'a', link[1] ?? '', link[2] ?? '')
    return false
  }, [])

  const handleInput = useCallback(
    (event: React.FormEvent<HTMLDivElement>): void => {
      if (composingRef.current) return
      recordHistory(false)
      const native = event.nativeEvent as InputEvent
      if (native.inputType === 'insertText') {
        applyInlineRule()
      }
      if (native.inputType === 'insertText' && native.data === ' ') {
        applySpaceRule()
      }
      sync()
      const root = rootRef.current
      if (root) caretOffsetRef.current = caretTextOffset(root)
    },
    [applyInlineRule, applySpaceRule, recordHistory, sync]
  )

  const insertPastedImages = useCallback(
    async (files: File[]): Promise<void> => {
      const handler = onPasteImagesRef.current
      if (!handler) return
      const selection = window.getSelection()
      const savedRange =
        selection && selection.rangeCount > 0 ? selection.getRangeAt(0).cloneRange() : null
      let paths: string[] = []
      try {
        paths = await handler(files)
      } catch (error) {
        console.error('[workbench] could not save pasted images:', error)
        return
      }
      if (paths.length === 0) return
      const root = rootRef.current
      if (!root) return
      root.focus()
      if (savedRange) {
        const restored = window.getSelection()
        restored?.removeAllRanges()
        restored?.addRange(savedRange)
      }
      recordHistory(true)
      for (const path of paths) {
        const image = document.createElement('img')
        image.setAttribute('src', resolveImageSourceRef.current?.(path) ?? path)
        image.dataset.mdSrc = path
        image.setAttribute('alt', '')
        insertNodeAtCaret(image)
        insertNodeAtCaret(document.createElement('br'))
      }
      sync()
    },
    [recordHistory, sync]
  )

  const handlePaste = useCallback(
    (event: React.ClipboardEvent<HTMLDivElement>): void => {
      const images = clipboardImages(event.clipboardData)
      if (images.length > 0 && onPasteImagesRef.current) {
        event.preventDefault()
        void insertPastedImages(images)
        return
      }
      const text = event.clipboardData.getData('text/plain')
      if (text) {
        event.preventDefault()
        recordHistory(true)
        try {
          document.execCommand('insertText', false, text)
        } catch {
          insertTextAtCaret(text)
        }
        sync()
      }
    },
    [insertPastedImages, recordHistory, sync]
  )

  const handleClick = useCallback((event: React.MouseEvent<HTMLDivElement>): void => {
    const target = event.target
    if (!(target instanceof HTMLElement)) return
    const anchor = target.closest('a')
    if (!anchor) return
    event.preventDefault()
    if (event.ctrlKey || event.metaKey) {
      const href = anchor.getAttribute('href') ?? ''
      if (href) onOpenLinkRef.current?.(href)
    }
  }, [])

  const focusEditor = useCallback((): void => {
    const root = rootRef.current
    if (!root) return
    root.focus()
    const last = root.lastElementChild
    if (last instanceof HTMLElement) placeCaret(last, false)
    else placeCaret(root, true)
  }, [])

  return (
    <div className="visual-editor-pane" onMouseDown={(event) => {
      if (event.target === event.currentTarget) {
        event.preventDefault()
        focusEditor()
      }
    }}>
      <div
        ref={rootRef}
        className="visual-editor markdown-body"
        contentEditable
        suppressContentEditableWarning
        spellCheck={false}
        role="textbox"
        aria-multiline="true"
        aria-label="Markdown 正文"
        dangerouslySetInnerHTML={{ __html: html }}
        onInput={handleInput}
        onKeyDown={handleKeyDown}
        onPaste={handlePaste}
        onClick={handleClick}
        onPointerDown={() => {
          historyBatchRef.current = { last: 0, start: 0 }
        }}
        onFocus={() => {
          historyBatchRef.current = { last: 0, start: 0 }
          const root = rootRef.current
          if (root) caretOffsetRef.current = caretTextOffset(root)
          try {
            document.execCommand('defaultParagraphSeparator', false, 'p')
          } catch {
            // 部分 WebView 不支持这个命令，不影响输入。
          }
        }}
        onBlur={() => {
          historyBatchRef.current = { last: 0, start: 0 }
        }}
        onCompositionStart={() => {
          composingRef.current = true
        }}
        onCompositionEnd={() => {
          composingRef.current = false
          sync()
        }}
        data-empty={empty ? 'true' : 'false'}
      />
      {empty ? (
        <div className="visual-editor__placeholder" aria-hidden="true">
          {placeholder}
        </div>
      ) : null}
    </div>
  )
})
