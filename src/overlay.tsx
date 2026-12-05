import './bridge'
import { createRoot } from 'react-dom/client'
import './styles/tokens.css'
import './styles/themes/light.css'
import './styles/base.css'
import './styles/tones.css'
import './styles/animations.css'
import './features/screenshot/screenshot.css'
import { ScreenshotOverlay } from './features/screenshot/ScreenshotOverlay'
import { PinWindow } from './features/screenshot/PinWindow'

/**
 * Entry for the capture overlay and the pinned-image windows. They get their
 * own HTML shells and their own (much smaller) bundle: a screenshot press must
 * never wait for the workbench views, Markdown parsing or the app stylesheet.
 */

const container = document.getElementById('root')
if (!container) throw new Error('Root container was not found')

const params = new URLSearchParams(window.location.search)
const mode = params.get('mode')
const root = createRoot(container)

if (mode === 'pin') {
  root.render(<PinWindow pinId={params.get('pin') ?? ''} />)
} else {
  root.render(
    <ScreenshotOverlay
      sessionId={params.get('session') ?? ''}
      displayId={Number(params.get('display'))}
    />
  )
}
