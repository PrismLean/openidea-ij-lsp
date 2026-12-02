//! The one reason this proxy exists: `intellij-server` hands out library
//! classes as virtual documents (`jar://<jar>!/<pkg>/Foo.class`) and serves
//! their decompiled text over its own `workspace/textDocumentContent` request.
//! A client shows that text but never sends `textDocument/didOpen` for it, and
//! without that registration the server has no PSI for the document, so every
//! `definition` / `hover` request made *inside* a library class comes back
//! empty.
//!
//! Registering the document on the client's own connection is what fixes it.
//! That is why this has to be a proxy in the middle of the client's session
//! rather than a second connection: a registration made on another session is
//! another session's document.

use serde_json::{Value, json};

/// Schemes the server can open as virtual documents.
const VIRTUAL: [&str; 2] = ["jar://", "jrt://"];

pub fn is_virtual(uri: &str) -> bool {
    VIRTUAL.iter().any(|scheme| uri.starts_with(scheme))
}

/// Every `uri` / `targetUri` string anywhere under `node`.
///
/// Recursing rather than reading known fields keeps this working across
/// `Location`, `LocationLink`, `WorkspaceEdit`, and whatever else carries a
/// document reference.
pub fn collect_uris(node: &Value, out: &mut Vec<String>) {
    match node {
        Value::Object(map) => {
            for (key, value) in map {
                match (key.as_str(), value) {
                    ("uri" | "targetUri", Value::String(uri)) => out.push(uri.clone()),
                    _ => collect_uris(value, out),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_uris(item, out);
            }
        }
        _ => {}
    }
}

/// Virtual documents referenced by a message, in either direction.
pub fn virtual_uris(message: &Value) -> Vec<String> {
    let mut found = Vec::new();
    if let Some(params) = message.get("params") {
        collect_uris(params, &mut found);
    }
    if let Some(result) = message.get("result") {
        collect_uris(result, &mut found);
    }
    found.retain(|uri| is_virtual(uri));
    // A single response can name the same class several times.
    found.sort();
    found.dedup();
    found
}

/// The document a `{textDocument: {uri}}` notification is about.
pub fn notification_uri(params: &Value) -> Option<&str> {
    params.get("textDocument")?.get("uri")?.as_str()
}

pub fn did_open(uri: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {"textDocument": {
            "uri": uri,
            "languageId": "java",
            "version": 1,
            "text": text,
        }},
    })
}

/// `workspace/textDocumentContent` is the request that *produces* the
/// decompiled text, and the server only produces it while the document is
/// still unopened. Registering the document first would turn every library
/// class into an empty shell, so this request is exempt from injection.
pub fn is_content_request(method: Option<&str>, id: Option<&Value>) -> bool {
    method == Some("workspace/textDocumentContent") && id.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_virtual_uris_in_both_shapes() {
        let location = json!({"result": [{"uri": "jar:///a.jar!/x/Foo.class", "range": {}}]});
        assert_eq!(virtual_uris(&location), ["jar:///a.jar!/x/Foo.class"]);

        // `LocationLink` spells it `targetUri`.
        let link = json!({"result": [{"targetUri": "jrt://java.base/java/lang/String.class"}]});
        assert_eq!(virtual_uris(&link), ["jrt://java.base/java/lang/String.class"]);

        // Source files are none of our business.
        let source = json!({"params": {"textDocument": {"uri": "file:///tmp/A.java"}}});
        assert!(virtual_uris(&source).is_empty());
    }

    #[test]
    fn a_content_request_is_not_injected_for() {
        let id = json!(7);
        assert!(is_content_request(Some("workspace/textDocumentContent"), Some(&id)));
        assert!(!is_content_request(Some("workspace/textDocumentContent"), None));
        assert!(!is_content_request(Some("textDocument/definition"), Some(&id)));
    }
}
