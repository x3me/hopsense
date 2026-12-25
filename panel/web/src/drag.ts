// Moving the panel by its header.
//
// The window has no title bar, so the header (the score, the lag and the
// headline under them) is what a person grabs. A press there asks the Rust
// side to hand the move to the platform (`start_drag` in main.rs), which
// also tells the dismiss gate and the sizing that the person is moving
// the window: a focus-out during the drag is not them leaving, and the next
// resize keeps the window where they put it.
//
// Why not Tauri's `data-tauri-drag-region`: that script starts the drag
// without telling our side, needs a window permission the panel does not
// otherwise grant, and maximises the window on a double click.

/// The attribute that marks an element as something the window is dragged
/// by. Everything inside it counts, except the controls below.
export const DRAG_REGION_ATTR = 'data-drag-region'

/// What a press must never turn into a drag: anything a person clicks to
/// do something, wherever it sits.
const CONTROLS =
  'button, a, input, select, textarea, label, summary, [role="button"], [role="link"], [role="tab"], [contenteditable]:not([contenteditable="false"]), [tabindex]:not([tabindex="-1"])'

/// Whether this press starts a drag: the main button, a single press (a
/// double click is two presses and moves nothing twice), on or inside a
/// drag region, and not on or inside a control.
export function startsDrag(e: Pick<MouseEvent, 'button' | 'detail' | 'target'>): boolean {
  if (e.button !== 0 || e.detail > 1) return false
  const el = e.target instanceof Element ? e.target : null
  if (el === null) return false
  if (el.closest(CONTROLS) !== null) return false
  return el.closest(`[${DRAG_REGION_ATTR}]`) !== null
}
