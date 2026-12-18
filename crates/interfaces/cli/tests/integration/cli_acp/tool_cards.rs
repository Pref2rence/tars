use super::*;

fn command_fixture(args: Value, count: usize) -> Fixture {
    Fixture::with_responses(
        PROVIDER,
        (0..count)
            .flat_map(|i| {
                [
                    tools::tool(PROVIDER, "run_command", args.clone(), &format!("c{i}")),
                    tools::answer(PROVIDER),
                ]
            })
            .collect(),
    )
}

fn command_request(e: &Editor, options: &[&str]) -> Value {
    let mut declared = Value::Null;
    loop {
        let f = e.read();
        let p = &f["params"];
        if f["method"] == "session/request_permission" {
            assert!(declared.is_string());
            assert_eq!(p["toolCall"]["toolCallId"], declared);
            assert_eq!(p["toolCall"]["kind"], "execute");
            let opts = p["options"].as_array().unwrap();
            assert_eq!(
                opts.iter()
                    .map(|o| o["optionId"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                options
            );
            for opt in opts {
                assert_eq!(
                    opt["kind"],
                    match opt["optionId"].as_str().unwrap() {
                        "once" => "allow_once",
                        "deny" => "reject_once",
                        _ => "allow_always",
                    }
                );
            }
            return f;
        }
        assert_eq!(f["method"], "session/update", "{f}");
        let u = &p["update"];
        if u["sessionUpdate"] == "tool_call" {
            assert!(u.get("status").is_none_or(|s| s == "pending"));
            assert_eq!(u["kind"], "execute");
            declared = u["toolCallId"].clone();
        }
    }
}

#[test]
fn command_prefix_lifetime_matches_the_selected_option() {
    if tars_sandbox::Sandbox::open().is_err() {
        return;
    }
    for choice in ["session", "workspace"] {
        let f = command_fixture(json!({"command":"echo scoped"}), 3);
        let mut e = Editor::configured(&f, "run_command", "1");
        let sid = e.new_session();
        e.prompt(3, &sid);
        let rpc = command_request(&e, &["once", "session", "workspace", "deny"]);
        assert_eq!(
            rpc["params"]["toolCall"]["rawInput"]["outside_sandbox"],
            false
        );
        e.send(
            json!({"id":rpc["id"],"result":{"outcome":{"outcome":"selected","optionId":choice}}}),
        );
        for id in [3, 4] {
            if id == 4 {
                e.prompt(id, &sid);
            }
            let updates = e.finish(id, "end_turn");
            assert!(
                updates.iter().any(|u| u["status"] == "completed"),
                "{updates:?}"
            );
        }
        let path = e.temp.path().join(".tars/permissions.toml");
        assert_eq!(path.exists(), choice == "workspace");
        if choice == "workspace" {
            assert!(std::fs::read_to_string(path).unwrap().contains("scoped"));
        }
        e.close();
        let mut reopened = Editor::in_store(&f, "run_command", "1", &[], e.temp.clone());
        reopened.load(&sid);
        reopened.prompt(5, &sid);
        let status = if choice == "session" {
            let rpc = command_request(&reopened, &["once", "session", "workspace", "deny"]);
            reopened.send(json!({"id":rpc["id"],"result":{"outcome":{"outcome":"selected","optionId":"deny"}}}));
            "failed"
        } else {
            "completed"
        };
        let updates = reopened.finish(5, "end_turn");
        assert!(updates.iter().any(|u| u["status"] == status), "{updates:?}");
        reopened.close();
    }
}

#[test]
fn untrusted_rules_and_cancelled_outside_commands_fail_closed() {
    if tars_sandbox::Sandbox::open().is_err() {
        return;
    }
    for choice in ["workspace", "cancelled", "disconnect"] {
        let f = command_fixture(
            json!({"command":"touch marker","outside_sandbox":true,"justification":"scope test"}),
            1,
        );
        let mut e = Editor::configured(&f, "run_command", "1");
        let rules = e.temp.path().join(".tars/permissions.toml");
        std::fs::create_dir_all(rules.parent().unwrap()).unwrap();
        let initial = "version = 1\n[[command]]\nprefix = [\"pwd\"]\ndecision = \"allow\"\n";
        std::fs::write(&rules, initial).unwrap();
        let sid = e.new_session();
        e.prompt(3, &sid);
        let rpc = command_request(&e, &["once", "session", "deny"]);
        let call = &rpc["params"]["toolCall"];
        assert_eq!(call["rawInput"]["outside_sandbox"], true);
        assert!(call["title"].as_str().unwrap().contains("outside sandbox"));
        assert!(
            rpc["params"]["options"][1]["name"]
                .as_str()
                .unwrap()
                .contains("outside sandbox")
        );
        let body = call["content"][0]["content"]["text"].as_str().unwrap();
        for part in ["NOT in the sandbox", "scope test", "touch marker"] {
            assert!(body.contains(part));
        }
        if choice != "disconnect" {
            let outcome = if choice == "cancelled" {
                json!({"outcome":"cancelled"})
            } else {
                json!({"outcome":"selected","optionId":choice})
            };
            e.send(json!({"id":rpc["id"],"result":{"outcome":outcome}}));
            assert!(
                e.finish(3, "end_turn")
                    .iter()
                    .any(|u| u["status"] == "failed")
            );
        }
        e.close();
        assert!(!e.temp.path().join("marker").exists());
        assert_eq!(std::fs::read_to_string(rules).unwrap(), initial);
    }
}

#[test]
fn concurrent_tool_cards_keep_distinct_ids_kinds_and_terminal_states() {
    if tars_sandbox::Sandbox::open().is_err() {
        return;
    }
    // Malformed calls exercise rejection even for unavailable optional tools.
    let cases = [
        ("list_directory", "read"),
        ("read_file", "read"),
        ("find_files", "search"),
        ("search_text", "search"),
        ("write_file", "edit"),
        ("edit_file", "edit"),
        ("run_command", "execute"),
        ("run_code", "execute"),
        ("web_search", "fetch"),
        ("recall", "search"),
        ("load_skill", "read"),
        ("read_command_output", "read"),
        ("stop_command", "execute"),
        ("ask_user", "other"),
        ("spawn_agent", "other"),
        ("read_agent", "other"),
        ("message_agent", "other"),
        ("cancel_agent", "other"),
    ];
    let calls: Vec<_> = cases
        .iter()
        .map(|(name, _)| (*name, *name, json!({"invalid":true}).to_string()))
        .collect();
    let f = Fixture::with_responses(
        PROVIDER,
        calls
            .chunks(6)
            .flat_map(|batch| [tools::chat_tool_calls_sse(batch), tools::answer(PROVIDER)])
            .collect(),
    );
    let mut e = Editor::configured(
        &f,
        "list_directory,read_file,find_files,search_text,write_file,edit_file,run_command",
        "1",
    );
    let sid = e.new_session();
    let mut ids = std::collections::HashSet::new();
    for (i, batch) in cases.chunks(6).enumerate() {
        let id = 3 + i as i32;
        e.prompt(id, &sid);
        let updates = e.finish(id, "end_turn");
        for (name, kind) in batch {
            let card = updates
                .iter()
                .find(|u| u["sessionUpdate"] == "tool_call" && u["name"] == *name)
                .unwrap_or_else(|| panic!("{name}: {updates:?}"));
            assert_eq!(
                card.get("kind").map_or("other", |v| v.as_str().unwrap()),
                *kind
            );
            assert!(card.get("status").is_none_or(|s| s == "pending"));
            assert!(ids.insert(card["toolCallId"].as_str().unwrap().to_owned()));
            let ends: Vec<_> = updates
                .iter()
                .filter(|u| {
                    u["toolCallId"] == card["toolCallId"]
                        && (u["status"] == "failed" || u["status"] == "completed")
                })
                .collect();
            assert_eq!(ends.len(), 1, "{name}: {updates:?}");
            assert_eq!(ends[0]["status"], "failed", "{name}: {updates:?}");
        }
    }
    e.close();
}

#[test]
fn command_timeout_closes_the_running_card_once() {
    if tars_sandbox::Sandbox::open().is_err() {
        return;
    }
    let f = command_fixture(json!({"command":"sleep 10","timeout_secs":1}), 1);
    let mut e = Editor::configured(&f, "run_command", "1");
    let sid = e.new_session();
    e.prompt(3, &sid);
    let rpc = command_request(&e, &["once", "session", "workspace", "deny"]);
    e.send(json!({"id":rpc["id"],"result":{"outcome":{"outcome":"selected","optionId":"once"}}}));
    let updates = e.finish(3, "end_turn");
    let states: Vec<_> = updates
        .iter()
        .filter(|u| u["toolCallId"] == rpc["params"]["toolCall"]["toolCallId"])
        .filter_map(|u| u["status"].as_str())
        .collect();
    assert_eq!(states, ["in_progress", "failed"], "{updates:?}");
    assert!(
        updates
            .iter()
            .any(|u| u["title"] == "run_command: TimedOut"),
        "{updates:?}"
    );
    e.close();
}

#[test]
fn child_approval_tracks_its_own_card_before_parent_settlement() {
    // Parent continuation and child invocation may arrive in either order.
    let f = Fixture::with_responder(PROVIDER, 5, false, |req| {
        let messages = req["messages"].as_array().unwrap();
        if messages.iter().any(|m| m["role"] == "tool") {
            tools::answer(PROVIDER)
        } else if messages.last().unwrap()["content"]
            .as_str()
            .is_some_and(|s| s.contains("child task"))
        {
            write()
        } else {
            tools::tool(
                PROVIDER,
                "spawn_agent",
                json!({"agent":"general","prompt":"child task"}),
                "spawn",
            )
        }
    });
    let mut e = Editor::start(&f);
    let sid = e.new_session();
    e.prompt(3, &sid);
    let mut updates = Vec::new();
    let mut child = Value::Null;
    let mut parent = Value::Null;
    loop {
        let frame = e.read();
        let p = &frame["params"];
        if frame["method"] == "session/request_permission" {
            assert!(child.is_string());
            assert_eq!(p["toolCall"]["toolCallId"], child);
            assert!(p["toolCall"]["title"].as_str().unwrap().starts_with('['));
            e.send(json!({"id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":"deny"}}}));
            break;
        }
        assert_eq!(frame["method"], "session/update", "{frame} {updates:?}");
        let u = &p["update"];
        if u["sessionUpdate"] == "tool_call" {
            match u["name"].as_str().unwrap() {
                "spawn_agent" => parent = u["toolCallId"].clone(),
                "write_file" => child = u["toolCallId"].clone(),
                _ => panic!("{u}"),
            }
        }
        updates.push(u.clone());
    }
    updates.extend(e.finish(3, "end_turn"));
    assert_ne!(child, parent);
    for (id, state) in [(parent, "completed"), (child, "failed")] {
        assert_eq!(
            updates
                .iter()
                .filter(|u| u["toolCallId"] == id && u["status"] == state)
                .count(),
            1,
            "{updates:?}"
        );
    }
    assert!(!e.temp.path().join("out.txt").exists());
    e.close();
}
