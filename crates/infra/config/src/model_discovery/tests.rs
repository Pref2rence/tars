use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_http_server<F, Fut>(handler: F) -> String
where
    F: FnOnce(String) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Vec<u8>> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 8192];
        let n = socket.read(&mut buf).await.unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        let resp = handler(req).await;
        let _ = socket.write_all(&resp).await;
        let _ = socket.shutdown().await;
    });
    format!("http://{addr}")
}

#[test]
fn derive_models_url_presets_custom_and_rejections() {
    assert_eq!(
        derive_models_url(Provider::OpenAiResponses, None).unwrap(),
        "https://api.openai.com/v1/models"
    );
    assert_eq!(
        derive_models_url(Provider::OpenAiChat, Some("   ")).unwrap(),
        "https://api.openai.com/v1/models"
    );
    assert_eq!(
        derive_models_url(Provider::Anthropic, None).unwrap(),
        "https://api.anthropic.com/v1/models?limit=100"
    );
    assert_eq!(
        derive_models_url(
            Provider::OpenAiChat,
            Some("https://openrouter.ai/api/v1/chat/completions")
        )
        .unwrap(),
        "https://openrouter.ai/api/v1/models"
    );
    assert_eq!(
        derive_models_url(
            Provider::OpenAiChat,
            Some("https://api.deepseek.com/v1/chat/completions")
        )
        .unwrap(),
        "https://api.deepseek.com/v1/models"
    );
    assert_eq!(
        derive_models_url(
            Provider::OpenAiChat,
            Some("https://api.x.ai/v1/chat/completions")
        )
        .unwrap(),
        "https://api.x.ai/v1/models"
    );
    assert_eq!(
        derive_models_url(
            Provider::OpenAiChat,
            Some("https://generativelanguage.googleapis.com/v1beta/openai/chat/completions")
        )
        .unwrap(),
        "https://generativelanguage.googleapis.com/v1beta/openai/models"
    );
    assert_eq!(
        derive_models_url(
            Provider::OpenAiChat,
            Some("http://127.0.0.1:11434/v1/chat/completions")
        )
        .unwrap(),
        "http://127.0.0.1:11434/v1/models"
    );
    assert_eq!(
        derive_models_url(
            Provider::OpenAiResponses,
            Some("https://custom.example/v1/responses?foo=bar#frag")
        )
        .unwrap(),
        "https://custom.example/v1/models"
    );
    assert_eq!(
        derive_models_url(
            Provider::Anthropic,
            Some("https://custom.example/v1/messages?foo=bar#frag")
        )
        .unwrap(),
        "https://custom.example/v1/models?limit=100"
    );
    assert_eq!(
        derive_models_url(Provider::OpenAiChat, Some("https://custom.example/v1/")).unwrap(),
        "https://custom.example/v1/models"
    );
    assert_eq!(
        derive_models_url(Provider::OpenAiChat, Some("https://custom.example")).unwrap(),
        "https://custom.example/models"
    );
    assert_eq!(
        derive_models_url(
            Provider::OpenAiChat,
            Some("https://custom.example/v1/models")
        )
        .unwrap(),
        "https://custom.example/v1/models"
    );

    for invalid in [
        "ftp://example.com/v1",
        "file:///etc/passwd",
        "https://user:pass@example.com/v1",
        "https://user@example.com/v1",
        "https://:pass@example.com/v1",
        "https://@example.com/v1",
        "https://example.com/v1 with space",
        "https://example.com/v1\nbar",
        "https://example.com/v1\x00bar",
        "not-a-url",
    ] {
        assert_eq!(
            derive_models_url(Provider::OpenAiChat, Some(invalid)),
            Err(ModelDiscoveryError::InvalidEndpoint),
            "expected InvalidEndpoint for {invalid:?}"
        );
    }
}

