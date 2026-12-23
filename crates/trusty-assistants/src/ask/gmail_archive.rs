//! Archive only. The wrapper checks provider evidence before proposing and
//! rechecks it at approval. Never take a label, action or account from chat.
use crate::ask::gw_backend::{AccountSource, accepted, account_refusal, user_client};
use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};
use trusty_gworkspace::api::services::gmail::messages::{
    get_gmail_message_content, modify_gmail_messages,
};

pub const NAME: &str = "gmail_archive";
pub struct Archive(pub AccountSource);

pub fn valid(args: &Value) -> bool {
    args.as_object().is_some_and(|o| o.len() == 1)
        && args["message_ids"].as_array().is_some_and(|ids| {
            let mut seen = std::collections::HashSet::new();
            (1..=25).contains(&ids.len())
                && ids.iter().all(|v| {
                    v.as_str().is_some_and(|id| {
                        (1..=64).contains(&id.len())
                            && id.bytes().all(|b| b.is_ascii_hexdigit())
                            && seen.insert(id)
                    })
                })
        })
}

fn request(account: &str, args: &Value) -> Value {
    json!({"account":account,"message_ids":args["message_ids"],"remove_label_ids":["INBOX"]})
}

fn archived(body: &Value, id: &Value) -> bool {
    body.get("id") == Some(id)
        && body["labelIds"].as_array().is_some_and(|labels| {
            labels.iter().all(|v| {
                v.as_str()
                    .is_some_and(|s| !matches!(s, "INBOX" | "TRASH" | "SPAM"))
            })
        })
}

#[async_trait]
impl ToolExecutor for Archive {
    fn name(&self) -> &str {
        NAME
    }
    fn schema(&self) -> Value {
        json!({"type":"function","function":{"name":NAME,
            "description":"Propose archiving eligible Gmail messages in the bound account. Removes only INBOX after owner approval. Never deletes. A pending proposal is not a completed archive.",
            "parameters":{"type":"object","additionalProperties":false,"required":["message_ids"],
            "properties":{"message_ids":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":25}}}}})
    }
    async fn execute(&self, args: Value) -> ToolResult {
        if !valid(&args) || !crate::ask::bound_account::in_approved_scope() {
            return ToolResult::err("Archive needs an approved message selection.");
        }
        let account = match self.0.resolve().await {
            Ok(a) => a.identity,
            Err(e) => return account_refusal(NAME, &e),
        };
        let Ok(client) = user_client() else {
            return ToolResult::err("Gmail is unavailable.");
        };
        let Ok(response) = modify_gmail_messages(&client, request(&account, &args)).await else {
            return ToolResult::err("Archive outcome unknown. Check the inbox before retrying.");
        };
        if accepted(response).is_err() {
            return ToolResult::err("Gmail did not confirm the archive.");
        }
        let ids = args["message_ids"].as_array().expect("validated");
        for id in ids {
            let read =
                get_gmail_message_content(&client, json!({"account":account,"message_id":id}))
                    .await;
            if !read.is_ok_and(|v| archived(&v, id)) {
                return ToolResult::err(
                    "Could not verify every message after archive. Check the inbox before retrying.",
                );
            }
        }
        ToolResult::ok(json!({"status":"archived","count":ids.len()}).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_only_removes_inbox() {
        let args = json!({"message_ids":["abc","def"]});
        assert!(valid(&args));
        assert_eq!(
            request("a", &args),
            json!({"account":"a","message_ids":["abc","def"],"remove_label_ids":["INBOX"]})
        );
        for bad in [
            json!({"message_ids":[]}),
            json!({"message_ids":["abc","abc"]}),
            json!({"message_ids":["../"]}),
            json!({"message_ids":["abc"],"add_label_ids":["TRASH"]}),
            json!({"message_ids":["abc"],"account":"b"}),
            json!({"message_ids":[1]}),
        ] {
            assert!(!valid(&bad));
        }
    }
    #[test]
    fn verify_labels_and_identity() {
        let id = json!("abc");
        assert!(archived(&json!({"id":"abc","labelIds":["UNREAD"]}), &id));
        for bad in [
            json!({"id":"def","labelIds":[]}),
            json!({"id":"abc"}),
            json!({"id":"abc","labelIds":["TRASH"]}),
            json!({"id":"abc","labelIds":["INBOX"]}),
        ] {
            assert!(!archived(&bad, &id));
        }
    }
}
