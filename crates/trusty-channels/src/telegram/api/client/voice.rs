//! Voice notes use the same bot identity as messages. Never return a file URL.
use super::{classify_transport_error, interpret_envelope, BaseClient, TelegramError};
use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};

const LIMIT: usize = 8 * 1024 * 1024;

fn transport(err: reqwest::Error) -> TelegramError {
    TelegramError::Transport {
        reason: classify_transport_error(&err),
    }
}

impl BaseClient {
    /// Why: limit the file paths and bytes accepted from the service.
    /// Test: voice_refuses_unrelated_files.
    /// What: Download only Telegram-generated voice paths, enforcing the cap while streaming.
    pub async fn voice_note(&self, id: &str) -> Result<Vec<u8>, TelegramError> {
        let meta = self.call_method("getFile", &json!({"file_id":id})).await?;
        let path = meta["result"]["file_path"].as_str().unwrap_or_default();
        let valid = path
            .strip_prefix("voice/")
            .and_then(|s| s.rsplit_once('.'))
            .is_some_and(|(name, ext)| {
                matches!(ext, "oga" | "ogg")
                    && !name.is_empty()
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            });
        if !valid || meta["result"]["file_size"].as_u64().unwrap_or(0) > LIMIT as u64 {
            return Err(TelegramError::Api("Unsupported voice note".into()));
        }
        let key = self.token.as_deref().ok_or(TelegramError::MissingToken)?;
        let url = format!(
            "{}/file/bot{key}/{path}",
            self.base_url.trim_end_matches('/')
        );
        let mut response = self.http.get(url).send().await.map_err(transport)?;
        if !response.status().is_success() {
            return Err(TelegramError::UnexpectedStatus(response.status().as_u16()));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if bytes.len() + chunk.len() > LIMIT {
                return Err(TelegramError::Api("Voice note too large".into()));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// Why: avoid duplicate notifications for one reply.
    /// Test: voice_round_trip_stays_on_the_bound_bot.
    /// What: Upload a local Ogg Opus reply once, silently after the text message.
    pub async fn send_voice_note(&self, chat: i64, bytes: Vec<u8>) -> Result<Value, TelegramError> {
        let key = self.token.as_deref().ok_or(TelegramError::MissingToken)?;
        if !bytes.starts_with(b"OggS") || bytes.len() > LIMIT {
            return Err(TelegramError::Api("Invalid Ogg reply".into()));
        }
        let form = Form::new()
            .text("chat_id", chat.to_string())
            .text("disable_notification", "true")
            .text("protect_content", "true")
            .part(
                "voice",
                Part::bytes(bytes)
                    .file_name("reply.ogg")
                    .mime_str("audio/ogg")
                    .map_err(transport)?,
            );
        let url = format!("{}/bot{key}/sendVoice", self.base_url.trim_end_matches('/'));
        let response = self
            .http
            .post(url)
            .multipart(form)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(TelegramError::UnexpectedStatus(status));
        }
        interpret_envelope(status, response.json().await.map_err(transport)?)
    }
}
