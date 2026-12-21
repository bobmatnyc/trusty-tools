//! Exercise the actual engine with no possible model response.
use super::{Scripted, empty_servers};
use crate::ask::{AskEngine, Origin, ThreadRef};
use crate::assistants::{AssistantHome, AssistantInstanceId, AssistantRole};
use std::sync::Arc;

#[tokio::test]
async fn time_math_both_roles_use_the_same_result_without_model_tokens() {
    for (id, role) in [
        ("izzie", AssistantRole::Personal),
        ("cto-assistant", AssistantRole::Cto),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let home = AssistantHome::under(
            tmp.path().join("trusty-agents"),
            AssistantInstanceId::new(id).unwrap(),
        );
        home.ensure().unwrap();
        std::fs::write(home.instructions_path(), role.template()).unwrap();
        let llm = Arc::new(Scripted::new(vec![]));
        let engine = AskEngine::new(home.clone(), llm.clone()).with_mcp_config(empty_servers(&tmp));
        for (i,(facts, expected, eta)) in [
            (
                "My train was due at 10:31 but the confirmed arrival is 10:53. I need 24 minutes to walk to an 11:12 appointment.",
                "5 minutes late",
                "11:17",
            ),
            (
                "My shuttle now arrives 2:47 instead of 2:32. It's a 21-minute walk to a 3:14 appointment.",
                "6 minutes to spare",
                "3:08",
            ),
            (
                "I arrive at 10:42 and walk 18 minutes to my 11:00 meeting.",
                "exactly on time",
                "11:00",
            ),
            (
                "I arrive at 23:48 and walk 22 minutes to my 00:05 appointment tomorrow.",
                "5 minutes late",
                "00:10 the next day",
            ),
            (
                "I arrive at 13:56 and walk 19 minutes to my 14:24 meeting.",
                "9 minutes to spare",
                "14:15",
            ),
            (
                "I arrive at 08:47 and walk 33 minutes to my 09:12 meeting.",
                "8 minutes late",
                "09:20",
            ),
        ].into_iter().enumerate() {
            let question = format!(
                "{facts} Will I make it? Draft a short text to the host with my ETA. Don't send."
            );
            let answer = engine.ask(&question).await.unwrap();
            let task=AskEngine::new(home.clone(),llm.clone()).with_mcp_config(empty_servers(&tmp))
                .with_thread(Some(ThreadRef {origin:Origin::Task,key:format!("time-test-{i}")}));
            assert_eq!(task.ask(&question).await.unwrap(),answer);
            assert!(
                answer.split('.').next().unwrap().ends_with(expected),
                "{id}: {answer}"
            );
            assert_eq!(answer.matches(eta).count(), 2, "{id}: {answer}");
        }
        assert!(llm.requests().is_empty());
    }
}
