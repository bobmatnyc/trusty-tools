//! JSON-lines transport. The first line is the per-assistant vault value.
//! Use trusty-channels for every Telegram operation, never a global token.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use trusty_channels::telegram::api::{client::BaseClient, error::TelegramError};

async fn call(bot: &BaseClient, r: &Value) -> Option<Value> {
    let body = &r["body"];
    match r["method"].as_str()? {
        "voice" => Some(json!(
            STANDARD.encode(bot.voice_note(body["file_id"].as_str()?).await.ok()?)
        )),
        "sendVoice" => {
            let bytes = STANDARD.decode(body["voice"].as_str()?).ok()?;
            Some(
                bot.send_voice_note(body["chat_id"].as_i64()?, bytes)
                    .await
                    .ok()?["result"]
                    .clone(),
            )
        }
        // Activity is disposable. Bound retries and network waits so status
        // updates cannot hold the final send behind a lengthy timeout.
        method @ ("sendMessageDraft" | "sendChatAction") => {
            let value = tokio::time::timeout(
                std::time::Duration::from_millis(900),
                bot.call_method(method, body),
            )
            .await
            .ok()?
            .ok()?;
            Some(value["result"].clone())
        }
        method @ ("getMe" | "getWebhookInfo" | "sendMessage" | "answerCallbackQuery") => {
            Some(bot.call_method(method, body).await.ok()?["result"].clone())
        }
        _ => None,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let mut lines = io::stdin().lock().lines();
    let Some(Ok(token)) = lines.next() else {
        return Ok(());
    };
    if token.is_empty() {
        return Ok(());
    }
    let Ok(bot) = BaseClient::dedicated_bot(token) else {
        return Ok(());
    };
    for line in lines {
        let Ok(request) = serde_json::from_str::<Value>(&line?) else {
            break;
        };
        let value = if request["method"] == "getUpdates" {
            match bot.call_method("getUpdates", &request["body"]).await {
                Ok(reply) => Some(reply["result"].clone()),
                Err(TelegramError::UnexpectedStatus(409)) => {
                    println!("{}", json!({"conflict":true}));
                    io::stdout().flush()?;
                    break;
                }
                Err(_) => None,
            }
        } else {
            call(&bot, &request).await
        };
        println!("{}", json!({"result":value}));
        io::stdout().flush()?;
    }
    Ok(())
}
