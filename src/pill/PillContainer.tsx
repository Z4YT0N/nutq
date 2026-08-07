import { useEffect, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { Pill, type PillState } from './Pill'

/**
 * Thin adapter between the Rust session machine and the pill. Deliberately holds no recording
 * state of its own — the core is the single owner, so the UI cannot drift out of sync with it
 * or start a second recording behind its back.
 */
export function PillContainer() {
  const [state, setState] = useState<PillState>({ kind: 'idle' })

  useEffect(() => {
    const unlisten = listen<PillState>('pill-state', (event) => setState(event.payload))
    // Surfaced in the app log rather than a console nobody sees. This is how the capability
    // misconfiguration that silently blocked every backend event was finally caught.
    unlisten.catch((e) => invoke('ui_log', { message: `pill listen failed: ${e}` }))
    return () => {
      unlisten.then((off) => off())
    }
  }, [])

  return (
    <Pill
      state={state}
      onToggleRecord={() => invoke('toggle_record')}
      onOpenSettings={() => invoke('open_window', { label: 'settings' })}
      onOpenHelp={() => invoke('open_window', { label: 'help' })}
      onCopy={(text) => invoke('copy_transcript', { text })}
      onPaste={(text) => invoke('paste_transcript', { text })}
    />
  )
}
