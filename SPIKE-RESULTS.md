# Step 0 gate — Audar-ASR-V1-Turbo on llama.cpp

**Verdict: PASS.** The architecture holds. Audar runs on `llama-server` with no Python and no
PyTorch, and transcribes Egyptian Arabic well.

Measured 2026-08-07 on the target machine: RTX 3060 Laptop (6144 MiB), i7-11370H, 40 GB RAM,
llama.cpp **b10321** `win-vulkan-x64`. Sample: 16.7 s of Egyptian Arabic, 16 kHz mono
(`scratch/test-ar-eg.wav`, synthesised with the `ar-EG` SAPI voice).

## The uncertainty that mattered

llama.cpp documents audio input as *"highly experimental"*, and an OpenAI-style `input_audio`
part is not proof that a given build accepts a given architecture. It does:

```
/props → "modalities": {"vision": false, "video": false, "audio": true}
```

`POST /v1/chat/completions` with an `input_audio` content part returns 200 and a transcript.

## Numbers

| Config | Load | VRAM delta | Cold call | Warm calls | Peak VRAM |
|---|---|---|---|---|---|
| Q8_0, `-ngl 99` | 5 s | **3416 MiB** | 4295 ms | 650 / 708 ms | 4692 MiB |
| **Q4_K_M, `-ngl 99`** | 5 s | **2723 MiB** | 3120 ms | **575 / 541 ms** | 4006 MiB |
| Q4_K_M, `-ngl 16` | 4 s | 2166 MiB | 2546 ms | 1758 / 1905 ms | 3492 MiB |

Desktop baseline is ~1270 MiB, and VRAM returns to it fully after each shutdown — no leak, and
the sequenced-shutdown-before-fallback design has something real to wait for.

**Q4_K_M with full offload is the default.** It is both faster and 693 MiB lighter than Q8, and
the accuracy difference on this sample is a wash (Q8 got `الأحساء` right and `بتاع` wrong; Q4 the
reverse). On a 6 GB card that also drives the desktop, Q8 leaves ~1.45 GB for everything else;
Q4 leaves ~2.1 GB.

Partial offload is kept as a low-VRAM option, not a default: `-ngl 16` saves a further 557 MiB
but costs 3–4× the latency.

## Accuracy

Reference:
> إزيك يا محمود، عامل إيه النهاردة؟ أنا شغال على مشروع الإي آر بي بتاع مصنع الألوميتال في الأحساء، ومحتاج أعمل ديبلوي للموقع وأظبط قاعدة البيانات قبل نهاية الأسبوع.

Q4_K_M:
> إزاي ك يا محمود عامل إيه النهاردة أنا شغال على مشروع الإي آر بي بتاع مصنع الألومنيوم في الإحسائي و محتاج أعمل دبلوي للموقع و أضبط قاعدة البيانات قبل نهاية الأسبوع

Dialect vocabulary lands: `النهاردة`, `شغال`, `عامل إيه`, `محتاج أعمل`, `قاعدة البيانات`,
`نهاية الأسبوع`. The spelled-out English acronym `الإي آر بي` survives. Errors are `إزيك` split
into `إزاي ك`, and the place name `الأحساء` → `الإحسائي`.

Two caveats worth stating plainly:

* This is **synthesised** speech — clean, evenly paced, no room noise. Real dictation will be
  harder, and the honest accuracy check is Mahmoud reading the same sentences into his own mic.
* **The model emits no punctuation at all.** No commas, no full stops, no question marks. That is
  the raw output, and post-processing was explicitly declined — so this is what will be typed
  into text fields. Worth revisiting once it has been lived with.

## Findings that changed the code

1. **The Arabic system prompt is inert.** `فرّغ الكلام العربي التالي.` produced output
   byte-identical to sending no system prompt, in every configuration tested. `Lang::Auto` — no
   prompt — is now the default, which also leaves the model free to follow Arabic/English
   code-switching. The pinned-language prompts remain for when the user forces a language.
2. **Cold vs warm is a 5–6× difference** (3120 ms vs ~560 ms). The engine must stay warm between
   utterances, and the HTTP timeout must be generous enough not to send a good recording to the
   fallback just because it was the first one after a load.
3. Base64 of 16 s of audio is ~714 KB — past the Windows command-line limit. Audio goes to the
   sidecar in a request body built in memory, never through a shell argument.

## Reproducing

```bash
bash scratch/spike.sh          # results land in scratch/spike-results/
```
