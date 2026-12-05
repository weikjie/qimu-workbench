import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import type { WorkbenchApi } from './shared/api'
import type {
  BrowserInfo,
  ExternalFileFlushInput,
  ExternalFileOpenRequest,
  ExternalFileSaveResult,
  NoteSummary,
  OpenResult,
  SavePastedImageInput,
  SavePastedImageResult,
  WorkspaceData
} from './shared/types'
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
} from './shared/screenshot'

/**
 * Tauri replacement for the Electron preload bridge.
 *
 * The renderer business code only ever touches `window.workbench`
 * (`src/shared/api.ts` -> `WorkbenchApi`), so this module builds exactly that
 * object out of `invoke`/`listen` and installs it before the React roots are
 * created. No feature module needs to know that Electron is gone.
 *
 * Wire format notes:
 * - ArrayBuffers cannot cross the Tauri IPC boundary, so binary payloads are
 *   base64 encoded on the way out and decrypted on the way in.
 * - `WorkbenchApi` declares a few `void` returns that the Electron preload
 *   served synchronously. Tauri has no synchronous IPC, so those calls are
 *   fired without awaiting and their rejections are logged instead of thrown.
 */

/** WebView2 158+ ships the Uint8Array base64 helpers; older engines do not. */
interface Base64Uint8Array extends Uint8Array {
  toBase64?: () => string
}

type Base64Uint8ArrayConstructor = Uint8ArrayConstructor & {
  fromBase64?: (value: string) => Uint8Array
}

/** `String.fromCharCode(...bytes)` throws for large inputs, so encode in blocks. */
const BASE64_CHUNK_SIZE = 0x8000

function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  const buffer = new ArrayBuffer(bytes.byteLength)
  new Uint8Array(buffer).set(bytes)
  return buffer
}

function encodeBase64(buffer: ArrayBuffer): string {
  const bytes = new Uint8Array(buffer)
  const nativeToBase64 = (bytes as Base64Uint8Array).toBase64

  if (typeof nativeToBase64 === 'function') {
    return nativeToBase64.call(bytes)
  }

  let binary = ''
  for (let offset = 0; offset < bytes.length; offset += BASE64_CHUNK_SIZE) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + BASE64_CHUNK_SIZE))
  }
  return btoa(binary)
}

function decodeBase64(value: string): ArrayBuffer {
  const nativeFromBase64 = (Uint8Array as Base64Uint8ArrayConstructor).fromBase64

  if (typeof nativeFromBase64 === 'function') {
    return toArrayBuffer(nativeFromBase64.call(Uint8Array, value))
  }

  const binary = atob(value.replace(/\s+/g, ''))
  const bytes = new Uint8Array(binary.length)
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index)
  }
  return toArrayBuffer(bytes)
}

/** Fire-and-forget command: `WorkbenchApi` declares a `void` return. */
function send(command: string, args?: Record<string, unknown>): void {
  void invoke(command, args).catch((error: unknown) => {
    console.error(`[bridge] ${command} failed:`, error)
  })
}

/** The pin context crosses the IPC boundary as a base64 PNG payload. */
interface RawPinContext {
  id: string
  width: number
  height: number
  scale: number
  png: string
}

function toPinContext(raw: RawPinContext | null): ScreenshotPinContext | null {
  if (!raw) return null
  return {
    id: raw.id,
    width: raw.width,
    height: raw.height,
    scale: raw.scale,
    png: decodeBase64(raw.png)
  }
}

/** Subscribes to the "Markdown file queued" event and returns an unsubscriber. */
function subscribeToOpenFiles(callback: () => void): () => void {
  let disposed = false
  let unlisten: UnlistenFn | null = null

  void listen('files-available', () => {
    try {
      callback()
    } catch (error) {
      console.error('[bridge] files-available handler failed:', error)
    }
  })
    .then((stop) => {
      if (disposed) {
        stop()
        return
      }
      unlisten = stop
    })
    .catch((error: unknown) => {
      console.error('[bridge] could not subscribe to files-available:', error)
    })

  return () => {
    disposed = true
    if (unlisten) {
      unlisten()
      unlisten = null
    }
  }
}

