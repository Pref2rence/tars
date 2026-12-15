//! Unit tests for [`WireSessionUsage`] serialization and prompt-anchor round-trips.

use super::*;
use tars_execution::usage::{
    CallCounts, CallUsage, LastCall, PurposeUsage, SessionUsage, UsagePurpose, UsageTotals,
    from_unix_millis,
};

#[test]
fn wire_round_trip_of_usage_preserves_none_cache_options_and_restores_totals() {
    let usage = SessionUsage {
        conversation: PurposeUsage {
            calls: CallCounts {
                succeeded: 3,
                failed: 1,
                unreported: 1,
            },
            tokens: UsageTotals {
                input_tokens: 150,
                output_tokens: 45,
                cache_read_tokens: 20,
                cache_read_unreported: 1,
                cache_read_reported_prompt_tokens: 120,
                cache_write_tokens: 10,
                cache_write_unreported: 2,
                reasoning_tokens: 8,
                reasoning_unreported: 0,
            },
        },
        compaction: PurposeUsage {
            calls: CallCounts {
                succeeded: 1,
                failed: 0,
                unreported: 0,
            },
            tokens: UsageTotals {
                input_tokens: 50,
                output_tokens: 15,
                cache_read_tokens: 0,
                cache_read_unreported: 0,
                cache_read_reported_prompt_tokens: 0,
                cache_write_tokens: 0,
                cache_write_unreported: 0,
                reasoning_tokens: 0,
                reasoning_unreported: 1,
            },
        },
        input_rounds: 2,
        last_call: Some(LastCall {
            purpose: UsagePurpose::Conversation,
            usage: Some(CallUsage {
                input_tokens: 100,
                cache_read_tokens: None,
                cache_write_tokens: None,
                output_tokens: 25,
                reasoning_tokens: None,
            }),
            timestamp: from_unix_millis(1_700_000_000_123).unwrap(),
        }),
    };

    let wire = WireSessionUsage::from_session_usage(&usage);
    let serialized = serde_json::to_string(&wire).unwrap();

    // None cache and reasoning fields serialize as null
    assert!(serialized.contains(r#""cache_read_tokens":null"#));
    assert!(serialized.contains(r#""cache_write_tokens":null"#));
    assert!(serialized.contains(r#""reasoning_tokens":null"#));
    assert!(serialized.contains(r#""timestamp_ms":1700000000123"#));

    let decoded: WireSessionUsage = serde_json::from_str(&serialized).unwrap();
    assert_eq!(wire, decoded);

    let restored = decoded.to_session_usage();
    assert_eq!(usage, restored);
}

#[test]
fn unknown_field_inside_usage_is_rejected() {
    let json_with_unknown = serde_json::json!({
        "conversation": {
            "calls": { "succeeded": 1, "failed": 0, "unreported": 0 },
            "tokens": {
                "input_tokens": 10,
                "output_tokens": 5,
                "cache_read_tokens": 0,
                "cache_read_unreported": 0,
                "cache_read_reported_prompt_tokens": 0,
                "cache_write_tokens": 0,
                "cache_write_unreported": 0,
                "reasoning_tokens": 0,
                "reasoning_unreported": 0
            }
        },
        "compaction": {
            "calls": { "succeeded": 0, "failed": 0, "unreported": 0 },
            "tokens": {
                "input_tokens": 0,
                "output_tokens": 0,
                "cache_read_tokens": 0,
                "cache_read_unreported": 0,
                "cache_read_reported_prompt_tokens": 0,
                "cache_write_tokens": 0,
                "cache_write_unreported": 0,
                "reasoning_tokens": 0,
                "reasoning_unreported": 0
            }
        },
        "input_rounds": 1,
        "extra_field": "disallowed"
    });
    let result: Result<WireSessionUsage, _> = serde_json::from_value(json_with_unknown);
    assert!(result.is_err());
}

#[test]
fn wire_session_usage_persists_prompt_anchor_and_defaults_missing_field_for_legacy_json() {
    let anchor = tars_context::compact::estimate::PromptUsageAnchor {
        prompt_tokens: 180_765,
        prepared_bytes: 1_460_000,
    };
    let wire =
        WireSessionUsage::from_session_usage_with_anchor(&SessionUsage::default(), Some(anchor));
    assert!(!wire.is_empty());
    let json = serde_json::to_string(&wire).unwrap();
    assert!(json.contains(r#""prompt_anchor""#));
    let decoded: WireSessionUsage = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.prompt_anchor(), Some(anchor));

    // Legacy usage_json without `prompt_anchor` decodes cleanly to None.
    let legacy_json = r#"{"conversation":{"calls":{"succeeded":1,"failed":0,"unreported":0},"tokens":{"input_tokens":10,"output_tokens":5,"cache_read_tokens":0,"cache_read_unreported":1,"cache_read_reported_prompt_tokens":0,"cache_write_tokens":0,"cache_write_unreported":1,"reasoning_tokens":0,"reasoning_unreported":1}},"compaction":{"calls":{"succeeded":0,"failed":0,"unreported":0},"tokens":{"input_tokens":0,"output_tokens":0,"cache_read_tokens":0,"cache_read_unreported":0,"cache_read_reported_prompt_tokens":0,"cache_write_tokens":0,"cache_write_unreported":0,"reasoning_tokens":0,"reasoning_unreported":0}},"input_rounds":1}"#;
    let legacy: WireSessionUsage = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(legacy.prompt_anchor(), None);
}
