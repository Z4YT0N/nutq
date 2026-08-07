# Plan dialogue — Nutq

Log of Claude ↔ Codex exchanges, per the standing `codex-collab` protocol.

---

## 2026-08-07 · Round 1 · plan-debate

**Claude → Codex.** Full plan for Nutq (Tauri v2 + Rust, Audar-ASR GGUF on a llama.cpp sidecar,
Whisper fallback, UIA focus detection, non-activating overlay, clipboard/SendInput injection),
with machine specs, model research, and the owner's four settled decisions embedded. Asked for
an adversarial critique with named high-risk areas: hotkey design, pill/hotkey interaction, the
clipboard save/restore race, warm-VRAM pressure on a 6 GB display GPU, the 30 s context window,
and UIA behaviour in Chrome/Electron/Windows Terminal.

Brief: `scratch/brief-round1.md`. Raw reply:
`%TEMP%\delegate-relay\nutq-2026-08-07T19-13-24-872Z\finalMessage.md`.

**Codex → Claude.** Verdict **DISAGREE** — architecture viable, but several launch-blocking
correctness and safety issues. 20 numbered objections, an 8-point counter-proposal, and 12
investigation requests.

**Outcome — adopted essentially all of it.** Three objections were launch-blocking:

1. **Stale-target injection.** Restoring foreground to the captured HWND before pasting can put
   private dictation into whatever window the user switched to. → Insert only if the target is
   still the focused, compatible target; never `SetForegroundWindow` + `AttachThreadInput`;
   Copy/Paste fallback in the pill otherwise.
2. **Clipboard "byte-for-byte restore" is not achievable.** `CF_UNICODETEXT` cannot preserve
   HTML/RTF/images/file lists/delayed-rendered formats, and clipboard history retains the
   dictated text anyway. → Downgraded to guarded best-effort restore (sequence number + private
   marker) plus history/cloud exclusion formats.
3. **`RegisterHotKey` cannot implement push-to-talk.** It delivers press events only. → Hold-to-
   talk needs a `WH_KEYBOARD_LL` hook on a dedicated message-loop thread; `RegisterHotKey` with
   `MOD_NOREPEAT` is kept for toggle mode only.

Also adopted: one session state machine owning all recording state, with session IDs so late
engine results are discarded (the pill and hotkey racing each other was an unaddressed bug
class); fail-closed per-framework UIA adapters instead of a permissive `TextPattern` test;
`SendInput` ahead of clipboard in the injection ladder because it leaves the clipboard untouched;
OS-assigned sidecar ports + per-launch bearer tokens + Job Objects; fallback retries the current
utterance rather than discarding it; the 25 s split-and-concatenate cut from MVP in favour of a
28 s cap with pre/post-roll and a real VAD; history opt-in; and the DPI conversion flagged as
probably backwards (UIA rects and `SetWindowPos` are both physical pixels) — to be measured
before it is written.

**Not adopted in full.** Codex's sidecar hardening list included process-ownership verification
and stderr redaction; for a single-user local tool the proportionate subset is OS-assigned port
+ loopback bind + per-launch token + Job Object. Revisit if this is ever distributed.

**Next.** Codex's investigation request #1/#2 is the same gate the plan already had at step 2:
run the Audar spike and establish the real llama.cpp request contract, with Q4 vs Q8 measured.
Round 2 goes out with the revised plan plus the spike's measured numbers.
