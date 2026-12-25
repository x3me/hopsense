// The panel rendered from a fixture, for looking at.
//
// Not part of the app: `main.tsx` is what the window loads. This entry
// reads `view.json` beside it — written by `hopsense-panel --print-view` —
// and hands it to the same components, so a headless browser can be told
// to photograph the window on a machine with no screen. `?theme=light`
// forces the light appearance, which is the pass that is otherwise only
// ever seen by someone who happens to be in it.

import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'

import App from './App'
import './panel.css'

const params = new URLSearchParams(window.location.search)
const file = params.get('view') ?? 'view.json'

const theme = params.get('theme')
if (theme === 'light' || theme === 'dark') document.documentElement.dataset.theme = theme

const view = await fetch(file).then((r) => r.json())
// The real window resizes itself to its contents; the preview does the
// same to the document, so a screenshot is the size the window would be
// rather than the size the browser happened to open at.
window.__HOPSENSE_PREVIEW__ = {
  panel_view: (args?: Record<string, unknown>) => view.views?.[String(args?.range ?? '30m')] ?? view,
  fit_height: (args?: Record<string, unknown>) => {
    const h = Number(args?.height ?? 0)
    if (h > 0) document.documentElement.style.setProperty('--panel-h', `${h}px`)
    return null
  },
}

const root = document.getElementById('root')
if (root === null) throw new Error('no root element')
createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
)
