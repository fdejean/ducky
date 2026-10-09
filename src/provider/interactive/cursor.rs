//! Cursor's blocking ACP extensions, mapped to Ducky's typed questions and plan review.

use super::{acp::Session, ask};
use crate::{
    agent::interaction::{
        Choice, InteractionId, InteractionKind, InteractionRequest, InteractionResponse, Question,
    },
    provider::{EventSink, InteractionReceiver},
};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) async fn answer(
    session: &mut Session,
    value: &Value,
    events: &Option<EventSink>,
    interactions: &Option<InteractionReceiver>,
) -> Result<()> {
    let request = request(value);
    let response = match &request {
        Some(request) => ask(request, events, interactions).await.ok(),
        None => None,
    };
    let result = result(value, request.as_ref(), response.as_ref());
    // Returning a JSON-RPC error for create_plan invokes Cursor's local fallback,
    // which can turn a refusal into success. Always return a typed outcome.
    session
        .send(&json!({"jsonrpc":"2.0","id":value.get("id"),"result":result}))
        .await
}

fn request(value: &Value) -> Option<InteractionRequest> {
    let params = value.get("params")?;
    let kind = match value.get("method")?.as_str()? {
        "cursor/create_plan" => {
            let plan = params.get("plan")?.as_str()?;
            if plan.trim().is_empty() {
                return None;
            }
            InteractionKind::PlanReview {
                plan: plan.to_owned(),
            }
        }
        "cursor/ask_question" => {
            let raw = params.get("questions")?.as_array()?;
            if raw.is_empty() || raw.len() > 32 {
                return None;
            }
            let mut ids = BTreeSet::new();
            let mut questions = Vec::new();
            for raw in raw {
                let id = raw.get("id")?.as_str()?;
                let prompt = raw.get("prompt")?.as_str()?;
                if id.is_empty() || !ids.insert(id) {
                    return None;
                }
                let options = raw.get("options")?.as_array()?;
                if options.is_empty() || options.len() > 128 {
                    return None;
                }
                let mut option_ids = BTreeSet::new();
                let mut labels = BTreeSet::new();
                let mut choices = Vec::new();
                for option in options {
                    let id = option.get("id")?.as_str()?;
                    let label = option.get("label")?.as_str()?;
                    if id.is_empty()
                        || label.is_empty()
                        || !option_ids.insert(id)
                        || !labels.insert(label)
                    {
                        return None;
                    }
                    choices.push(Choice {
                        label: label.to_owned(),
                        description: String::new(),
                    });
                }
                questions.push(Question {
                    id: id.to_owned(),
                    header: params
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("Cursor asks")
                        .to_owned(),
                    prompt: prompt.to_owned(),
                    options: choices,
                    allow_other: false,
                    secret: false,
                    multi_select: raw
                        .get("allowMultiple")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                });
            }
            InteractionKind::Questions { questions }
        }
        _ => return None,
    };
    Some(InteractionRequest {
        id: InteractionId(value.get("id")?.to_string()),
        kind,
    })
}

fn result(
    value: &Value,
    request: Option<&InteractionRequest>,
    response: Option<&InteractionResponse>,
) -> Value {
    let cancelled = || json!({"outcome":{"outcome":"cancelled"}});
    let (Some(request), Some(response)) = (request, response) else {
        return cancelled();
    };
    if response.id() != &request.id {
        return cancelled();
    }
    match (&request.kind, response) {
        (
            InteractionKind::PlanReview { .. },
            InteractionResponse::PlanReview {
                approved, feedback, ..
            },
        ) => {
            if *approved {
                json!({"outcome":{"outcome":"accepted"}})
            } else {
                json!({"outcome":{"outcome":"rejected","reason":feedback.as_deref().unwrap_or("The user declined this plan.")}})
            }
        }
        (
            InteractionKind::Questions { questions },
            InteractionResponse::Answers { answers, .. },
        ) => {
            if answers
                .keys()
                .any(|id| !questions.iter().any(|question| &question.id == id))
            {
                return cancelled();
            }
            let mut selected = Vec::new();
            for question in questions {
                let Some(picks) = answers.get(&question.id) else {
                    continue;
                };
                if !question.multi_select && picks.len() > 1 {
                    return cancelled();
                }
                let mut ids = BTreeSet::new();
                for label in picks {
                    let id = value
                        .pointer("/params/questions")
                        .and_then(Value::as_array)
                        .and_then(|qs| {
                            qs.iter()
                                .find(|q| q.get("id").and_then(Value::as_str) == Some(&question.id))
                        })
                        .and_then(|q| q.get("options"))
                        .and_then(Value::as_array)
                        .and_then(|options| {
                            options.iter().find(|option| {
                                option.get("label").and_then(Value::as_str) == Some(label)
                            })
                        })
                        .and_then(|option| option.get("id"))
                        .and_then(Value::as_str);
                    let Some(id) = id else {
                        return cancelled();
                    };
                    ids.insert(id);
                }
                if !ids.is_empty() {
                    selected.push(json!({"questionId":question.id,"selectedOptionIds":ids}));
                }
            }
            if selected.is_empty() {
                cancelled()
            } else {
                json!({"outcome":{"outcome":"answered","answers":selected}})
            }
        }
        _ => cancelled(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn questions() -> Value {
        json!({"id":7,"method":"cursor/ask_question","params":{"questions":[
            {"id":"q1","prompt":"Choose","allowMultiple":true,"options":[
                {"id":"native-a","label":"First"},{"id":"native-b","label":"Second"}
            ]}
        ]}})
    }

    #[test]
    fn choice_labels_return_native_ids_and_unknown_answers_are_cancelled() {
        let value = questions();
        let request = request(&value).unwrap();
        let mut response = InteractionResponse::Answers {
            id: request.id.clone(),
            answers: BTreeMap::from([("q1".into(), vec!["Second".into(), "First".into()])]),
        };
        assert_eq!(
            result(&value, Some(&request), Some(&response))["outcome"]["answers"][0]["selectedOptionIds"],
            json!(["native-a", "native-b"])
        );
        if let InteractionResponse::Answers { answers, .. } = &mut response {
            answers.insert("q1".into(), vec!["fabricated".into()]);
        }
        assert_eq!(
            result(&value, Some(&request), Some(&response))["outcome"]["outcome"],
            "cancelled"
        );
    }

    #[test]
    fn malformed_or_unanswered_plan_returns_typed_cancellation() {
        let malformed = json!({"id":7,"method":"cursor/create_plan","params":{"plan":""}});
        assert!(request(&malformed).is_none());
        assert_eq!(
            result(&malformed, None, None),
            json!({"outcome":{"outcome":"cancelled"}})
        );
        let value =
            json!({"id":7,"method":"cursor/create_plan","params":{"plan":"Review this plan"}});
        let request = request(&value).unwrap();
        let wrong = InteractionResponse::PlanReview {
            id: InteractionId("8".into()),
            approved: true,
            feedback: None,
        };
        assert_eq!(
            result(&value, Some(&request), Some(&wrong))["outcome"]["outcome"],
            "cancelled"
        );
        let declined = InteractionResponse::PlanReview {
            id: request.id.clone(),
            approved: false,
            feedback: Some("Need tests".into()),
        };
        assert_eq!(
            result(&value, Some(&request), Some(&declined))["outcome"],
            json!({"outcome":"rejected","reason":"Need tests"})
        );
    }
}
