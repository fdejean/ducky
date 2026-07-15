//! Provider-neutral requests that require a human answer during a live turn.
//!
//! Providers phrase questions and approval prompts differently. This module is
//! the stable vocabulary between their interactive transports and Ducky's UI;
//! it deliberately carries no provider protocol identifiers beyond the opaque
//! request id needed to send a response back to the originating transport.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// An opaque identifier owned by the provider transport.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct InteractionId(pub String);

/// One answerable question. A question may offer choices, permit free-form text,
/// or both; a secret answer is masked by the UI and never copied into a status
/// card or transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub header: String,
    pub prompt: String,
    pub options: Vec<Choice>,
    pub allow_other: bool,
    pub secret: bool,
    /// Whether more than one option may be chosen at once. A single-select
    /// question is answered by one label; a multi-select one collects every
    /// toggled label, so the UI offers checkboxes rather than a lone cursor.
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    pub description: String,
}

/// What the provider is waiting for. Approval requests are distinct from text
/// questions so the UI can keep the safe default focused on denial.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InteractionKind {
    Questions {
        questions: Vec<Question>,
    },
    Approval {
        title: String,
        detail: String,
        allow_session: bool,
    },
    PlanReview {
        plan: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractionRequest {
    pub id: InteractionId,
    pub kind: InteractionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalDecision {
    ApproveOnce,
    ApproveForSession,
    Decline,
    Cancel,
}

/// The one response path out of Ducky's UI. Provider adapters map this back to
/// their own protocol without exposing protocol JSON above the boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InteractionResponse {
    Answers {
        id: InteractionId,
        answers: BTreeMap<String, Vec<String>>,
    },
    Approval {
        id: InteractionId,
        decision: ApprovalDecision,
    },
    PlanReview {
        id: InteractionId,
        approved: bool,
        feedback: Option<String>,
    },
}

impl InteractionResponse {
    pub fn id(&self) -> &InteractionId {
        match self {
            Self::Answers { id, .. } | Self::Approval { id, .. } | Self::PlanReview { id, .. } => {
                id
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_response_keeps_the_provider_request_identity() {
        let id = InteractionId("request-42".into());
        let response = InteractionResponse::Approval {
            id: id.clone(),
            decision: ApprovalDecision::Decline,
        };
        assert_eq!(response.id(), &id);
    }
}
