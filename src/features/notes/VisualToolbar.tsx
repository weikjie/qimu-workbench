import { useEffect, useRef, useState, type RefObject } from 'react'
import {
  Bold,
  Code2,
  Heading1,
  Heading2,
  Heading3,
  Italic,
  Link,
  List,
  ListChecks,
  ListOrdered,
  Pilcrow,
  Quote,
  Strikethrough,
  Table2
} from 'lucide-react'
import { cn } from '../../lib/cn'
import type { VisualCommand, VisualEditorApi } from './visual-editor'

interface VisualToolbarProps {
  api: RefObject<VisualEditorApi | null>
}

interface ToolButton {
  label: string
  title: string
  icon: typeof Bold
  action: () => void
}

const TABLE_GRID = 5

export function VisualToolbar({ api }: VisualToolbarProps): React.JSX.Element {
  const [pickerOpen, setPickerOpen] = useState(false)
  const [hover, setHover] = useState<{ rows: number; columns: number } | null>(null)
  const pickerRef = useRef<HTMLDivElement | null>(null)

  useEffect(() => {
    if (!pickerOpen) return
    const close = (event: PointerEvent): void => {
      if (event.target instanceof Node && pickerRef.current?.contains(event.target)) return
      setPickerOpen(false)
      setHover(null)
    }
    document.addEventListener('pointerdown', close)
    return () => document.removeEventListener('pointerdown', close)
  }, [pickerOpen])

  const command = (value: VisualCommand) => () => {
    api.current?.command(value)
  }

  const groups: ToolButton[][] = [
    [
      {
        label: '加粗',
        title: '加粗 (Ctrl+B)',
        icon: Bold,
        action: command('bold')
      },
      {
        label: '斜体',
        title: '斜体 (Ctrl+I)',
        icon: Italic,
        action: command('italic')
      },
      {
        label: '删除线',
        title: '删除线',
        icon: Strikethrough,
        action: command('strike')
      }
    ],
    [
      {
        label: '一级标题',
        title: '一级标题 (Ctrl+1)',
        icon: Heading1,
        action: () => api.current?.setHeading(1)
      },
      {
        label: '二级标题',
        title: '二级标题 (Ctrl+2)',
        icon: Heading2,
        action: () => api.current?.setHeading(2)
      },
      {
        label: '三级标题',
        title: '三级标题 (Ctrl+3)',
        icon: Heading3,
        action: () => api.current?.setHeading(3)
      },
      {
        label: '正文',
        title: '正文 (Ctrl+0)',
        icon: Pilcrow,
        action: () => api.current?.setHeading(0)
      }
    ],
    [
      {
        label: '引用',
        title: '引用',
        icon: Quote,
        action: command('quote')
      },
      {
        label: '无序列表',
        title: '无序列表',
        icon: List,
        action: command('unordered-list')
      },
      {
        label: '有序列表',
        title: '有序列表',
        icon: ListOrdered,
        action: command('ordered-list')
      },
      {
        label: '任务列表',
        title: '任务列表',
        icon: ListChecks,
        action: command('task-list')
      }
    ],
    [
      {
        label: '行内代码',
        title: '行内代码',
        icon: Code2,
        action: command('inline-code')
      },
      {
        label: '链接',
        title: '链接 (Ctrl+K)',
        icon: Link,
        action: command('link')
      }
    ]
  ]

  return (
    <div className="md-toolbar" role="toolbar" aria-label="Markdown 格式工具">
      {groups.map((group, groupIndex) => (
        <div className="md-toolbar__group" key={groupIndex}>
          {group.map((tool) => {
            const Icon = tool.icon
            return (
              <button
                key={tool.label}
                type="button"
                className="md-tool"
                aria-label={tool.label}
                title={tool.title}
                onMouseDown={(event) => event.preventDefault()}
                onClick={tool.action}
              >
                <Icon size={15} strokeWidth={1.9} />
              </button>
            )
          })}
        </div>
      ))}
      <div className="md-toolbar__group">
        <div className="md-table" ref={pickerRef}>
          <button
            type="button"
            className={cn('md-tool', pickerOpen && 'is-active')}
            aria-label="插入表格"
            title="插入表格（先输入 |列1|列2| 再回车也可以）"
            aria-expanded={pickerOpen}
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => setPickerOpen((current) => !current)}
          >
            <Table2 size={15} strokeWidth={1.9} />
          </button>
          {pickerOpen ? (
            <div className="md-table__popover" role="dialog" aria-label="选择表格大小">
              <span className="md-table__caption">
                {hover ? `${hover.rows} 行 × ${hover.columns} 列` : '插入表格'}
              </span>
              <div
                className="md-table__grid"
                onMouseLeave={() => setHover(null)}
                role="group"
                aria-label="表格大小"
              >
                {Array.from({ length: TABLE_GRID * TABLE_GRID }, (_, index) => {
                  const rows = Math.floor(index / TABLE_GRID) + 1
                  const columns = (index % TABLE_GRID) + 1
                  const active =
                    hover !== null && rows <= hover.rows && columns <= hover.columns
                  return (
                    <button
                      key={`${rows}-${columns}`}
                      type="button"
                      className={cn('md-table__cell', active && 'is-active')}
                      aria-label={`${rows} 行 ${columns} 列`}
                      onMouseEnter={() => setHover({ rows, columns })}
                      onMouseDown={(event) => event.preventDefault()}
                      onClick={() => {
                        api.current?.insertTable(rows, columns)
                        setPickerOpen(false)
                        setHover(null)
                      }}
                    />
                  )
                })}
              </div>
            </div>
          ) : null}
        </div>
      </div>
    </div>
  )
}
