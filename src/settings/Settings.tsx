import { useEffect, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import s from './page.module.css'

/** Mirrors `settings::Settings` in the Rust core. */
interface Config {
  language: 'Arabic' | 'English' | 'Auto'
  quantization: 'q4km' | 'q8'
  gpu_layers: number
  whisper_threads: number
  auto_show: boolean
  app_blocklist: string[]
  injection_overrides: Record<string, string>
  hotkey_mode: 'hold' | 'toggle'
  hotkey_chord: number[]
  history_enabled: boolean
  history_limit: number
  idle_unload_minutes: number
  launch_at_login: boolean
}

export function Settings() {
  const [config, setConfig] = useState<Config | null>(null)
  const [saved, setSaved] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    invoke<Config>('get_settings').then(setConfig).catch((e) => setError(String(e)))
  }, [])

  useEffect(() => {
    if (!saved) return
    const t = setTimeout(() => setSaved(false), 1600)
    return () => clearTimeout(t)
  }, [saved])

  if (error) return <main className={s.page}><p className={s.error}>{error}</p></main>
  if (!config) return <main className={s.page}><p className={s.muted}>جاري التحميل…</p></main>

  // Every change saves immediately: this is a preferences panel, not a form, and an unsaved
  // toggle that silently reverts is worse than no toggle.
  function update(patch: Partial<Config>) {
    const next = { ...(config as Config), ...patch }
    setConfig(next)
    invoke('set_settings', { next })
      .then(() => setSaved(true))
      .catch((e) => setError(String(e)))
  }

  return (
    <main className={s.page} dir="rtl">
      <header className={s.header}>
        <h1 className={s.title}>إعدادات نُطق</h1>
        <span className={saved ? s.savedOn : s.saved}>اتحفظ ✓</span>
      </header>

      <section className={s.section}>
        <h2 className={s.sectionTitle}>التفريغ</h2>

        <Row label="اللغة" hint="«تلقائي» بيسيب الموديل يمشي مع الخلط بين العربي والإنجليزي في نفس الجملة">
          <select
            className={s.select}
            value={config.language}
            onChange={(e) => update({ language: e.target.value as Config['language'] })}
          >
            <option value="Auto">تلقائي</option>
            <option value="Arabic">عربي</option>
            <option value="English">إنجليزي</option>
          </select>
        </Row>

        <Row label="حجم الموديل" hint="Q4 أسرع وبيوفّر 700 ميجا من الـ VRAM بنفس الدقة تقريباً">
          <select
            className={s.select}
            value={config.quantization}
            onChange={(e) => update({ quantization: e.target.value as Config['quantization'] })}
          >
            <option value="q4km">Q4 — 1.2 جيجا (موصى به)</option>
            <option value="q8">Q8 — 2.1 جيجا</option>
          </select>
        </Row>

        <Row label="طبقات على الكارت" hint={`${config.gpu_layers} — كل ما قلّت، وفّرت VRAM وبطّأت التفريغ`}>
          <input
            className={s.range}
            type="range"
            min={0}
            max={99}
            value={config.gpu_layers}
            onChange={(e) => update({ gpu_layers: Number(e.target.value) })}
          />
        </Row>

        <Row label="تفريغ الموديل بعد خمول" hint="بالدقايق. صفر = يفضل محمّل دايماً">
          <input
            className={s.number}
            type="number"
            min={0}
            max={120}
            value={config.idle_unload_minutes}
            onChange={(e) => update({ idle_unload_minutes: Number(e.target.value) })}
          />
        </Row>
      </section>

      <section className={s.section}>
        <h2 className={s.sectionTitle}>طريقة التشغيل</h2>

        <Row label="الاختصار" hint={config.hotkey_mode === 'hold' ? 'امسك المفاتيح، اتكلم، سيبها' : 'دوسة تبدأ ودوسة توقّف'}>
          <select
            className={s.select}
            value={config.hotkey_mode}
            onChange={(e) => update({ hotkey_mode: e.target.value as Config['hotkey_mode'] })}
          >
            <option value="hold">امسك واتكلم</option>
            <option value="toggle">دوسة تشغيل / إيقاف</option>
          </select>
        </Row>

        <Row label="المفاتيح" hint="مش Ctrl+Alt عمداً — لوحات المفاتيح الدولية بتولّده من AltGr">
          <code className={s.chord}>Left Ctrl + Left Win</code>
        </Row>

        <Toggle
          label="اظهار تلقائي عند الضغط على خانة كتابة"
          hint="لو قفلته، الاختصار لوحده هو اللي يشغّل التسجيل"
          checked={config.auto_show}
          onChange={(auto_show) => update({ auto_show })}
        />
      </section>

      <section className={s.section}>
        <h2 className={s.sectionTitle}>الخصوصية</h2>

        <Toggle
          label="حفظ سجل بالنصوص"
          hint="مقفول افتراضياً. الصوت مابيتحفظش أبداً، ولا بيتكتب في اللوج"
          checked={config.history_enabled}
          onChange={(history_enabled) => update({ history_enabled })}
        />

        <Toggle
          label="التشغيل مع بدء الويندوز"
          hint=""
          checked={config.launch_at_login}
          onChange={(launch_at_login) => update({ launch_at_login })}
        />

        <Row label="برامج مستثناة" hint="أسماء الملفات التنفيذية، واحد في كل سطر — مش هيظهر فيها الزرار">
          <textarea
            className={s.textarea}
            rows={3}
            spellCheck={false}
            defaultValue={config.app_blocklist.join('\n')}
            onBlur={(e) =>
              update({
                app_blocklist: e.target.value
                  .split('\n')
                  .map((l) => l.trim())
                  .filter(Boolean),
              })
            }
          />
        </Row>
      </section>
    </main>
  )
}

function Row({ label, hint, children }: { label: string; hint?: string; children: React.ReactNode }) {
  return (
    <div className={s.row}>
      <div className={s.rowText}>
        <span className={s.label}>{label}</span>
        {hint && <span className={s.hint}>{hint}</span>}
      </div>
      <div className={s.control}>{children}</div>
    </div>
  )
}

function Toggle({
  label,
  hint,
  checked,
  onChange,
}: {
  label: string
  hint?: string
  checked: boolean
  onChange: (v: boolean) => void
}) {
  return (
    <label className={s.row}>
      <div className={s.rowText}>
        <span className={s.label}>{label}</span>
        {hint && <span className={s.hint}>{hint}</span>}
      </div>
      <div className={s.control}>
        <input
          type="checkbox"
          className={s.checkbox}
          checked={checked}
          onChange={(e) => onChange(e.target.checked)}
        />
      </div>
    </label>
  )
}
