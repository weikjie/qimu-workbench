import { marked } from 'marked'
import { createImageMarkdown } from '@shared/assets'
import { renderMarkdown, type RenderMarkdownOptions } from '../../lib/markdown'

/** 「默认」模式里可被工具栏/快捷键调用的排版命令。 */
export type VisualCommand =
  | 'bold'
  | 'italic'
  | 'strike'
  | 'inline-code'
  | 'link'
  | 'quote'
  | 'unordered-list'
  | 'ordered-list'
  | 'task-list'

export interface VisualEditorApi {
  focus: () => void
  jumpToLine: (line: number) => void
  command: (command: VisualCommand) => void
  setHeading: (level: number) => void
  insertTable: (rows: number, columns: number) => void
}

const BLOCK_TAGS = new Set([
  'P',
  'DIV',
  'H1',
  'H2',
  'H3',
  'H4',
  'H5',
  'H6',
  'UL',
  'OL',
  'BLOCKQUOTE',
  'PRE',
  'HR',
  'TABLE'
])

export function countNewlines(value: string): number {
  let count = 0
  for (const character of value) {
    if (character === '\n') count += 1
  }
  return count
}

function isBlockElement(node: Node): node is HTMLElement {
  return node.nodeType === Node.ELEMENT_NODE && BLOCK_TAGS.has((node as HTMLElement).tagName)
}

/**
 * 把 Markdown 渲染成可视化编辑器的初始 HTML，并给每个顶层块标上源文本行号。
 * 行号只用于「大纲 → 滚动定位」，块被重新创建后丢失也无妨。
 */
export function createEditorHtml(
  markdown: string,
  options: RenderMarkdownOptions = {}
): string {
  const html = renderMarkdown(markdown, options)
  if (!html) return '<p><br></p>'

  const container = document.createElement('div')
  container.innerHTML = html

  const tokens = marked.lexer(markdown)
  let childIndex = 0
  let line = 0
  for (const token of tokens) {
    if (token.type !== 'space') {
      const child = container.children[childIndex]
      if (child instanceof HTMLElement) {
        child.dataset.mdLine = String(line)
        childIndex += 1
      }
    }
    line += countNewlines(token.raw)
  }

  // marked 输出的任务复选框是 disabled 的；默认模式里让它们可以点。
  for (const input of Array.from(container.querySelectorAll('input[type="checkbox"]'))) {
    input.removeAttribute('disabled')
    input.setAttribute('contenteditable', 'false')
  }

  // 文末是表格/代码块时补一个空段落，否则光标没有地方落，用户无法继续往下写。
  const lastBlock = container.lastElementChild
  if (lastBlock && (lastBlock.tagName === 'TABLE' || lastBlock.tagName === 'PRE')) {
    const tail = document.createElement('p')
    tail.appendChild(document.createElement('br'))
    container.appendChild(tail)
  }

  return container.innerHTML
}

