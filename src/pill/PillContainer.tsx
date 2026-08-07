import { useEffect, useRef, useState } from 'react'
import type { PointerEvent as ReactPointerEvent } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { Pill, type PillState } from './Pill'

/** How far the pointer must travel before a press counts as a drag rather than a click. */
const DRAG_THRESHOLD = 4

/**
 * Thin adapter between the Rust session machine and the pill. Deliberately holds no recording
 * state of its own — the core is the single owner, so the UI cannot drift out of sync with it
 * or start a second recording behind its back.
 */
export function PillContainer() {
  const [state, setState] = useState<PillState>({ kind: 'idle' })
  // The circle is both the record button and the handle you grab to move the window, so a
  // press only counts as a click if the pointer stayed put.
  const press = useRef<{ x: number; y: number; dragged: boolean } | null>(null)

  useEffect(() => {
    const unlisten = listen<PillState>('pill-state', (event) => setState(event.payload))
    // Surfaced in the app log rather than a console nobody sees. This is how the capability
    // misconfiguration that silently blocked every backend event was finally caught.
    unlisten.catch((e) => invoke('ui_log', { message: `pill listen failed: ${e}` }))
    return () => {
      unlisten.then((off) => off())
    }
  }, [])

  function onPointerDown(e: ReactPointerEvent) {
    press.current = { x: e.screenX, y: e.screenY, dragged: false }
  }

  function onPointerMove(e: ReactPointerEvent) {
    const p = press.current
    if (!p || p.dragged) return
    if (Math.hypot(e.screenX - p.x, e.screenY - p.y) < DRAG_THRESHOLD) return
    p.dragged = true
    // Windows takes over the move loop from here, so no click follows.
    getCurrentWindow()
      .startDragging()
      .catch((err) => invoke('ui_log', { message: `startDragging failed: ${err}` }))
    // Tell the core to stop repositioning it — the user has placed it deliberately.
    invoke('pin_pill').catch(() => {})
  }

  function onClick() {
    const dragged = press.current?.dragged ?? false
    press.current = null
    if (!dragged) invoke('toggle_record')
  }

  return (
    <Pill
      state={state}
      onToggleRecord={onClick}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
    />
  )
}
