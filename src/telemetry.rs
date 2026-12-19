use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const ATTR_GEN_AI_SYSTEM: &str = "gen_ai.system";
pub const ATTR_GEN_AI_MODEL: &str = "gen_ai.request.model";
pub const ATTR_GEN_AI_INPUT_TOKENS: &str = "gen_ai.usage.input_tokens";
pub const ATTR_GEN_AI_OUTPUT_TOKENS: &str = "gen_ai.usage.output_tokens";
pub const ATTR_SAGE_TRACE_ID: &str = "sage.trace_id";
pub const ATTR_SAGE_AGENT_ID: &str = "sage.agent_id";
pub const ATTR_SAGE_TURN_ID: &str = "sage.turn_id";
pub const ATTR_SAGE_BADGE_SESSION: &str = "sage.badge.session";
pub const ATTR_SAGE_OUTCOME: &str = "sage.outcome";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpanEvent {
    pub name: String,
    pub at: i64,
    pub attrs: BTreeMap<String, String>,
}

/// Replace every non-empty secret occurrence in `input` with `[REDACTED]`.
pub fn scrub_text(input: &str, secrets: &[&str]) -> String {
    let mut out = input.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    out
}

/// Recursively redact secrets from all string values (including values nested
/// inside objects and arrays) of a JSON document. Object keys are left intact.
pub fn scrub_json(value: &mut serde_json::Value, secrets: &[&str]) {
    match value {
        serde_json::Value::String(text) => {
            let scrubbed = scrub_text(text, secrets);
            *text = scrubbed;
        }
        serde_json::Value::Array(items) => {
            for item in items {
                scrub_json(item, secrets);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values_mut() {
                scrub_json(item, secrets);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TurnIds<'a> {
    pub trace_id: &'a str,
    pub agent_id: &'a str,
    pub turn_id: &'a str,
    pub badge_session: Option<&'a str>,
    pub outcome: &'a str,
}

pub fn build_turn_span(ids: TurnIds<'_>, at: i64) -> SpanEvent {
    let mut attrs = BTreeMap::new();
    attrs.insert(ATTR_SAGE_TRACE_ID.to_owned(), ids.trace_id.to_owned());
    attrs.insert(ATTR_SAGE_AGENT_ID.to_owned(), ids.agent_id.to_owned());
    attrs.insert(ATTR_SAGE_TURN_ID.to_owned(), ids.turn_id.to_owned());
    if let Some(session) = ids.badge_session {
        attrs.insert(ATTR_SAGE_BADGE_SESSION.to_owned(), session.to_owned());
    }
    attrs.insert(ATTR_SAGE_OUTCOME.to_owned(), ids.outcome.to_owned());
    SpanEvent {
        name: "sage.turn".to_owned(),
        at,
        attrs,
    }
}

/// Parameters for [`build_gen_ai_span`].
#[derive(Debug, Clone, Copy)]
pub struct GenAiSpanParams<'a> {
    pub trace_id: &'a str,
    pub agent_id: &'a str,
    pub turn_id: &'a str,
    pub system: &'a str,
    pub model: &'a str,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub badge_session: Option<&'a str>,
    pub outcome: &'a str,
    pub secrets: &'a [&'a str],
}

/// Build a `gen_ai` / `sage` span event, sanitizing every string attribute
/// against `params.secrets` before it is emitted.
pub fn build_gen_ai_span(params: GenAiSpanParams<'_>, at: i64) -> SpanEvent {
    let secrets = params.secrets;
    let mut attrs = BTreeMap::new();
    attrs.insert(
        ATTR_GEN_AI_SYSTEM.to_owned(),
        scrub_text(params.system, secrets),
    );
    attrs.insert(
        ATTR_GEN_AI_MODEL.to_owned(),
        scrub_text(params.model, secrets),
    );
    attrs.insert(
        ATTR_GEN_AI_INPUT_TOKENS.to_owned(),
        params.input_tokens.to_string(),
    );
    attrs.insert(
        ATTR_GEN_AI_OUTPUT_TOKENS.to_owned(),
        params.output_tokens.to_string(),
    );
    attrs.insert(
        ATTR_SAGE_TRACE_ID.to_owned(),
        scrub_text(params.trace_id, secrets),
    );
    attrs.insert(
        ATTR_SAGE_AGENT_ID.to_owned(),
        scrub_text(params.agent_id, secrets),
    );
    attrs.insert(
        ATTR_SAGE_TURN_ID.to_owned(),
        scrub_text(params.turn_id, secrets),
    );
    if let Some(session) = params.badge_session {
        attrs.insert(
            ATTR_SAGE_BADGE_SESSION.to_owned(),
            scrub_text(session, secrets),
        );
    }
    attrs.insert(
        ATTR_SAGE_OUTCOME.to_owned(),
        scrub_text(params.outcome, secrets),
    );
    SpanEvent {
        name: "gen_ai.request".to_owned(),
        at,
        attrs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr<'a>(span: &'a SpanEvent, key: &str) -> &'a str {
        match span.attrs.get(key) {
            Some(value) => value,
            None => panic!("missing attribute: {key}"),
        }
    }

    fn trace_ids(badge_session: Option<&str>) -> TurnIds<'_> {
        TurnIds {
            trace_id: "trace-1",
            agent_id: "agent-1",
            turn_id: "turn-1",
            badge_session,
            outcome: "ok",
        }
    }

    #[test]
    fn constants_have_expected_names() {
        assert_eq!(ATTR_GEN_AI_SYSTEM, "gen_ai.system");
        assert_eq!(ATTR_GEN_AI_MODEL, "gen_ai.request.model");
        assert_eq!(ATTR_GEN_AI_INPUT_TOKENS, "gen_ai.usage.input_tokens");
        assert_eq!(ATTR_GEN_AI_OUTPUT_TOKENS, "gen_ai.usage.output_tokens");
        assert_eq!(ATTR_SAGE_TRACE_ID, "sage.trace_id");
        assert_eq!(ATTR_SAGE_AGENT_ID, "sage.agent_id");
        assert_eq!(ATTR_SAGE_TURN_ID, "sage.turn_id");
        assert_eq!(ATTR_SAGE_BADGE_SESSION, "sage.badge.session");
        assert_eq!(ATTR_SAGE_OUTCOME, "sage.outcome");
    }

    #[test]
    fn build_turn_span_sets_all_sage_attributes() {
        let span = build_turn_span(trace_ids(Some("badge-1")), 42);

        assert_eq!(span.name, "sage.turn");
        assert_eq!(span.at, 42);
        assert_eq!(attr(&span, ATTR_SAGE_TRACE_ID), "trace-1");
        assert_eq!(attr(&span, ATTR_SAGE_AGENT_ID), "agent-1");
        assert_eq!(attr(&span, ATTR_SAGE_TURN_ID), "turn-1");
        assert_eq!(attr(&span, ATTR_SAGE_BADGE_SESSION), "badge-1");
        assert_eq!(attr(&span, ATTR_SAGE_OUTCOME), "ok");
    }

    #[test]
    fn build_turn_span_omits_optional_badge_session() {
        let span = build_turn_span(trace_ids(None), 42);

        assert!(!span.attrs.contains_key(ATTR_SAGE_BADGE_SESSION));
        assert_eq!(span.attrs.len(), 4);
    }

    #[test]
    fn build_gen_ai_span_sets_all_attributes() {
        let span = build_gen_ai_span(
            GenAiSpanParams {
                trace_id: "trace-1",
                agent_id: "agent-1",
                turn_id: "turn-1",
                system: "openai",
                model: "gpt-4o",
                input_tokens: 120,
                output_tokens: 30,
                badge_session: Some("badge-1"),
                outcome: "ok",
                secrets: &[],
            },
            99,
        );

        assert_eq!(span.name, "gen_ai.request");
        assert_eq!(span.at, 99);
        assert_eq!(attr(&span, ATTR_GEN_AI_SYSTEM), "openai");
        assert_eq!(attr(&span, ATTR_GEN_AI_MODEL), "gpt-4o");
        assert_eq!(attr(&span, ATTR_GEN_AI_INPUT_TOKENS), "120");
        assert_eq!(attr(&span, ATTR_GEN_AI_OUTPUT_TOKENS), "30");
        assert_eq!(attr(&span, ATTR_SAGE_TRACE_ID), "trace-1");
        assert_eq!(attr(&span, ATTR_SAGE_AGENT_ID), "agent-1");
        assert_eq!(attr(&span, ATTR_SAGE_TURN_ID), "turn-1");
        assert_eq!(attr(&span, ATTR_SAGE_BADGE_SESSION), "badge-1");
        assert_eq!(attr(&span, ATTR_SAGE_OUTCOME), "ok");
    }

    #[test]
    fn build_gen_ai_span_omits_optional_badge_session() {
        let span = build_gen_ai_span(
            GenAiSpanParams {
                trace_id: "trace-1",
                agent_id: "agent-1",
                turn_id: "turn-1",
                system: "openai",
                model: "gpt-4o",
                input_tokens: 1,
                output_tokens: 2,
                badge_session: None,
                outcome: "ok",
                secrets: &[],
            },
            0,
        );

        assert!(!span.attrs.contains_key(ATTR_SAGE_BADGE_SESSION));
        assert_eq!(span.attrs.len(), 8);
    }

    #[test]
    fn build_gen_ai_span_scrubs_secret_strings() {
        let span = build_gen_ai_span(
            GenAiSpanParams {
                trace_id: "trace-secret",
                agent_id: "agent-secret",
                turn_id: "turn-secret",
                system: "system-secret",
                model: "model-secret",
                input_tokens: 10,
                output_tokens: 20,
                badge_session: Some("badge-secret"),
                outcome: "outcome-secret",
                secrets: &["secret"],
            },
            7,
        );

        assert_eq!(attr(&span, ATTR_GEN_AI_SYSTEM), "system-[REDACTED]");
        assert_eq!(attr(&span, ATTR_GEN_AI_MODEL), "model-[REDACTED]");
        assert_eq!(attr(&span, ATTR_GEN_AI_INPUT_TOKENS), "10");
        assert_eq!(attr(&span, ATTR_GEN_AI_OUTPUT_TOKENS), "20");
        assert_eq!(attr(&span, ATTR_SAGE_TRACE_ID), "trace-[REDACTED]");
        assert_eq!(attr(&span, ATTR_SAGE_AGENT_ID), "agent-[REDACTED]");
        assert_eq!(attr(&span, ATTR_SAGE_TURN_ID), "turn-[REDACTED]");
        assert_eq!(attr(&span, ATTR_SAGE_BADGE_SESSION), "badge-[REDACTED]");
        assert_eq!(attr(&span, ATTR_SAGE_OUTCOME), "outcome-[REDACTED]");
    }

    #[test]
    fn scrub_text_redacts_every_occurrence() {
        assert_eq!(
            scrub_text("token token", &["token"]),
            "[REDACTED] [REDACTED]"
        );
        assert_eq!(scrub_text("safe", &["token"]), "safe");
    }

    #[test]
    fn scrub_text_handles_empty_secret_slices() {
        assert_eq!(scrub_text("unchanged", &[]), "unchanged");
        assert_eq!(scrub_text("unchanged", &[""]), "unchanged");
    }

    #[test]
    fn scrub_json_redacts_nested_strings() {
        let mut value = serde_json::json!({
            "top": "bearer token",
            "nested": {
                "inner": ["token", 5, {"deep": "token-token"}],
                "flag": true,
                "none": null,
            },
            "count": 3,
        });

        scrub_json(&mut value, &["token"]);

        assert_eq!(
            value,
            serde_json::json!({
                "top": "bearer [REDACTED]",
                "nested": {
                    "inner": ["[REDACTED]", 5, {"deep": "[REDACTED]-[REDACTED]"}],
                    "flag": true,
                    "none": null,
                },
                "count": 3,
            })
        );
    }

    #[test]
    fn scrub_json_handles_empty_secret_slices() {
        let mut value = serde_json::json!({"text": "unchanged", "list": ["still unchanged"]});

        scrub_json(&mut value, &[]);
        scrub_json(&mut value, &[""]);

        assert_eq!(
            value,
            serde_json::json!({"text": "unchanged", "list": ["still unchanged"]})
        );
    }
}