#[tokio::test]
async fn fetch_available_models_openai_openrouter_dedup_and_filtering() {
    let base = spawn_http_server(|req| async move {
        assert!(req.starts_with("GET /v1/models HTTP/1.1\r\n"));
        let lower = req.to_ascii_lowercase();
        assert!(lower.contains("authorization: bearer sk-test-openai\r\n"));
        let body = r#"{
              "data": [
                {"id": "gpt-5.4", "owned_by": "openai"},
                {"id": "  gpt-5.4  ", "owned_by": "duplicate"},
                {"id": "   "},
                {"id": "bad\u0007model"},
                {"id": "anthropic/claude-sonnet-4", "name": "Anthropic: Claude Sonnet 4", "owned_by": "openrouter"}
              ]
            }"#;
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    })
    .await;

    let models = fetch_available_models(
        Provider::OpenAiResponses,
        Some(&format!("{base}/v1/responses")),
        Some("sk-test-openai"),
    )
    .await
    .unwrap();

    assert_eq!(
        models,
        vec![
            DiscoveredModel {
                id: "gpt-5.4".into(),
                display_name: None,
                owned_by: Some("openai".into()),
                context_window: None,
            },
            DiscoveredModel {
                id: "anthropic/claude-sonnet-4".into(),
                display_name: Some("Anthropic: Claude Sonnet 4".into()),
                owned_by: Some("openrouter".into()),
                context_window: None,
            },
        ]
    );
}

#[tokio::test]
async fn fetch_available_models_anthropic_headers_and_display_name() {
    let base = spawn_http_server(|req| async move {
        assert!(req.starts_with("GET /v1/models?limit=100 HTTP/1.1\r\n"));
        let lower = req.to_ascii_lowercase();
        assert!(lower.contains("x-api-key: sk-ant-secret\r\n"));
        assert!(lower.contains("anthropic-version: 2023-06-01\r\n"));
        let body = r#"{"data":[{"id":"claude-sonnet-4-6","display_name":"Claude Sonnet 4.6"}]}"#;
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    })
    .await;

    let models = fetch_available_models(
        Provider::Anthropic,
        Some(&format!("{base}/v1/messages")),
        Some("sk-ant-secret"),
    )
    .await
    .unwrap();

    assert_eq!(
        models,
        vec![DiscoveredModel {
            id: "claude-sonnet-4-6".into(),
            display_name: Some("Claude Sonnet 4.6".into()),
            owned_by: None,
            context_window: None,
        }]
    );
}

#[tokio::test]
async fn fetch_available_models_supports_ollama_models_key_and_top_level_array() {
    let ollama_base = spawn_http_server(|_| async move {
        let body = r#"{"models":[{"name":"qwen3:8b","model":"qwen3:8b"},{"name":"llama3.3:70b"}]}"#;
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    })
    .await;

    let ollama_models = fetch_available_models(
        Provider::OpenAiChat,
        Some(&format!("{ollama_base}/v1/chat/completions")),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        ollama_models,
        vec![
            DiscoveredModel {
                id: "qwen3:8b".into(),
                display_name: None,
                owned_by: None,
                context_window: None,
            },
            DiscoveredModel {
                id: "llama3.3:70b".into(),
                display_name: None,
                owned_by: None,
                context_window: None,
            },
        ]
    );

    let array_base = spawn_http_server(|_| async move {
        let body = r#"[{"id":"custom-a"},{"id":"custom-b","display_name":"Custom B"}]"#;
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    })
    .await;

    let array_models = fetch_available_models(
        Provider::OpenAiChat,
        Some(&format!("{array_base}/v1")),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        array_models,
        vec![
            DiscoveredModel {
                id: "custom-a".into(),
                display_name: None,
                owned_by: None,
                context_window: None,
            },
            DiscoveredModel {
                id: "custom-b".into(),
                display_name: Some("Custom B".into()),
                owned_by: None,
                context_window: None,
            },
        ]
    );
}

#[tokio::test]
async fn fetch_available_models_redacts_keys_and_urls_on_http_and_network_errors() {
    let secret = "sk-super-secret-token-999";
    let base = spawn_http_server(|_| async move {
        let body = r#"{"error":{"message":"invalid token sk-super-secret-token-999"}}"#;
        format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    })
    .await;

    let err = fetch_available_models(
        Provider::OpenAiChat,
        Some(&format!("{base}/v1/chat/completions")),
        Some(secret),
    )
    .await
    .unwrap_err();
    let display = err.to_string();
    let debug = format!("{err:?}");
    assert!(matches!(
        err,
        ModelDiscoveryError::HttpStatus { status: 401, .. }
    ));
    assert!(!display.contains(secret));
    assert!(!debug.contains(secret));

    // Unreachable port produces Network error without leaking URL/secret
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = listener.local_addr().unwrap();
    drop(listener);
    let dead_url = format!("http://{dead_addr}/v1/chat/completions?secret={secret}");
    let net_err = fetch_available_models(Provider::OpenAiChat, Some(&dead_url), Some(secret))
        .await
        .unwrap_err();
    assert!(matches!(net_err, ModelDiscoveryError::Network(_)));
    let net_display = net_err.to_string();
    let net_debug = format!("{net_err:?}");
    assert!(!net_display.contains(secret));
    assert!(!net_debug.contains(secret));
    assert!(!net_display.contains(&dead_addr.to_string()));
    assert!(!net_debug.contains(&dead_addr.to_string()));
}

