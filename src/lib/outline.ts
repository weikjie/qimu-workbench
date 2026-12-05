export interface OutlineItem {
  /** 1 = `#`，6 = `######`。 */
  level: number
  text: string
  /** 该标题在 Markdown 源文本里的行号（从 0 开始）。 */
  line: number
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
