import type { CSSProperties, PointerEvent as ReactPointerEvent } from 'react'
import s from './pill.module.css'
import { CheckIcon, ClipboardIcon, MicIcon, StopIcon, WarnIcon } from './icons'

/**
 * Mirrors `session::State` in the Rust core. The UI never decides what happens next — it emits
 * intents and renders whatever state the core reports back.
 */
export type PillState =
  | { kind: 'idle' }
  | { kind: 'recording'; levels: number[] }
  | { kind: 'transcribing' }
  | { kind: 'inserted' }
  | { kind: 'error'; message: string }
  /** Target window was lost, so the transcript went to the clipboard instead of being typed. */
  | { kind: 'copied' }

interface PillProps {
  state: PillState
  onToggleRecord: () => void
  /** The circle doubles as the window's drag handle; the container decides click vs drag. */
  onPointerDown: (e: ReactPointerEvent) => void
  onPointerMove: (e: ReactPointerEvent) => void
}

const TITLES: Record<PillState['kind'], string> = {
  idle: 'اضغط للتسجيل',
  recording: 'بيسمع — اضغط للإيقاف',
  transcribing: 'بيفرّغ…',
  inserted: 'اتكتب',
  error: '',
  copied: 'الخانة اتغيّرت — النص اتنسخ للحافظة',
}

/**
 * The whole widget is one button.
 *
 * Everything else — settings, help, the transcript fallback — moved to the tray or the
 * clipboard, so what floats over the user's work is a single small circle. That puts the entire
 * burden of communicating state on one shape, which is why it changes colour, glyph, and motion
 * together rather than leaning on any one of them.
 */
export function Pill({ state, onToggleRecord, onPointerDown, onPointerMove }: PillProps) {
  const recording = state.kind === 'recording'
  const className = [
    s.mic,
    recording && s.isRecording,
    state.kind === 'transcribing' && s.isBusy,
    state.kind === 'inserted' && s.isDone,
    state.kind === 'copied' && s.isCopied,
    state.kind === 'error' && s.isError,
  ]
    .filter(Boolean)
    .join(' ')

  // While recording the ring breathes with the input level, so "is it hearing me?" gets an
  // answer without spending any space on a separate meter.
  const level = recording ? (state.levels[state.levels.length - 1] ?? 0) : 0

  return (
    <div className={s.root} data-surface="pill">
      <button
        type="button"
        className={className}
        onClick={onToggleRecord}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        disabled={state.kind === 'transcribing'}
        title={state.kind === 'error' ? state.message : TITLES[state.kind]}
        aria-label={recording ? 'إيقاف التسجيل' : 'ابدأ التسجيل'}
        aria-pressed={recording}
        style={recording ? ({ '--level': Math.min(1, level * 4) } as CSSProperties) : undefined}
      >
        <Glyph state={state} />
      </button>
    </div>
  )
}

function Glyph({ state }: { state: PillState }) {
  switch (state.kind) {
    case 'transcribing':
      return <div className={s.spinner} />
    case 'inserted':
      return <CheckIcon />
    case 'copied':
      return <ClipboardIcon />
    case 'error':
      return <WarnIcon />
    case 'recording':
      // A stop square, not a microphone: the button's action has changed, and an unchanged
      // glyph is what made the recording state unreadable in the first place.
      return <StopIcon />
    default:
      return <MicIcon />
  }
}