export const workbench: WorkbenchApi = {
  storage: {
    load: (): Promise<WorkspaceData> => invoke('workspace_load'),
    save: (data: WorkspaceData): Promise<void> => invoke('workspace_save', { data }),
    flush: (data: WorkspaceData): void => {
      send('workspace_save', { data })
    }
  },
  browsers: {
    list: (): Promise<BrowserInfo[]> => invoke('browsers_list')
  },
  notes: {
    openFolder: (): Promise<OpenResult> => invoke('notes_open_folder'),
    create: (title: string): Promise<NoteSummary> => invoke('note_create', { title }),
    load: (id: string): Promise<string> => invoke('note_load', { noteId: id }),
    save: (id: string, content: string): Promise<NoteSummary> =>
      invoke('note_save', { noteId: id, content }),
    remove: (id: string): Promise<void> => invoke('note_remove', { noteId: id })
  },
  open: {
    link: (url: string, browserId: string | null): Promise<OpenResult> =>
      invoke('open_link', { url, browserId }),
    external: (url: string): Promise<OpenResult> => invoke('open_external', { url })
  },
  images: {
    save: (input: SavePastedImageInput): Promise<SavePastedImageResult> =>
      invoke('images_save', {
        target: input.target,
        id: input.id,
        data: encodeBase64(input.data)
      })
  },
  clipboard: {
    writeText: (text: string): Promise<OpenResult> => invoke('clipboard_copy_text', { text })
  },
  files: {
    takeOpenRequests: (): Promise<ExternalFileOpenRequest[]> =>
      invoke('files_take_open_requests'),
    save: (id: string, content: string): Promise<ExternalFileSaveResult> =>
      invoke('files_save', { id, content }),
    close: (id: string): void => {
      send('files_close', { id })
    },
    flush: (inputs: ExternalFileFlushInput[]): void => {
      send('files_flush', { inputs })
    },
    onOpenAvailable: (callback: () => void): (() => void) => subscribeToOpenFiles(callback)
  },
  screenshot: {
    start: (): Promise<OpenResult> => invoke('screenshot_start'),
    getShortcut: (): Promise<string | null> => invoke('screenshot_shortcut'),
    getOverlayContext: (
      sessionId: string,
      displayId: number
    ): Promise<ScreenshotOverlayContext | null> =>
      invoke('screenshot_overlay_context', { sessionId, displayId }),
    lockDisplay: (sessionId: string, displayId: number): void => {
      send('screenshot_lock_display', { sessionId, displayId })
    },
    overlayReady: (sessionId: string, displayId: number): void => {
      send('screenshot_overlay_ready', { sessionId, displayId })
    },
    finish: (input: ScreenshotFinishInput): Promise<ScreenshotActionResult> =>
      invoke('screenshot_finish', {
        input: { ...input, png: encodeBase64(input.png) }
      }),
    cancel: (sessionId: string): void => {
      send('screenshot_cancel', { sessionId })
    },
    copyText: (text: string): Promise<OpenResult> => invoke('screenshot_copy_text', { text }),
    getPinContext: async (id: string): Promise<ScreenshotPinContext | null> =>
      toPinContext(await invoke<RawPinContext | null>('screenshot_pin_context', { id })),
    pinAction: (input: ScreenshotPinActionInput): Promise<ScreenshotPinActionResult> =>
      invoke('screenshot_pin_action', { input }),
    pinMove: (input: ScreenshotPinMoveInput): void => {
      send('screenshot_pin_move', { input })
    },
    pinZoom: (input: ScreenshotPinZoomInput): Promise<ScreenshotPinZoomResult> =>
      invoke('screenshot_pin_zoom', { input })
  }
}

window.workbench = workbench
