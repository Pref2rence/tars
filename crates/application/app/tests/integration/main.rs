#[path = "../common/workspace_http.rs"]
#[allow(dead_code)]
mod workspace_http;

mod prompt_cache;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod workspace_binding;
