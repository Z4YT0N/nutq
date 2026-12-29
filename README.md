# نُطق — Nutq

Arabic-first voice typing for Windows. Runs entirely on your machine: no cloud, no API keys, no
audio leaving the laptop.

Built because `Win+H` is weak at Egyptian Arabic and Arabic/English code-switching, and sends
your audio to Microsoft.

## Trying it

The app lives in the system tray. There are two ways to dictate:

| | |
|---|---|
| **Hold `Left Ctrl + Left Win`** | Hold, speak, release. Works anywhere, even where the pill does not appear. |
| **Click into a text box** | A small pill appears beside the field. Click its microphone. |

The first recording is slow (~3 s) because the model loads; after that it is well under a second.

Not `Ctrl+Alt` — international layouts synthesise that from AltGr, so every Arabic character you
typed would start a recording.

## What it does not do

- **No punctuation.** The model emits none, and no cleanup layer was wanted. Text arrives exactly
  as transcribed.
- **No terminals by default.** Pasting into a shell runs what you pasted; you have to opt in.
- **No elevated windows.** Windows forbids a normal process from typing into an admin window.
- **28 seconds per recording.** Audar's context is 30 s; long-form chunking is not shipped yet
  because naive splitting loses words at the boundary.

## The models

| | Arabic WER | Where |
|---|---|---|
| **Audar-ASR-V1-Turbo** Q4_K_M | 24.8 % — #1 on the Open Universal Arabic ASR Leaderboard | GPU, via `llama-server` |
| Whisper large-v3-turbo | ~36.9 % | CPU, via `whisper-server`, only as fallback |

Whisper runs on the CPU on purpose: the fallback exists for when Audar is in trouble, often
*because* the GPU is contended, so the two never compete for the same 6 GB.

Measurements behind the defaults are in [SPIKE-RESULTS.md](SPIKE-RESULTS.md).

## Building

Needs Windows, Rust (MSVC toolchain), and the models and servers in `models/` and `binaries/`:

```
models/Audar-ASR-V1-Turbo-Q4_K_M.gguf
models/mmproj-Audar-ASR-V1-Turbo.gguf
models/ggml-large-v3-turbo-q5_0.bin
binaries/llama/       llama.cpp build with llama-server.exe
binaries/whisper/Release/  whisper.cpp build with whisper-server.exe
```

They are not in this repository, and the models have their own licenses. Audar is on
[Hugging Face](https://huggingface.co/audarai/Audar-ASR-V1-Turbo).

```bash
cd src-tauri
cargo run              # development
cargo build --release  # target/release/nutq.exe
cargo test
```

The UI is native Win32 and Direct2D. There is no webview.

## Layout

```
src-tauri/src/
  session.rs          the state machine that owns all recording state
  app.rs              the orchestrator: one channel, one brain thread
  audio/              capture, pre-roll, VAD
  engine/             the two sidecars and the fallback policy
  win/                focus detection, pill, settings window, tray, injection, hotkey
models/  binaries/     GGUFs and the prebuilt ggml servers (gitignored)
```

Design decisions and the record of the plan debate that shaped them:
[PLAN_DIALOGUE.md](PLAN_DIALOGUE.md).

## Privacy

History is off by default. Transcripts and audio are never written to the log. Dictated text is
kept out of Windows clipboard history and cloud clipboard via the documented exclusion formats,
and the clipboard is only used for apps that mishandle synthetic Unicode — everywhere else the
text is typed directly and your clipboard is never touched.

## License

[MIT](LICENSE)
