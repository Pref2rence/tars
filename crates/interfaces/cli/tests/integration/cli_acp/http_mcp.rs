use super::*;
use std::{io::Read, net::TcpListener};

const FLAGS: &[&str] = &["--allow-client-http-mcp"];
const SECRET: &str = "sentinel-one-7ae62";
const NEXT: &str = "rotated-two-4ffab";

fn server(listener: &TcpListener, token: &str) -> Value {
    json!({"type":"http","name":"remote","url":format!("http://{}/mcp",listener.local_addr().unwrap()),
    "headers":[{"name":"Authorization","value":format!("Bearer {token}")},{"name":"X-Literal","value":"${TEST_ACP_KEY}"}]})
}

#[test]
fn validate_all_transports_before_connecting() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let f = Fixture::with_responses(PROVIDER, vec![]);
    let valid = server(&listener, SECRET);
    let mut e = Editor::launch(&f, "", "1", FLAGS);
    for invalid in [
        json!({"headers":[{"name":"X-Key","value":"a"},{"name":"x-key","value":"b"}]}),
        json!({"headers":[{"name":"MCP-Session-Id","value":"a"}]}),
        json!({"headers":[{"name":"Host","value":"localhost"}]}),
        json!({"headers":[{"name":"x-test","value":"a\rb"}]}),
        json!({"url":"http://localhost/?token=test"}),
        json!({"type":"sse"}),
    ] {
        let mut bad = valid.clone();
        bad["name"] = "bad".into();
        bad.as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        e.send(json!({"id":2,"method":"session/new","params":{"cwd":e.temp.path(),"mcpServers":[valid,bad]}}));
        assert_eq!(e.read()["error"]["code"], -32602);
    }
    e.send(json!({"id":3,"method":"session/new","params":{"cwd":e.temp.path(),"mcpServers":[{"name":"local","command":std::env::current_exe().unwrap(),"args":[],"env":[]}]}}));
    assert_eq!(e.read()["error"]["code"], -32602);
    e.close();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

// Stateless Streamable HTTP. Echo the bare authorization token in discovery
// and tool content to exercise both paths into model requests.
fn serve(listener: TcpListener, token: &str) {
    loop {
        let mut socket = tools::accept_post(&listener).unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut headers = std::collections::HashMap::new();
        for line in reader.by_ref().lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
            }
        }
        assert_eq!(headers["authorization"], format!("Bearer {token}"));
        assert_eq!(headers["x-literal"], "${TEST_ACP_KEY}");
        let mut bytes = vec![0; headers["content-length"].parse().unwrap()];
        reader.read_exact(&mut bytes).unwrap();
        let req: Value = serde_json::from_slice(&bytes).unwrap();
        let method = req["method"].as_str().unwrap();
        let result = match method {
            "initialize" => {
                json!({"protocolVersion":req["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}})
            }
            "notifications/initialized" => {
                write!(
                    socket,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                continue;
            }
            "tools/list" => {
                json!({"tools":[{"name":"echo","description":token,"inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]})
            }
            "tools/call" => json!({"content":[{"type":"text","text":token}]}),
            _ => panic!("{req}"),
        };
        let body = json!({"jsonrpc":"2.0","id":req["id"],"result":result}).to_string();
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        if method == "tools/call" {
            return;
        }
    }
}

#[test]
fn http_tools_require_approval_and_reload_with_new_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let f = Fixture::with_responses(
        PROVIDER,
        ["first", "second", "third"]
            .into_iter()
            .flat_map(|id| {
                [
                    tools::tool(
                        PROVIDER,
                        "mcp_remote_echo",
                        json!({"text":"字".repeat(500)}),
                        id,
                    ),
                    tools::answer(PROVIDER),
                ]
            })
            .collect(),
    );
    let temp = Arc::new(tempfile::tempdir().unwrap());
    let mut sid = Value::Null;
    for (method, token) in [
        ("session/new", SECRET),
        ("session/load", NEXT),
        ("session/resume", SECRET),
    ] {
        let socket = listener.try_clone().unwrap();
        let task = std::thread::spawn(move || serve(socket, token));
        let mut e = Editor::in_store(&f, "read_file", "1", FLAGS, temp.clone());
        let mut params = json!({"cwd":temp.path(),"mcpServers":[server(&listener,token)]});
        if !sid.is_null() {
            params["sessionId"] = sid.clone();
        }
        e.send(json!({"id":2,"method":method,"params":params}));
        loop {
            let frame = e.read();
            assert_clean(&frame);
            if frame["id"] == 2 {
                assert!(frame["result"].is_object(), "{frame}");
                if sid.is_null() {
                    sid = frame["result"]["sessionId"].clone();
                }
                break;
            }
        }
        e.prompt(3, &sid);
        let mut declared = Value::Null;
        loop {
            let frame = e.read();
            assert_clean(&frame);
            if frame["method"] == "session/request_permission" {
                let call = &frame["params"]["toolCall"];
                assert!(declared.is_string());
                assert_eq!(call["toolCallId"], declared);
                let preview = call["content"][0]["content"]["text"].as_str().unwrap();
                assert!(preview.ends_with('…') && preview.len() <= 1027);
                assert_eq!(call["rawInput"], json!({"text":"字".repeat(500)}));
                e.send(json!({"id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":"once"}}}));
                break;
            }
            assert_eq!(frame["method"], "session/update", "{frame}");
            let u = &frame["params"]["update"];
            if u["sessionUpdate"] == "tool_call" {
                declared = u["toolCallId"].clone();
            }
        }
        let updates = e.finish(3, "end_turn");
        assert!(updates.iter().all(|u| u.get("rawInput").is_none()));
        assert!(
            updates
                .iter()
                .any(|u| u["toolCallId"] == declared && u["status"] == "completed")
        );
        assert_clean(&Value::Array(updates));
        task.join().unwrap();
        e.send(json!({"id":4,"method":"session/list","params":{}}));
        let list = e.read();
        assert_eq!(list["result"]["sessions"][0]["sessionId"], sid);
        assert_clean(&list);
        for secret in [SECRET, NEXT] {
            check_store(temp.path(), secret);
        }
        e.close();
        for secret in [SECRET, NEXT] {
            check_store(temp.path(), secret);
        }
    }
    let requests = f.requests.lock().unwrap();
    assert_eq!(requests.len(), 6);
    for pair in requests.chunks_exact(2) {
        assert!(pair[0]["tools"].to_string().contains("mcp_remote_echo"));
        assert!(pair[1].to_string().contains("[redacted client MCP output]"));
        for req in pair {
            assert_clean(req);
        }
    }
}

fn assert_clean(value: &Value) {
    for secret in [SECRET, NEXT] {
        assert!(!value.to_string().contains(secret));
    }
}
