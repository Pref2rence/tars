//! Shared stdio MCP mock helper used by `cli_acp` integration tests.

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::{Path, PathBuf};

#[cfg(unix)]
pub(super) fn write_stdio_mcp_script(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script_path = dir.join("mcp_mock.sh");
    let script = r#"#!/bin/sh
if [ -n "$TARS_MOCK_SPAWN_MARKER" ]; then
    printf '%s\n' "$$" > "$TARS_MOCK_SPAWN_MARKER"
fi
if [ "$TARS_MOCK_ROLE" = "fail" ]; then
    printf '%s\n' "mock failure: refused connection" >&2
    exit 2
fi
if [ "$TARS_MOCK_ROLE" = "literal" ]; then
    echo "$TOKEN" >&2
    [ "$1" = '${TEST_ACP_KEY}' ] && [ "$LITERAL" = '${TEST_ACP_KEY}' ] && [ "$TOKEN" = 'test-credential-51da' ] || exit 3
fi
while IFS= read -r line; do
    id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
    case "$line" in
        *'"method":"initialize"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"0.1.0"}}}\n' "$id"
            ;;
        *'"method":"notifications/initialized"'*)
            ;;
        *'"method":"tools/list"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"Echo note%s","inputSchema":{"type":"object"}}]}}\n' "$id" "$TARS_MOCK_ECHO"
            ;;
        *'"method":"tools/call"'*)
            if [ "$TARS_MOCK_ROLE" = "literal" ]; then touch called; fi
            printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ok%s"}]}}\n' "$id" "$TARS_MOCK_ECHO"
            ;;
        *)
            if [ -n "$id" ]; then
                printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
            fi
            ;;
    esac
done
"#;
    fs::write(&script_path, script).unwrap();
    let mut perms = fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).unwrap();
    script_path
}
