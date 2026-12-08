export interface OutlineItem {
  /** 1 = `#`，6 = `######`。 */
  level: number
  text: string
  /** 该标题在 Markdown 源文本里的行号（从 0 开始）。 */
  line: number
}

export interface OutlineNode extends OutlineItem {
  /** 收起状态使用的稳定键：层级 + 文字 + 同级同文出现序号。 */
  key: string
  children: OutlineNode[]
}

/**
 * 把扁平的大纲按标题层级组装成树。层级跳跃（例如 h2 后面直接出现 h4）
 * 也会挂到最近的更浅标题下面，不会丢节点。
 */
export function buildOutlineTree(items: readonly OutlineItem[]): OutlineNode[] {
  const roots: OutlineNode[] = []
  const stack: OutlineNode[] = []
  const occurrences = new Map<string, number>()

  for (const item of items) {
    const text = item.text.trim()
    const baseKey = `${item.level}|${text}`
    const occurrence = (occurrences.get(baseKey) ?? 0) + 1
    occurrences.set(baseKey, occurrence)
    const node: OutlineNode = {
      ...item,
      text,
      key: `${baseKey}|${occurrence}`,
      children: []
    }

    while (stack.length > 0 && stack[stack.length - 1]!.level >= node.level) {
      stack.pop()
    }
    const parent = stack[stack.length - 1]
    if (parent) parent.children.push(node)
    else roots.push(node)
    stack.push(node)
  }

  return roots
}

/**
 * 从 Markdown 源文本里抽出标题大纲。
 * 代码块内部的 `#` 注释不算标题，所以要先跳过围栏代码块。
 */
export function parseOutline(markdown: string): OutlineItem[] {
  const items: OutlineItem[] = []
  const lines = markdown.split('\n')
  let inFence = false

  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index] ?? ''
    if (/^\s*(```|~~~)/.test(line)) {
      inFence = !inFence
      continue
    }
    if (inFence) continue

    const match = /^(#{1,6})\s+(.*\S)\s*$/.exec(line)
    if (!match) continue
    items.push({
      level: match[1].length,
      text: match[2].replace(/[*_`~]/g, '').trim(),
      line: index
    })
  }
  return items
}
