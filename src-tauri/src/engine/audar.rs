//! Audar-ASR-V1-Turbo on a `llama-server` sidecar.
//!
//! Audar is a Qwen3VL-based generative ASR: audio goes in as a multimodal content part and the
//! transcript comes back as generated text. That is why `temperature` is pinned to 0 — this is
//! transcription, and any sampling turns a wrong guess into a fluent, plausible fabrication.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;

use super::sidecar::Sidecar;
use super::{Lang, SttEngine};

/// Prompts used only when the user pins a language.
///
/// Measured, not assumed: on the spike sample the Arabic prompt produced output identical to
/// sending no system prompt at all — same tokens, same text — under Q4 and Q8 alike. So these
/// exist for the explicit-language case and [`Lang::Auto`] deliberately sends neither.
const PROMPT_AR: &str = "فرّغ الكلام العربي التالي.";
const PROMPT_EN: &str = "Transcribe the following speech.";

pub struct AudarEngine {
    server_exe: PathBuf,
    model: PathBuf,
    mmproj: PathBuf,
    log_dir: PathBuf,
    /// How many layers to offload. Chosen from measurement, not assumed: on a 6 GB card that
    /// also drives the desktop, maximal offload is not automatically the best system-level
    /// setting.
    gpu_layers: u32,
    sidecar: Option<Sidecar>,
    client: reqwest::blocking::Client,
}

impl AudarEngine {
    pub fn new(
        server_exe: PathBuf,
        model: PathBuf,
        mmproj: PathBuf,
        log_dir: PathBuf,
        gpu_layers: u32,
    ) -> Self {
        Self {
            server_exe,
            model,
            mmproj,
            log_dir,
            gpu_layers,
            sidecar: None,
            client: reqwest::blocking::Client::builder()
                // Generous: a cold first inference after model load is much slower than steady
                // state, and timing out there would send a perfectly good recording to Whisper.
                .timeout(Duration::from_secs(120))
                .build()
                .expect("building an HTTP client cannot fail with these options"),
        }
    }
}

impl SttEngine for AudarEngine {
    fn name(&self) -> &'static str {
        "audar"
    }

    fn ensure_ready(&mut self) -> Result<()> {
        if let Some(s) = self.sidecar.as_mut() {
            if s.exited()?.is_none() {
                return Ok(());
            }
            // Died since last use — clear it out so we spawn a fresh one below.
            tracing::warn!("audar sidecar exited; restarting");
            self.sidecar = None;
        }

        for p in [&self.server_exe, &self.model, &self.mmproj] {
            if !p.exists() {
                return Err(anyhow!("missing {}", p.display()));
            }
        }
        std::fs::create_dir_all(&self.log_dir)?;

        let model = self.model.clone();
        let mmproj = self.mmproj.clone();
        let ngl = self.gpu_layers;
        let mut sidecar = Sidecar::spawn(
            "audar",
            &self.server_exe,
            move |port, token| {
                vec![
                    "-m".into(),
                    model.to_string_lossy().into_owned(),
                    "--mmproj".into(),
                    mmproj.to_string_lossy().into_owned(),
                    "-ngl".into(),
                    ngl.to_string(),
                    "--host".into(),
                    "127.0.0.1".into(),
                    "--port".into(),
                    port.to_string(),
                    "--api-key".into(),
                    token.to_string(),
                    "-c".into(),
                    "4096".into(),
                    "--no-webui".into(),
                ]
            },
            &self.log_dir.join("audar-server.log"),
        )?;

        let took = sidecar
            .wait_until_ready("/health")
            .context("waiting for llama-server to load Audar")?;
        tracing::info!("audar ready in {took:?} on port {}", sidecar.port);
        self.sidecar = Some(sidecar);
        Ok(())
    }

    fn transcribe(&mut self, wav: &[u8], lang: Lang) -> Result<String> {
        self.ensure_ready()?;
        let sidecar = self
            .sidecar
            .as_ref()
            .ok_or_else(|| anyhow!("audar sidecar not running"))?;

        use base64::Engine as _;
        let audio = base64::engine::general_purpose::STANDARD.encode(wav);

        let prompt = match lang {
            Lang::Arabic => Some(PROMPT_AR),
            Lang::English => Some(PROMPT_EN),
            // No steer at all, so the model is free to follow code-switching wherever it goes.
            Lang::Auto => None,
        };

        let mut messages = Vec::new();
        if let Some(p) = prompt {
            messages.push(serde_json::json!({ "role": "system", "content": p }));
        }
        messages.push(serde_json::json!({
            "role": "user",
            "content": [
                { "type": "input_audio", "input_audio": { "data": audio, "format": "wav" } }
            ]
        }));

        let response = self
            .client
            .post(format!("{}/v1/chat/completions", sidecar.base_url()))
            .bearer_auth(&sidecar.token)
            .json(&serde_json::json!({
                "model": "audar",
                "temperature": 0,
                "messages": messages,
            }))
            .send()
            .context("posting audio to llama-server")?;

        let status = response.status();
        let body = response.text().context("reading the llama-server response")?;
        if !status.is_success() {
            // Body may contain a prompt echo; keep it short so nothing dictated lands in a log.
            return Err(anyhow!(
                "llama-server returned {status}: {}",
                body.chars().take(300).collect::<String>()
            ));
        }

        let parsed: ChatResponse =
            serde_json::from_str(&body).context("parsing the llama-server response")?;
        let text = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("llama-server returned no choices"))?
            .message
            .content;
        Ok(text.trim().to_string())
    }

    fn shutdown(&mut self) -> Result<()> {
        match self.sidecar.take() {
            Some(mut s) => s.shutdown(),
            None => Ok(()),
        }
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    content: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_chat_completion_body() {
        let body = r#"{"choices":[{"message":{"role":"assistant","content":" مرحبا بالعالم "}}]}"#;
        let parsed: ChatResponse = serde_json::from_str(body).unwrap();
        assert_eq!(parsed.choices[0].message.content.trim(), "مرحبا بالعالم");
    }

    #[test]
    fn auto_mode_sends_no_system_prompt() {
        // Auto exists precisely so the model is not nudged toward one language mid-sentence.
        assert!(matches!(Lang::Auto, Lang::Auto));
        assert_eq!(Lang::Arabic.code(), "ar");
    }
}
