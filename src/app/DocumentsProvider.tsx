import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode
} from 'react'
import type { DocumentInfo, SaveState } from '@shared/types'
import { desktop } from '../services/desktop'

const LAST_DOCUMENT_KEY = 'qimu.documents.lastPath'
const AUTOSAVE_DELAY = 420

function readLastPath(): string | null {
  try {
    return window.localStorage.getItem(LAST_DOCUMENT_KEY)
  } catch {
    return null
  }
}

function rememberLastPath(path: string | null): void {
  try {
    if (path) window.localStorage.setItem(LAST_DOCUMENT_KEY, path)
    else window.localStorage.removeItem(LAST_DOCUMENT_KEY)
  } catch {
    // localStorage 被禁用时不影响编辑。
  }
}

interface DocumentsContextValue {
  /** 笔记库文件 + 本次会话打开过的外部文件。 */
  documents: DocumentInfo[]
  activePath: string | null
  activeDocument: DocumentInfo | null
  /** 当前文档的正文；只有这一篇在内存里。 */
  content: string
  loading: boolean
  saveState: SaveState
  /** 系统请求打开文件时递增，用于把界面切到笔记页。 */
  focusTick: number
  refresh: () => Promise<void>
  open: (path: string) => Promise<void>
  create: () => Promise<void>
  rename: (name: string) => Promise<void>
  /** 只从列表移除，不删磁盘文件。 */
  hide: (path: string) => Promise<void>
  reveal: (path: string) => Promise<void>
  updateContent: (next: string) => void
  saveNow: () => Promise<void>
  openLibraryFolder: () => Promise<void>
}

const DocumentsContext = createContext<DocumentsContextValue | null>(null)

