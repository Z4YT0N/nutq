import { useEffect, useState } from 'react'
import s from './pill.module.css'
import { CheckIcon, GearIcon, HelpIcon, MicIcon, StopIcon, WarnIcon } from './icons'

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
  /** Target window was lost mid-transcription, so the text is offered instead of typed. */
  | { kind: 'manualPaste'; text: string }

interface PillProps {
  state: PillState
  onToggleRecord: () => void
  onOpenSettings: () => void
  onOpenHelp: () => void
  onCopy: (text: string) => void
  onPaste: (text: string) => void
}

export function Pill({ state, onToggleRecord, onOpenSettings, onOpenHelp, onCopy, onPaste }: PillProps) {
  const rootClass = [
    s.root,
    state.kind === 'recording' && s.isRecording,
    state.kind === 'transcribing' && s.isBusy,
    state.kind === 'error' && s.isError,
  ]
    .filter(Boolean)
    .join(' ')

  return (
    // The bar itself drags the window; each control stops the event so clicks still land.
    <div className={rootClass} data-surface="pill" data-tauri-drag-region>
      <button type="button" className={s.sideButton} onClick={onOpenSettings} aria-label="الإعدادات">
        <GearIcon />
      </button>

      <MicButton state={state} onClick={onToggleRecord} />

      {state.kind === 'manualPaste' ? (
        <ManualPaste text={state.text} onCopy={onCopy} onPaste={onPaste} />
      ) : (
        <Status state={state} />
      )}

      <button type="button" className={s.sideButton} onClick={onOpenHelp} aria-label="مساعدة">
        <HelpIcon />
      </button>
    </div>
  )
}

function MicButton({ state, onClick }: { state: PillState; onClick: () => void }) {
  const recording = state.kind === 'recording'
  const className = [
    s.mic,
    recording && s.micRecording,
    state.kind === 'transcribing' && s.micBusy,
    state.kind === 'inserted' && s.micDone,
    state.kind === 'error' && s.micError,
  ]
    .filter(Boolean)
    .join(' ')

  return (
    <button
      type="button"
      className={className}
      onClick={onClick}
      disabled={state.kind === 'transcribing'}
      aria-label={recording ? 'إيقاف التسجيل' : 'ابدأ التسجيل'}
      aria-pressed={recording}
    >
      {state.kind === 'transcribing' ? (
        <div className={s.spinner} />
      ) : state.kind === 'inserted' ? (
        <CheckIcon />
      ) : state.kind === 'error' ? (
        <WarnIcon />
      ) : recording ? (
        // A stop square rather than a microphone: the button's *action* has changed, and an
        // unchanged glyph is exactly what made the recording state unreadable before.
        <StopIcon />
      ) : (
        <MicIcon />
      )}
    </button>
  )
}

const LABELS: Record<PillState['kind'], string> = {
  idle: 'اضغط للتسجيل',
  recording: 'بيسمع…',
  transcribing: 'بيفرّغ…',
  inserted: 'اتكتب ✓',
  error: '',
  manualPaste: '',
}

function Status({ state }: { state: PillState }) {
  return (
    <div className={s.status}>
      <span className={[s.label, state.kind === 'idle' && s.labelMuted].filter(Boolean).join(' ')}>
        {state.kind === 'error' ? state.message : LABELS[state.kind]}
      </span>
      {state.kind === 'recording' && <Meter levels={state.levels} />}
    </div>
  )
}

const BAR_COUNT = 14 // must match METER_BARS in app.rs

/** Live input level, so it is obvious the microphone is actually hearing something. */
function Meter({ levels }: { levels: number[] }) {
  const bars = Array.from({ length: BAR_COUNT }, (_, i) => levels[levels.length - BAR_COUNT + i] ?? 0)
  return (
    <div className={s.meter} aria-hidden>
      {bars.map((level, i) => (
        <span
          // Positional identity is correct: bars are slots in a scrolling window, not stable
          // entities, and levels repeat.
          // biome-ignore lint/suspicious/noArrayIndexKey: fixed-length visual slots
          key={i}
          className={s.bar}
          // Amplified: speech RMS sits low, and a meter that barely moves reads as broken.
          style={{ height: `${Math.max(2, Math.min(1, level * 3) * 12)}px` }}
        />
      ))}
    </div>
  )
}

function ManualPaste({
  text,
  onCopy,
  onPaste,
}: {
  text: string
  onCopy: (text: string) => void
  onPaste: (text: string) => void
}) {
  const [copied, setCopied] = useState(false)

  useEffect(() => {
    if (!copied) return
    const t = setTimeout(() => setCopied(false), 1500)
    return () => clearTimeout(t)
  }, [copied])

  return (
    <div className={s.fallback}>
      <div className={s.transcript}>{text}</div>
      <div className={s.fallbackActions}>
        <button
          type="button"
          className={s.textButton}
          onClick={() => {
            onCopy(text)
            setCopied(true)
          }}
        >
          {copied ? 'اتنسخ ✓' : 'نسخ'}
        </button>
        <button type="button" className={s.textButton} onClick={() => onPaste(text)}>
          لصق
        </button>
      </div>
    </div>
  )
}
