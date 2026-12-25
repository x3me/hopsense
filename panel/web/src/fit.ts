import { type RefObject, useLayoutEffect } from 'react'
import { ask } from './bridge'

/**
 * Size the window to a sub-view (settings, the support form) without ever
 * making it shorter than it was when the view opened.
 *
 * On a desktop where focus follows the pointer, a window that shrinks out
 * from under the pointer loses focus to whatever is now beneath it, and the
 * panel closes on focus loss: pressing the settings wheel on Omarchy closed
 * the window it had just asked for (2026-09-24). A strip of spare ground at
 * the bottom of a short view is the smaller fault. The view may still grow.
 *
 * A view the window opened at (`floor: false`, the tray's "Download a
 * report") has no earlier height to keep, only the builder's 520 px, and
 * fits its contents: 220 px of them sat on 300 px of empty ground
 * (2026-10-17).
 */
export function useFitHeight(root: RefObject<HTMLElement | null>, { floor = true }: { floor?: boolean } = {}) {
  useLayoutEffect(() => {
    const node = root.current
    if (!node) return
    const least = floor ? window.innerHeight : 0
    const observer = new ResizeObserver(() => {
      void ask('fit_height', { height: Math.max(node.scrollHeight + 4, least) }).catch(() => {})
    })
    observer.observe(node)
    return () => observer.disconnect()
  }, [root, floor])
}
