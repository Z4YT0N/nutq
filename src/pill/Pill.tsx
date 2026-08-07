import { useEffect, useState } from 'react'
import s from './pill.module.css'
import { GearIcon, HelpIcon, MicIcon, CloseIcon, CheckIcon, WarnIcon } from './icons'

/**
 * Mirrors `session::State` in the Rust core. The UI never decides what happens next — it
 * emits intents and renders whatever state the core reports back.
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
  onClose: () => void
  onCopy: (text: string) => void
  onPaste: (text: string) => void
}

export function Pill({
  state,
  onToggleRecord,
  onOpenSettings,
  onOpenHelp,
  onClose,
  onCopy,
  onPaste,
}: PillProps) {
  const recording = state.kind === 'recording'
  const busy = state.kind === 'transcribing'

  return (
    <div className={s.root}>
      <div className={s.topRow}>
        <div className={s.dragHandle} data-tauri-drag-region />
        <button type="button" className={s.close} onClick={onClose} aria-label="إغلاق">
          <CloseIcon />
        </button>
      </div>

      {state.kind === 'manualPaste' ? (
        <ManualPaste text={state.text} onCopy={onCopy} onPaste={onPaste} />
      ) : (
        <>
          <div className={s.mainRow}>
            <button
              type="button"
              className={s.sideButton}
              onClick={onOpenSettings}
              disabled={recording}
              aria-label="الإعدادات"
            >
              <GearIcon />
            </button>

            <MicButton state={state} onClick={onToggleRecord} />

            <button
              type="button"
              className={s.sideButton}
              onClick={onOpenHelp}
              disabled={recording}
              aria-label="مساعدة"
            >
              <HelpIcon />
            </button>
          </div>

          {recording && <Meter levels={state.levels} />}
          {busy && <p className={s.hint}>جاري التفريغ…</p>}
          {state.kind === 'error' && <p className={s.hint}>{state.message}</p>}
        </>
      )}
    </div>
  )
}

function MicButton({ state, onClick }: { state: PillState; onClick: () => void }) {
  const className = [
    s.mic,
    state.kind === 'recording' && s.isRecording,
    state.kind === 'transcribing' && s.isBusy,
    state.kind === 'inserted' && s.isDone,
    state.kind === 'error' && s.isError,
  ]
    .filter(Boolean)
    .join(' ')

  const label =
    state.kind === 'recording' ? 'إيقاف التسجيل' : state.kind === 'transcribing' ? 'جاري التفريغ' : 'ابدأ التسجيل'

  return (
    <button
      type="button"
      className={className}
      onClick={onClick}
      disabled={state.kind === 'transcribing'}
      aria-label={label}
    >
      {state.kind === 'transcribing' ? (
        <div className={s.spinner} />
      ) : state.kind === 'inserted' ? (
        <CheckIcon />
      ) : state.kind === 'error' ? (
        <WarnIcon />
      ) : (
        <MicIcon />
      )}
    </button>
  )
}

const BAR_COUNT = 9

/** Live input level. Bars are driven by RMS values pushed from the Rust capture thread. */
function Meter({ levels }: { levels: number[] }) {
  const bars = Array.from({ length: BAR_COUNT }, (_, i) => levels[levels.length - BAR_COUNT + i] ?? 0)
  return (
    <div className={s.meter} aria-hidden>
      {bars.map((level, i) => (
        <span
          // Positional identity is correct here: bars are slots in a scrolling window, not
          // stable entities, and levels can repeat.
          // biome-ignore lint/suspicious/noArrayIndexKey: fixed-length visual slots
          key={i}
          className={s.bar}
          style={{ height: `${Math.max(3, Math.min(1, level) * 26)}px` }}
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
      <p className={s.hint}>الخانة الأصلية اتغيّرت — النص محفوظ</p>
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
          لصق هنا
        </button>
      </div>
    </div>
  )
}
