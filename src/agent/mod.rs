//! What a run *is*, independent of who ran it.
//!
//! A provider narrates itself as a flat stream of lines. [`event`] is the
//! normalized vocabulary that stream is translated into, and [`tree`] folds those
//! events back into the shape they actually describe: a root agent that may
//! delegate to sub-agents, each with its own prose, tool calls, model, and tokens.
//!
//! Nothing here knows which provider it came from, and nothing here draws.

pub mod event;
pub mod interaction;
pub mod tree;
