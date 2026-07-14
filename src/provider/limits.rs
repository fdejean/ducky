//! Telling "out of quota" apart from "broken".
//!
//! A provider that has spent its subscription window does not say so in a field:
//! it exits non-zero and explains itself in prose, differently in each CLI. That
//! prose is the only signal Ducky gets, so this module is the one place it is
//! read, and it reads the failure text the run already produced rather than
//! parsing a provider's JSON a sixth time (see the debt note in AGENTS.md).
//!
//! The bar is deliberately high. A misread here sends a conversation to another
//! provider for a reason that was never true, so a phrase that merely *mentions*
//! limits is not enough: it has to say a limit was reached.

use crate::provider::{AgentOutput, ProviderId};
use chrono::{DateTime, Duration, Utc};

/// A provider that cannot serve this turn because its quota is spent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exhaustion {
    pub provider: ProviderId,
    /// What the provider said, trimmed to the line that said it.
    pub reason: String,
    /// When the provider says it will serve again, if it said.
    pub resets_at: Option<DateTime<Utc>>,
}

impl Exhaustion {
    /// How long to leave the provider alone. A provider that named its reset
    /// time is trusted about it; one that did not gets the configured cooldown,
    /// which is a guess and is meant to be.
    pub fn cooldown_until(&self, fallback: Duration, now: DateTime<Utc>) -> DateTime<Utc> {
        self.resets_at
            .filter(|resets| *resets > now)
            .unwrap_or(now + fallback)
    }
}

/// The phrases that mean a subscription window is spent, across the four CLIs.
/// Each has to assert that a limit *was reached*, not that one exists.
const EXHAUSTED: &[&str] = &[
    "usage limit",
    "rate limit reached",
    "rate limit exceeded",
    "quota exceeded",
    "out of quota",
    "resource_exhausted",
    "insufficient_quota",
    "too many requests",
];

/// Phrases that look like exhaustion but are not: a provider explaining how
/// limits work, or a tool call in the transcript that happens to mention them.
/// Without these, a conversation *about* rate limiting would fail itself over.
const NOT_EXHAUSTED: &[&str] = &["rate limit is", "if you hit", "in case of", "documentation"];

/// Whether this failed run failed because the provider is out of quota.
///
/// Only a failed run is examined. A provider that answered has served the turn,
/// whatever it said along the way — an agent that wrote the words "rate limit
/// exceeded" into a file has not run out of anything.
pub fn exhausted(output: &AgentOutput) -> Option<Exhaustion> {
    if output.success {
        return None;
    }
    let text = output.failure_text();
    let line = text.lines().map(str::trim).find(|line| {
        let line = line.to_ascii_lowercase();
        EXHAUSTED.iter().any(|phrase| line.contains(phrase))
            && !NOT_EXHAUSTED.iter().any(|phrase| line.contains(phrase))
    })?;
    Some(Exhaustion {
        provider: output.provider,
        reason: line.to_owned(),
        resets_at: resets_at(line, Utc::now()),
    })
}

/// The reset time a provider named, in the two shapes they use: a wait of so
/// many minutes or hours, or a unix timestamp. A time Ducky cannot read is
/// simply not read — the fallback cooldown covers it.
fn resets_at(line: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let lower = line.to_ascii_lowercase();
    if let Some(seconds) = after_key(&lower, "retry after")
        .or_else(|| after_key(&lower, "try again in"))
        .or_else(|| after_key(&lower, "resets in"))
    {
        return Some(now + Duration::seconds(seconds));
    }
    // A unix timestamp, as Claude's limit message carries it. Only a value that
    // is already a plausible reset time counts, so a token count or an error
    // code is never mistaken for a clock.
    lower
        .split(|character: char| !character.is_ascii_digit())
        .filter_map(|word| word.parse::<i64>().ok())
        .filter(|value| *value > now.timestamp() && *value < now.timestamp() + 30 * 24 * 3_600)
        .find_map(|value| DateTime::from_timestamp(value, 0))
}

/// Seconds of waiting named after `key`, as either `12m`, `2 hours`, or `90s`.
fn after_key(line: &str, key: &str) -> Option<i64> {
    let rest = line.split_once(key)?.1.trim_start();
    let digits = rest
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    let value = digits.parse::<i64>().ok()?;
    let unit = rest[digits.len()..].trim_start();
    Some(match unit.chars().next() {
        Some('h') => value * 3_600,
        Some('m') => value * 60,
        _ => value,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::AgentEvent;

    fn failed(provider: ProviderId, text: &str) -> AgentOutput {
        AgentOutput {
            provider,
            events: vec![AgentEvent::Stderr(text.to_owned())],
            success: false,
            exit_code: Some(1),
        }
    }

    #[test]
    fn each_cli_says_it_differently_and_all_of_them_are_understood() {
        for (provider, text) in [
            (
                ProviderId::Claude,
                "Claude AI usage limit reached|1784880000",
            ),
            (
                ProviderId::Codex,
                "You've hit your usage limit. Try again in 43 minutes.",
            ),
            (
                ProviderId::Gemini,
                "[API Error: 429 RESOURCE_EXHAUSTED] Quota exceeded for quota metric",
            ),
            (ProviderId::Mistral, "error: 429 Too Many Requests"),
        ] {
            let exhaustion = exhausted(&failed(provider, text))
                .unwrap_or_else(|| panic!("{provider} was not understood to be out of quota"));
            assert_eq!(exhaustion.provider, provider);
        }
    }

    /// The failure that must never be mistaken for exhaustion: an ordinary
    /// crash. Failing this one over would blame a provider that is fine and
    /// spend a second provider's quota on the same broken turn.
    #[test]
    fn an_ordinary_failure_is_not_exhaustion() {
        assert!(exhausted(&failed(ProviderId::Codex, "panicked at src/main.rs")).is_none());
        assert!(
            exhausted(&failed(
                ProviderId::Claude,
                "Note: the rate limit is 50 requests per hour, see the documentation"
            ))
            .is_none(),
            "a provider explaining how limits work has not reached one"
        );
    }

    /// A run that produced an answer has served its turn, whatever words are in
    /// it. Otherwise asking Ducky about rate limiting would fail itself over.
    #[test]
    fn a_successful_run_is_never_exhausted_whatever_it_said() {
        let output = AgentOutput {
            provider: ProviderId::Claude,
            events: vec![AgentEvent::Text(
                "The API returns 429 Too Many Requests when the usage limit reached.".into(),
            )],
            success: true,
            exit_code: Some(0),
        };
        assert!(exhausted(&output).is_none());
    }

    #[test]
    fn a_named_reset_time_is_preferred_over_the_fallback_cooldown() {
        let now = Utc::now();
        let codex = exhausted(&failed(
            ProviderId::Codex,
            "You've hit your usage limit. Try again in 43 minutes.",
        ))
        .unwrap();
        let until = codex.cooldown_until(Duration::minutes(5), now);
        let waited = until.signed_duration_since(now).num_minutes();
        assert!((42..=44).contains(&waited), "waited {waited} minutes");

        let silent = exhausted(&failed(ProviderId::Mistral, "error: too many requests")).unwrap();
        assert_eq!(silent.resets_at, None);
        assert_eq!(
            silent.cooldown_until(Duration::minutes(5), now),
            now + Duration::minutes(5),
            "a provider that named no reset time gets the configured cooldown"
        );
    }
}
