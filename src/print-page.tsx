import { invoke } from '@tauri-apps/api/core'
import { useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'
import './styles/tokens.css'
import './styles/themes/light.css'
import './styles/base.css'
import './features/notes/notes.css'

/**
 * 打印页入口。
 *
 * 主进程把前端渲染、净化好的 HTML 暂存在内存里，这里用 `pdf_payload` 取出来，
 * 铺进和预览区同一个 `.markdown-body` 容器（共用 notes.css 的排版），
 * 等所有图片解码完再回调 `pdf_ready`，Rust 侧随后用 WebView2 的 PrintToPdf 落盘。
 *
 * 这个窗口是隐藏的，只负责排版，不加载工作台的状态和 IPC 桥。
 */

const rootElement = document.getElementById('root')
if (!rootElement) throw new Error('Root container was not found')
const container: HTMLElement = rootElement

const session = new URLSearchParams(window.location.search).get('session') ?? ''
const IMAGE_TIMEOUT = 10_000

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms))
}

/** 图片通过 qimu-file 协议加载，要等解码器真的拿到像素，否则 PDF 里是空白。 */
function waitForImage(image: HTMLImageElement): Promise<void> {
  return new Promise((resolve) => {
    let settled = false
    const finish = () => {
      if (settled) return
      settled = true
      window.clearTimeout(timer)
      image.removeEventListener('load', finish)
      image.removeEventListener('error', finish)
      resolve()
    }
    const timer = window.setTimeout(finish, IMAGE_TIMEOUT)
    image.addEventListener('load', finish, { once: true })
    image.addEventListener('error', finish, { once: true })
    if (image.complete) finish()
  })
}

async function waitForAssets(root: HTMLElement): Promise<void> {
  const images = Array.from(root.querySelectorAll('img'))
  await Promise.all(
    images.map(async (image) => {
      await waitForImage(image)
      // 坏图直接跳过，不能因为一张图卡住整次导出。
      await image.decode().catch(() => undefined)
    })
  )
  // 中文字体来自系统，这里只是确保 @font-face（如果有）已经就绪。
  await document.fonts.ready.catch(() => undefined)
}

function PrintPage() {
  const [html, setHtml] = useState<string | null>(null)
  const [missing, setMissing] = useState(false)

  useEffect(() => {
    if (!session) {
      setMissing(true)
      return
    }

    let cancelled = false
    const load = async () => {
      let payload: string | null = null
      try {
        payload = await invoke<string | null>('pdf_payload', { session })
      } catch (error) {
        console.error('[print] pdf_payload failed', error)
      }
      if (cancelled) return
      if (!payload) {
        setMissing(true)
        // 会话已经失效时主进程不再等待，这里只是让命令闭环。
        void invoke('pdf_ready', { session }).catch(() => undefined)
        return
      }
      setHtml(payload)
    }

    void load()
    return () => {
      cancelled = true
    }
  }, [])

  useEffect(() => {
    if (html === null) return

    let cancelled = false
    const finish = async () => {
      await waitForAssets(container)
      if (cancelled) return
      // 再给排版、图片绘制和字体一点时间，PrintToPdf 才不会抓到半成品。
      await delay(50)
      if (cancelled) return
      try {
        await invoke('pdf_ready', { session })
      } catch (error) {
        console.error('[print] pdf_ready failed', error)
      }
    }

    void finish()
    return () => {
      cancelled = true
    }
  }, [html])

  if (missing) {
    return <p className="pdf-empty">导出会话已失效，请重新导出。</p>
  }

  return <main className="markdown-body" dangerouslySetInnerHTML={{ __html: html ?? '' }} />
}

createRoot(container).render(<PrintPage />)
