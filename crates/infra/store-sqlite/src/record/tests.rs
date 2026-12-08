//! Format validation and unit tests for [`SavedSessionRecord`] and [`WireSessionUsage`].

use super::*;
use tars_execution::usage::{
    CallCounts, CallUsage, LastCall, PurposeUsage, SessionUsage, UsagePurpose, UsageTotals,
    from_unix_millis, unix_millis,
};

#[test]
fn legacy_format_is_rejected_before_decoding_permission_fields() {
    let bytes = br#"{"format":"tars-session-v1","definition":{"tools":["execute_command"]}}"#;
    assert!(
        matches!(super::decode(bytes, "unused"), Err(super::StoreError::UnsupportedFormat(format)) if format == "tars-session-v1")
    );
}

#[test]
fn legacy_v2_format_is_rejected_with_unsupported_format() {
    let bytes = br#"{"format":"tars-session-v2","definition":{"tools":["execute_command"]}}"#;
    let result = super::decode(bytes, "unused");
    match result {
        Err(super::StoreError::UnsupportedFormat(format)) => {
            assert_eq!(format, "tars-session-v2");
        }
        other => panic!("expected UnsupportedFormat for v2, got {other:?}"),
    }
    let err = super::StoreError::UnsupportedFormat("tars-session-v2".into());
    let msg = err.to_string();
    assert!(msg.contains("expected tars-session-v2.4"));
    assert!(msg.contains("tars session export-materials"));
}

#[test]
fn legacy_v2_1_format_is_rejected_with_unsupported_format() {
    let bytes = br#"{"format":"tars-session-v2.1","definition":{"tools":["execute_command"]}}"#;
    let result = super::decode(bytes, "unused");
    match result {
        Err(super::StoreError::UnsupportedFormat(format)) => {
            assert_eq!(format, "tars-session-v2.1");
        }
        other => panic!("expected UnsupportedFormat for v2.1, got {other:?}"),
    }
    let err = super::StoreError::UnsupportedFormat("tars-session-v2.1".into());
    let msg = err.to_string();
    assert!(msg.contains("expected tars-session-v2.4"));
    assert!(msg.contains("tars-session-v2.1"));
    assert!(msg.contains("tars session export-materials"));
}

#[test]
fn legacy_v2_2_format_is_rejected_with_unsupported_format() {
    let bytes = br#"{"format":"tars-session-v2.2","definition":{"tools":["execute_command"]}}"#;
    let result = super::decode(bytes, "unused");
    match result {
        Err(super::StoreError::UnsupportedFormat(format)) => {
            assert_eq!(format, "tars-session-v2.2");
        }
        other => panic!("expected UnsupportedFormat for v2.2, got {other:?}"),
    }
    let err = super::StoreError::UnsupportedFormat("tars-session-v2.2".into());
    let msg = err.to_string();
    assert!(msg.contains("expected tars-session-v2.4"));
    assert!(msg.contains("tars-session-v2.2"));
    assert!(msg.contains("tars session export-materials"));
}

#[test]
fn legacy_v2_3_format_is_rejected_with_unsupported_format() {
    let bytes = br#"{"format":"tars-session-v2.3","definition":{"tools":["execute_command"]}}"#;
    let result = super::decode(bytes, "unused");
    match result {
        Err(super::StoreError::UnsupportedFormat(format)) => {
            assert_eq!(format, "tars-session-v2.3");
        }
        other => panic!("expected UnsupportedFormat for v2.3, got {other:?}"),
    }
    let err = super::StoreError::UnsupportedFormat("tars-session-v2.3".into());
    let msg = err.to_string();
    assert!(msg.contains("expected tars-session-v2.4"));
    assert!(msg.contains("tars-session-v2.3"));
    assert!(msg.contains("tars session export-materials"));
}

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
fn record_without_usage_decodes_as_zero_totals() {
    let id = Uuid::now_v7().to_string();
    let commit = Uuid::now_v7().to_string();
    let raw = format!(
        r#"{{"format":"tars-session-v2.4","conversation_id":"{id}","revision":1,"last_commit_id":"{commit}","updated_at_ms":1000,"definition":{{"provider":"openai-chat","model":"legacy-model","endpoint":null,"credential":{{"environment":"PATH"}},"work_timeout_secs":null,"retained_work_capacity":16,"max_model_rounds":8,"max_tool_calls":0,"workspace_root":null,"tools":[],"tool_limits":{{"max_concurrent_operations":4,"call_timeout_secs":10,"max_output_bytes":65536,"max_directory_entries":200,"max_file_scan_bytes":2097152,"max_search_files":1000,"max_search_depth":32,"max_search_scan_bytes":8388608,"max_search_matches":200}}}},"context":{{"blocks":[]}}}}"#
    );
    let record = super::decode(raw.as_bytes(), &id).unwrap();
    assert_eq!(record.usage, None);
    assert_eq!(record.session_usage(), SessionUsage::default());
}

#[test]
fn an_out_of_range_last_call_time_never_panics() {
    let id = Uuid::now_v7().to_string();
    let commit = Uuid::now_v7().to_string();
    let mut value: serde_json::Value = serde_json::from_str(&format!(
        r#"{{"format":"tars-session-v2.4","conversation_id":"{id}","revision":1,"last_commit_id":"{commit}","updated_at_ms":1000,"definition":{{"provider":"openai-chat","model":"m","endpoint":null,"credential":{{"environment":"KEY"}},"work_timeout_secs":null,"retained_work_capacity":16,"max_model_rounds":8,"max_tool_calls":0,"workspace_root":null,"tools":[],"tool_limits":{{"max_concurrent_operations":4,"call_timeout_secs":10,"max_output_bytes":65536,"max_directory_entries":200,"max_file_scan_bytes":2097152,"max_search_files":1000,"max_search_depth":32,"max_search_scan_bytes":8388608,"max_search_matches":200}}}},"context":{{"blocks":[]}}}}"#
    ))
    .unwrap();
    let mut usage = serde_json::to_value(WireSessionUsage::from_session_usage(
        &SessionUsage::default(),
    ))
    .unwrap();
    usage["last_call"] = serde_json::json!({
        "purpose": "conversation",
        "usage": null,
        "timestamp_ms": u64::MAX,
    });
    value["usage"] = usage;
    let bytes = serde_json::to_vec(&value).unwrap();
    // Platforms that can hold the time read it; the others reject the
    // record. Neither may panic.
    match super::decode(&bytes, &id) {
        Ok(record) => {
            let last = record.session_usage().last_call.unwrap();
            assert_eq!(unix_millis(last.timestamp), u64::MAX);
        }
        Err(error) => assert!(matches!(error, StoreError::InvalidUsage(_)), "{error:?}"),
    }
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
