//! The diff viewer: what a conversation changed, and where.
//!
//! Sourced from the providers' own reports rather than from git — see
//! [`crate::agent::event::FileChange`]. That has a cost the viewer has to carry
//! honestly: Codex hands over a real unified diff, Claude hands over a fragment
//! with no idea where it landed, and Vibe reports nothing at all yet.
//! A file whose position was never reported is drawn without a gutter rather
//! than with numbers Ducky worked out for itself.

mod draw;
pub(crate) mod model;
pub(crate) mod state;
