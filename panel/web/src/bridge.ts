// The one door between the page and the Rust side.
//
// Two reasons it is a function of its own rather than `invoke` called from
// wherever it is needed. The first is the rule the panel exists under: this
// is the *only* way the page gets data, so a `fetch` appearing anywhere in
// this directory is visible in a diff. The second is that a window is not
// something a unit test can look at, and this is the seam a preview page
// uses to render a fixture in a headless browser — with the fixture
// produced by `hopsense-panel --print-view`, so the picture that is looked
// at is the JSON the Rust half actually emits and not a hand-written mock.

import { invoke } from '@tauri-apps/api/core'

declare global {
  interface Window {
    __HOPSENSE_PREVIEW__?: Record<string, unknown>
  }
}

export async function ask<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  const preview = window.__HOPSENSE_PREVIEW__
  if (preview !== undefined) {
    const stub = preview[command]
    if (typeof stub === 'function') return stub(args) as T
    if (stub !== undefined) return stub as T
    throw new Error(`no preview value for ${command}`)
  }
  return invoke<T>(command, args)
}
