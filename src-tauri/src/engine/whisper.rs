//! Whisper on a `whisper-server` sidecar — the fallback engine.
//!
//! Deliberately the **CPU** build. whisper.cpp ships no Vulkan binary for Windows, and more
//! importantly the fallback exists for when Audar is in trouble — often *because* the GPU is
//! contended. Running it on the CPU means the two engines never compete for the same 6 GB, and
//! large-v3-turbo on eight threads is fast enough for a rescue path.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;

use super::sidecar::Sidecar;
use super::{Lang, SttEngine};

pub struct WhisperEngine {
    server_exe: PathBuf,
    model: PathBuf,
    log_dir: PathBuf,
    threads: u32,
    sidecar: Option<Sidecar>,
    client: reqwest::blocking::Client,
}

impl WhisperEngine {
    pub fn new(server_exe: PathBuf, model: PathBuf, log_dir: PathBuf, threads: u32) -> Self {
        Self {
            server_exe,
            model,
            log_dir,
            threads,
            sidecar: None,
            client: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(120))
                .build()
                .expect("building an HTTP client cannot fail with these options"),
        }
    }
}

impl SttEngine for WhisperEngine {
    fn name(&self) -> &'static str {
        "whisper"
    }

    fn ensure_ready(&mut self) -> Result<()> {
        if let Some(s) = self.sidecar.as_mut() {
            if s.exited()?.is_none() {
                return Ok(());
            }
            tracing::warn!("whisper sidecar exited; restarting");
            self.sidecar = None;
        }

        for p in [&self.server_exe, &self.model] {
            if !p.exists() {
                return Err(anyhow!("missing {}", p.display()));
            }
        }
        std::fs::create_dir_all(&self.log_dir)?;

        let model = self.model.clone();
        let threads = self.threads;
        let mut sidecar = Sidecar::spawn(
            "whisper",
            &self.server_exe,
            move |port, _token| {
                vec![
                    "-m".into(),
                    model.to_string_lossy().into_owned(),
                    "--host".into(),
                    "127.0.0.1".into(),
                    "--port".into(),
                    port.to_string(),
                    "-t".into(),
                    threads.to_string(),
                    // Timestamps would have to be stripped before insertion anyway.
                    "-nt".into(),
                    // Keep the GPU entirely for Audar.
                    "-ng".into(),
                ]
            },
            &self.log_dir.join("whisper-server.log"),
        )?;

        // whisper-server has no dedicated health route; the root path answers once it is up.
        let took = sidecar
            .wait_until_ready("/")
            .context("waiting for whisper-server to load its model")?;
        tracing::info!("whisper ready in {took:?} on port {}", sidecar.port);
        self.sidecar = Some(sidecar);
        Ok(())
    }

    fn transcribe(&mut self, wav: &[u8], lang: Lang) -> Result<String> {
        self.ensure_ready()?;
        let sidecar = self
            .sidecar
            .as_ref()
            .ok_or_else(|| anyhow!("whisper sidecar not running"))?;

        let form = reqwest::blocking::multipart::Form::new()
            .part(
                "file",
                reqwest::blocking::multipart::Part::bytes(wav.to_vec())
                    .file_name("audio.wav")
                    .mime_str("audio/wav")?,
            )
            .text("language", lang.code())
            .text("response_format", "json")
            // Without this Whisper happily "translates" Arabic into English.
            .text("translate", "false");

        let response = self
            .client
            .post(format!("{}/inference", sidecar.base_url()))
            .multipart(form)
            .send()
            .context("posting audio to whisper-server")?;

        let status = response.status();
        let body = response.text().context("reading the whisper-server response")?;
        if !status.is_success() {
            return Err(anyhow!(
                "whisper-server returned {status}: {}",
                body.chars().take(300).collect::<String>()
            ));
        }

        let parsed: InferenceResponse =
            serde_json::from_str(&body).context("parsing the whisper-server response")?;
        Ok(parsed.text.trim().to_string())
    }

    fn shutdown(&mut self) -> Result<()> {
        match self.sidecar.take() {
            Some(mut s) => s.shutdown(),
            None => Ok(()),
        }
    }
}

#[derive(Deserialize)]
struct InferenceResponse {
    text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_an_inference_body() {
        let parsed: InferenceResponse =
            serde_json::from_str(r#"{"text":"  إزيك يا محمود  "}"#).unwrap();
        assert_eq!(parsed.text.trim(), "إزيك يا محمود");
    }

    #[test]
    fn language_codes_match_whispers_expectations() {
        assert_eq!(Lang::Arabic.code(), "ar");
        assert_eq!(Lang::English.code(), "en");
        assert_eq!(Lang::Auto.code(), "auto");
    }
}