#[tokio::test]
async fn fetch_available_models_rejects_redirect_oversize_and_malformed_json() {
    let redirect_base = spawn_http_server(|_| async move {
        b"HTTP/1.1 302 Found\r\nLocation: https://evil.example/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
    })
    .await;
    let redirect_err = fetch_available_models(
        Provider::OpenAiChat,
        Some(&format!("{redirect_base}/v1")),
        Some("sk-must-not-follow"),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        redirect_err,
        ModelDiscoveryError::HttpStatus { status: 302, .. }
    ));
    assert!(!redirect_err.to_string().contains("evil.example"));

    let oversized_base = spawn_http_server(|_| async move {
        let payload_len = MAX_DISCOVERY_BODY_BYTES + 1024;
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {payload_len}\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        resp.extend(std::iter::repeat_n(b' ', payload_len));
        resp
    })
    .await;
    let oversize_err = fetch_available_models(
        Provider::OpenAiChat,
        Some(&format!("{oversized_base}/v1")),
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(oversize_err, ModelDiscoveryError::ResponseTooLarge);

    // Streamed oversize without Content-Length header
    let chunked_oversize_base = spawn_http_server(|_| async move {
        let mut resp =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n"
                .to_vec();
        resp.extend(std::iter::repeat_n(b' ', MAX_DISCOVERY_BODY_BYTES + 128));
        resp
    })
    .await;
    let chunked_err = fetch_available_models(
        Provider::OpenAiChat,
        Some(&format!("{chunked_oversize_base}/v1")),
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(chunked_err, ModelDiscoveryError::ResponseTooLarge);

    let malformed_base = spawn_http_server(|_| async move {
        let body = "{not-json";
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    })
    .await;
    let malformed_err = fetch_available_models(
        Provider::OpenAiChat,
        Some(&format!("{malformed_base}/v1")),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        malformed_err,
        ModelDiscoveryError::InvalidResponse(_)
    ));
}

#[test]
fn extracts_context_window_across_known_fields_and_ignores_invalid_values() {
    let body = br#"{
          "data": [
            {"id": "m-ctx-len", "context_length": 200000},
            {"id": "m-max-ctx", "max_context_tokens": 131072},
            {"id": "m-input-limit", "input_token_limit": 1048576},
            {"id": "m-top-provider", "top_provider": {"context_length": 400000}},
            {"id": "m-min-bound", "context_length": 1024},
            {"id": "m-max-bound", "context_length": 100000000},
            {"id": "m-too-small", "context_length": 1023},
            {"id": "m-zero", "context_length": 0},
            {"id": "m-too-large", "context_length": 100000001},
            {"id": "m-negative", "context_length": -4096},
            {"id": "m-float", "context_length": 8192.5},
            {"id": "m-string", "context_length": "128000"}
          ]
        }"#;
    let parsed = parse_models_response(body).unwrap();
    let by_id: std::collections::HashMap<&str, Option<u64>> = parsed
        .iter()
        .map(|m| (m.id.as_str(), m.context_window))
        .collect();
    assert_eq!(by_id["m-ctx-len"], Some(200_000));
    assert_eq!(by_id["m-max-ctx"], Some(131_072));
    assert_eq!(by_id["m-input-limit"], Some(1_048_576));
    assert_eq!(by_id["m-top-provider"], Some(400_000));
    assert_eq!(by_id["m-min-bound"], Some(1_024));
    assert_eq!(by_id["m-max-bound"], Some(100_000_000));
    assert_eq!(by_id["m-too-small"], None);
    assert_eq!(by_id["m-zero"], None);
    assert_eq!(by_id["m-too-large"], None);
    assert_eq!(by_id["m-negative"], None);
    assert_eq!(by_id["m-float"], None);
    assert_eq!(by_id["m-string"], None);
}