export function DocumentsProvider({ children }: { children: ReactNode }): React.JSX.Element {
  const [documents, setDocuments] = useState<DocumentInfo[]>([])
  const [activePath, setActivePath] = useState<string | null>(null)
  const [content, setContent] = useState('')
  const [loading, setLoading] = useState(true)
  const [saveState, setSaveState] = useState<SaveState>('loading')
  const [focusTick, setFocusTick] = useState(0)

  const activePathRef = useRef<string | null>(null)
  const contentRef = useRef('')
  const saveTimer = useRef<number | null>(null)
  const saveSequence = useRef(0)

  activePathRef.current = activePath
  contentRef.current = content

  const clearSaveTimer = useCallback((): void => {
    if (saveTimer.current) {
      window.clearTimeout(saveTimer.current)
      saveTimer.current = null
    }
  }, [])

  const refresh = useCallback(async (): Promise<void> => {
    try {
      const list = await desktop.listDocuments()
      setDocuments(list)
    } catch (error) {
      console.error('Unable to list documents:', error)
    }
  }, [])

  const persist = useCallback(
    async (path: string, next: string): Promise<void> => {
      const sequence = ++saveSequence.current
      setSaveState('saving')
      try {
        const info = await desktop.saveDocument(path, next)
        if (sequence === saveSequence.current) setSaveState('saved')
        setDocuments((current) =>
          current.map((item) => (item.path === info.path ? info : item))
        )
      } catch (error) {
        console.error('Unable to save document:', error)
        if (sequence === saveSequence.current) setSaveState('error')
      }
    },
    []
  )

  const open = useCallback(async (path: string): Promise<void> => {
    clearSaveTimer()
    setLoading(true)
    try {
      const opened = await desktop.openDocument(path)
      setActivePath(opened.info.path)
      setContent(opened.content)
      rememberLastPath(opened.info.path)
      setSaveState('saved')
      setDocuments((current) => {
        const rest = current.filter((item) => item.path !== opened.info.path)
        return [opened.info, ...rest]
      })
    } catch (error) {
      console.error('Unable to open document:', error)
      setContent('')
      setSaveState('error')
    } finally {
      setLoading(false)
    }
  }, [clearSaveTimer])

  // 首次挂载：拉列表 → 恢复上次打开的文件 → 没有就打开第一篇。
  useEffect(() => {
    let cancelled = false
    void (async () => {
      const list = await desktop.listDocuments().catch(() => [] as DocumentInfo[])
      if (cancelled) return
      setDocuments(list)
      const remembered = readLastPath()
      const target =
        (remembered && list.find((item) => item.path === remembered)?.path) ?? list[0]?.path
      if (target) {
        await open(target)
      } else {
        setLoading(false)
        setSaveState('saved')
      }
    })()
    return () => {
      cancelled = true
    }
  }, [open])

  // 系统（双击 / 命令行）请求打开文件。
  useEffect(() => {
    const drain = async (): Promise<void> => {
      try {
        const pending = await desktop.takePendingDocuments()
        if (pending.length === 0) return
        await open(pending[0])
        await refresh()
        setFocusTick((tick) => tick + 1)
      } catch (error) {
        console.error('Unable to read pending documents:', error)
      }
    }
    void drain()
    const unsubscribe = desktop.onDocumentsAvailable(() => {
      void drain()
    })
    return unsubscribe
  }, [open, refresh])

  // 关窗兜底：尽量把最后一次修改发出去。
  useEffect(() => {
    const flush = (): void => {
      const path = activePathRef.current
      if (!path || saveTimer.current === null) return
      void desktop.saveDocument(path, contentRef.current).catch(() => undefined)
    }
    window.addEventListener('beforeunload', flush)
    window.addEventListener('pagehide', flush)
    return () => {
      window.removeEventListener('beforeunload', flush)
      window.removeEventListener('pagehide', flush)
    }
  }, [])

  const updateContent = useCallback(
    (next: string): void => {
      const path = activePathRef.current
      if (!path) return
      setContent(next)
      setSaveState('saving')
      clearSaveTimer()
      saveTimer.current = window.setTimeout(() => {
        saveTimer.current = null
        void persist(path, next)
      }, AUTOSAVE_DELAY)
    },
    [clearSaveTimer, persist]
  )

  const saveNow = useCallback(async (): Promise<void> => {
    const path = activePathRef.current
    if (!path) return
    clearSaveTimer()
    await persist(path, contentRef.current)
  }, [clearSaveTimer, persist])

  const create = useCallback(async (): Promise<void> => {
    try {
      const info = await desktop.createDocument('无标题笔记')
      await refresh()
      await open(info.path)
    } catch (error) {
      console.error('Unable to create document:', error)
    }
  }, [open, refresh])

  const rename = useCallback(
    async (name: string): Promise<void> => {
      const path = activePathRef.current
      if (!path) return
      try {
        const info = await desktop.renameDocument(path, name)
        setActivePath(info.path)
        rememberLastPath(info.path)
        await refresh()
      } catch (error) {
        console.error('Unable to rename document:', error)
      }
    },
    [refresh]
  )

  const hide = useCallback(
    async (path: string): Promise<void> => {
      try {
        await desktop.hideDocument(path)
        const remaining = await desktop.listDocuments()
        setDocuments(remaining)
        if (activePathRef.current === path) {
          const next = remaining[0]
          if (next) {
            await open(next.path)
          } else {
            clearSaveTimer()
            setActivePath(null)
            setContent('')
            rememberLastPath(null)
          }
        }
      } catch (error) {
        console.error('Unable to hide document:', error)
      }
    },
    [clearSaveTimer, open]
  )

  const reveal = useCallback(async (path: string): Promise<void> => {
    await desktop.revealDocument(path)
  }, [])

  const openLibraryFolder = useCallback(async (): Promise<void> => {
    await desktop.openLibrary()
  }, [])

  const activeDocument = useMemo(
    () => documents.find((item) => item.path === activePath) ?? null,
    [documents, activePath]
  )

  const value = useMemo<DocumentsContextValue>(
    () => ({
      documents,
      activePath,
      activeDocument,
      content,
      loading,
      saveState,
      focusTick,
      refresh,
      open,
      create,
      rename,
      hide,
      reveal,
      updateContent,
      saveNow,
      openLibraryFolder
    }),
    [
      documents,
      activePath,
      activeDocument,
      content,
      loading,
      saveState,
      focusTick,
      refresh,
      open,
      create,
      rename,
      hide,
      reveal,
      updateContent,
      saveNow,
      openLibraryFolder
    ]
  )

  return <DocumentsContext.Provider value={value}>{children}</DocumentsContext.Provider>
}

export function useDocuments(): DocumentsContextValue {
  const context = useContext(DocumentsContext)
  if (!context) throw new Error('useDocuments must be used within a DocumentsProvider')
  return context
}