/** 只转义会被误认成块语法的行首字符。 */
function escapeLineStart(text: string): string {
  return text
    .split('\n')
    .map((line) => {
      if (!/^\s*(#{1,6}\s|>\s|[-*+]\s|\d+\.\s)/.test(line)) return line
      return line.replace(/^(\s*)(#{1,6}|>|[-*+]|\d+\.)/, (_, space: string, marker: string) => {
        return `${space}\\${marker}`
      })
    })
    .join('\n')
}

function inlineSerialize(node: Node): string {
  if (node.nodeType === Node.TEXT_NODE) return (node.nodeValue ?? '').replace(/\u200b/g, '')
  if (!(node instanceof HTMLElement)) return ''

  const inner = (): string => Array.from(node.childNodes).map(inlineSerialize).join('')

  switch (node.tagName) {
    case 'BR':
      return '\n'
    case 'STRONG':
    case 'B': {
      const content = inner()
      return content.trim() ? `**${content}**` : content
    }
    case 'EM':
    case 'I': {
      const content = inner()
      return content.trim() ? `*${content}*` : content
    }
    case 'DEL':
    case 'S':
    case 'STRIKE': {
      const content = inner()
      return content.trim() ? `~~${content}~~` : content
    }
    case 'CODE': {
      if (node.parentElement?.tagName === 'PRE') return node.textContent ?? ''
      const text = node.textContent ?? ''
      if (!text) return ''
      const fence = text.includes('`') ? '``' : '`'
      return `${fence}${text}${fence}`
    }
    case 'A': {
      const content = inner()
      const href = node.getAttribute('href') ?? ''
      if (!content.trim()) return content
      return href ? `[${content}](${href})` : content
    }
    case 'IMG': {
      const alt = node.getAttribute('alt') ?? ''
      const relative = node.dataset.mdSrc
      const source = relative ?? node.getAttribute('src') ?? ''
      if (!source) return ''
      // 本地相对路径可能含空格/括号，沿用源码模式的 <...> 包裹规则。
      return relative ? createImageMarkdown(relative, alt) : `![${alt}](${source})`
    }
    case 'INPUT':
      return ''
    default:
      return inner()
  }
}

function inlineChildren(element: HTMLElement): string {
  return Array.from(element.childNodes).map(inlineSerialize).join('')
}

function serializeBlockChildren(element: HTMLElement): string {
  return serializeEditorMarkdown(element)
}

function collectListItemText(item: HTMLElement): string {
  const pieces: string[] = []
  const walk = (node: Node): void => {
    if (node.nodeType === Node.TEXT_NODE) {
      pieces.push((node.nodeValue ?? '').replace(/\u200b/g, ''))
      return
    }
    if (!(node instanceof HTMLElement)) return
    if (node.tagName === 'INPUT' || node.tagName === 'UL' || node.tagName === 'OL') return
    if (node.tagName === 'P' || node.tagName === 'DIV') {
      pieces.push(inlineSerialize(node), ' ')
      return
    }
    pieces.push(inlineSerialize(node))
  }
  for (const child of Array.from(item.childNodes)) walk(child)
  return pieces
    .join('')
    .replace(/\u00a0/g, ' ')
    .replace(/\s*\n\s*/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
}

function serializeList(list: HTMLElement, depth: number): string {
  const ordered = list.tagName === 'OL'
  const start = ordered ? Number.parseInt(list.getAttribute('start') ?? '1', 10) || 1 : 1
  const indent = '  '.repeat(depth)
  const lines: string[] = []
  let number = start

  for (const child of Array.from(list.children)) {
    if (!(child instanceof HTMLElement) || child.tagName !== 'LI') continue
    const checkbox = child.querySelector<HTMLInputElement>('input[type="checkbox"]')
    const marker = ordered ? `${number}.` : '-'
    const task = checkbox ? (checkbox.checked ? '[x] ' : '[ ] ') : ''
    lines.push(`${indent}${marker} ${task}${collectListItemText(child)}`.trimEnd())

    for (const nested of Array.from(child.children)) {
      if (nested instanceof HTMLElement && (nested.tagName === 'UL' || nested.tagName === 'OL')) {
        lines.push(serializeList(nested, depth + 1))
      }
    }
    number += 1
  }

  return lines.join('\n')
}

function serializeCodeBlock(pre: HTMLElement): string {
  const code = pre.querySelector('code')
  const container = code ?? pre
  const language = code?.className.match(/language-([^\s]+)/)?.[1] ?? ''
  const text = (container.textContent ?? '').replace(/\r\n/g, '\n').replace(/\n+$/, '')
  return `\`\`\`${language}\n${text}\n\`\`\``
}

function tableCellText(cell: HTMLTableCellElement): string {
  const text = Array.from(cell.childNodes).map(inlineSerialize).join('')
  return text
    .replace(/\u00a0/g, ' ')
    .replace(/\s*\n\s*/g, ' ')
    .replace(/\s+/g, ' ')
    .replace(/\|/g, '\\|')
    .trim()
}

function serializeTable(table: HTMLElement): string {
  if (!(table instanceof HTMLTableElement)) return ''
  const rows = Array.from(table.rows)
  if (rows.length === 0) return ''
  const toCells = (row: HTMLTableRowElement): string[] =>
    Array.from(row.cells).map((cell) => tableCellText(cell))
  const header = toCells(rows[0]!)
  const body = rows.slice(1).map((row) => toCells(row))
  const width = Math.max(header.length, ...body.map((cells) => cells.length), 1)
  const fill = (cells: string[]): string[] =>
    Array.from({ length: width }, (_, index) => cells[index] ?? '')
  const lines = [
    `| ${fill(header).join(' | ')} |`,
    `| ${Array.from({ length: width }, () => '---').join(' | ')} |`,
    ...body.map((cells) => `| ${fill(cells).join(' | ')} |`)
  ]
  return lines.join('\n')
}

function serializeBlock(element: HTMLElement): string {
  switch (element.tagName) {
    case 'H1':
    case 'H2':
    case 'H3':
    case 'H4':
    case 'H5':
    case 'H6': {
      const level = Number(element.tagName.charAt(1))
      const text = inlineChildren(element).trim()
      return text ? `${'#'.repeat(level)} ${text}` : ''
    }
    case 'P':
    case 'DIV': {
      if (Array.from(element.children).some((child) => isBlockElement(child))) {
        return serializeBlockChildren(element)
      }
      const text = inlineChildren(element)
      return text.trim() ? escapeLineStart(text) : ''
    }
    case 'BLOCKQUOTE': {
      const inner = serializeBlockChildren(element)
      if (!inner.trim()) return ''
      return inner
        .split('\n')
        .map((line) => (line ? `> ${line}` : '>'))
        .join('\n')
    }
    case 'UL':
    case 'OL':
      return serializeList(element, 0)
    case 'PRE':
      return serializeCodeBlock(element)
    case 'HR':
      return '---'
    case 'TABLE':
      return serializeTable(element)
    default: {
      if (Array.from(element.children).some((child) => isBlockElement(child))) {
        return serializeBlockChildren(element)
      }
      const text = inlineChildren(element)
      return text.trim() ? escapeLineStart(text) : ''
    }
  }
}

/** 把编辑区 DOM 序列化回 Markdown。 */
export function serializeEditorMarkdown(root: HTMLElement): string {
  const blocks: string[] = []
  let buffer: Node[] = []

  const flush = (): void => {
    if (buffer.length === 0) return
    const text = buffer
      .map(inlineSerialize)
      .join('')
      .replace(/\u00a0/g, ' ')
    buffer = []
    const trimmed = text.trim()
    if (trimmed) blocks.push(escapeLineStart(trimmed))
  }

  for (const child of Array.from(root.childNodes)) {
    if (isBlockElement(child)) {
      flush()
      const value = serializeBlock(child)
      if (value.trim()) blocks.push(value)
    } else {
      buffer.push(child)
    }
  }
  flush()

  return blocks.join('\n\n')
}

/** 在 root 内向上查找匹配选择器的元素（不会越出 root）。 */
export function closestWithin(
  node: Node | null,
  selector: string,
  root: HTMLElement
): HTMLElement | null {
  if (!node) return null
  let element: Element | null = node instanceof Element ? node : node.parentElement
  while (element && element !== root) {
    if (element.matches(selector)) return element as HTMLElement
    element = element.parentElement
  }
  return null
}

/** 光标所在的最外层编辑块（root 的直接子元素）。 */
export function directBlock(node: Node | null, root: HTMLElement): HTMLElement | null {
  let current: Node | null = node
  while (current) {
    if (current.parentNode === root && current instanceof HTMLElement) return current
    current = current.parentNode
  }
  return null
}

export function isCaretAtEnd(container: HTMLElement): boolean {
  const selection = window.getSelection()
  if (!selection || selection.rangeCount === 0 || !selection.isCollapsed) return false
  const range = selection.getRangeAt(0)
  if (!container.contains(range.endContainer)) return false
  const tail = range.cloneRange()
  tail.selectNodeContents(container)
  tail.setStart(range.endContainer, range.endOffset)
  return tail.toString().replace(/\u200b/g, '').length === 0
}

export function placeCaret(container: HTMLElement, atStart: boolean): void {
  // Range.extractContents 有时会留下一个空文本节点；只检查 firstChild 会漏掉它，
  // 导致空块没有 <br>、浏览器无法把插入点放进去（随后输入会落回上一个块）。
  if (!container.firstChild) {
    container.appendChild(document.createElement('br'))
  } else if (
    !container.textContent &&
    !container.querySelector('br, img, table, pre, hr, video, audio')
  ) {
    container.textContent = ''
    container.appendChild(document.createElement('br'))
  }
  const selection = window.getSelection()
  if (!selection) return
  const range = document.createRange()
  if (atStart) range.setStart(container, 0)
  else range.selectNodeContents(container)
  range.collapse(atStart)
  selection.removeAllRanges()
  selection.addRange(range)
}

export function placeCaretInText(node: Node, offset: number): void {
  const selection = window.getSelection()
  if (!selection) return
  const range = document.createRange()
  range.setStart(node, offset)
  range.collapse(true)
  selection.removeAllRanges()
  selection.addRange(range)
}

export function selectElementContents(element: HTMLElement): void {
  const selection = window.getSelection()
  if (!selection) return
  const range = document.createRange()
  range.selectNodeContents(element)
  selection.removeAllRanges()
  selection.addRange(range)
}

export function insertNodeAtCaret(node: Node): void {
  const selection = window.getSelection()
  if (!selection || selection.rangeCount === 0) return
  const range = selection.getRangeAt(0)
  range.deleteContents()
  range.insertNode(node)
  range.setStartAfter(node)
  range.collapse(true)
  selection.removeAllRanges()
  selection.addRange(range)
}

export function insertTextAtCaret(text: string): void {
  if (!text) return
  insertNodeAtCaret(document.createTextNode(text))
}

/** 光标在编辑区纯文本中的字符偏移（忽略用于撑开插入点的零宽空格）。 */
export function caretTextOffset(root: HTMLElement): number {
  const selection = window.getSelection()
  if (!selection || selection.rangeCount === 0) return 0
  const range = selection.getRangeAt(0)
  if (!root.contains(range.startContainer)) return 0
  const prefix = document.createRange()
  prefix.selectNodeContents(root)
  prefix.setEnd(range.startContainer, range.startOffset)
  return prefix.toString().replace(/\u200b/g, '').length
}

/** 把光标放回纯文本字符偏移处（撤销/重做后恢复位置用）。 */
export function placeCaretAtTextOffset(root: HTMLElement, offset: number): void {
  root.focus()
  const selection = window.getSelection()
  if (!selection) return
  let remaining = Math.max(0, offset)
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT)
  while (walker.nextNode()) {
    const node = walker.currentNode as Text
    const value = node.nodeValue ?? ''
    let visible = 0
    for (const character of value) {
      if (character !== '\u200b') visible += 1
    }
    if (remaining > visible) {
      remaining -= visible
      continue
    }
    let raw = 0
    let counted = 0
    while (raw < value.length && counted < remaining) {
      if (value[raw] !== '\u200b') counted += 1
      raw += 1
    }
    const range = document.createRange()
    range.setStart(node, raw)
    range.collapse(true)
    selection.removeAllRanges()
    selection.addRange(range)
    return
  }
  const last = root.lastElementChild
  if (last instanceof HTMLElement) placeCaret(last, false)
  else placeCaret(root, false)
}
