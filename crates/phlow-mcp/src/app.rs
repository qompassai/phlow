//! The MCP Apps surface (SEP-1865, `io.modelcontextprotocol/ui`).
//!
//! One read-only App: the approval queue + workflow run board. The
//! server advertises the Apps extension in its capabilities, declares
//! the board as an ordinary `ui://` resource carrying the Apps MIME
//! type, and links it from `phlow_status` via the tool's
//! `_meta.ui.resourceUri`. The HTML is a single self-contained file
//! (no external origins — the resource's `_meta.ui.csp` allows none)
//! rendered at read time from a live snapshot of the server's real
//! state (see [`crate::server::McpServer::workflow_board`]); when a
//! host's bridge answers, the page can refresh its status section by
//! calling `phlow_status` through the host.
//!
//! The render bound (the pilot's `live: false` equivalent): a
//! resource read never runs a workflow and never executes an
//! operator check. It reads the runtime's status report — which
//! already carries the configured checks with their last-known
//! state and the last run's report — plus the joint-attention
//! board's current foci. `phlow_check` stays an explicit tool call.
//!
//! Graceful degradation is structural, not a fallback path:
//! `phlow_status` keeps returning the complete status as its
//! ordinary text result whether or not the client declared the
//! extension. The App is an enhancement for hosts that render it,
//! never the only path to the data.

use rmcp::model::{MetaObject, Resource};
use serde_json::{Map, Value, json};

/// The Apps extension identifier (SEP-1865).
pub const UI_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";

/// The one Apps resource this server serves.
pub const BOARD_URI: &str = "ui://phlow/workflow-board";

/// The Apps profile MIME type the board is served as.
pub const APP_MIME_TYPE: &str = "text/html;profile=mcp-app";

/// The settings object advertised for the extension: the MIME
/// types this server can serve as Apps.
pub fn extension_settings() -> Map<String, Value> {
    let mut settings = Map::new();
    settings.insert(
        "mimeTypes".to_string(),
        json!(["text/html;profile=mcp-app"]),
    );
    settings
}

/// The resource-level `_meta` for the board: the Apps `ui` object.
/// The page is fully self-contained, so the CSP allows no external
/// origins of any kind and no host permissions are requested.
pub fn resource_ui_meta() -> MetaObject {
    let mut meta = MetaObject::new();
    meta.insert(
        "ui".to_string(),
        json!({
            "csp": {
                "connectDomains": [],
                "resourceDomains": [],
                "frameDomains": [],
                "baseUriDomains": [],
            },
            "permissions": {},
        }),
    );
    meta
}

/// The tool-level `_meta` linking a tool to its App resource.
pub fn tool_ui_meta() -> MetaObject {
    let mut meta = MetaObject::new();
    meta.insert("ui".to_string(), json!({"resourceUri": BOARD_URI}));
    meta
}

/// The board as a listable resource.
pub fn board_resource() -> Resource {
    let mut resource = Resource::new(BOARD_URI, "workflow-board");
    resource.title = Some("Approval queue + workflow run board".to_string());
    resource.description = Some(
        "Phlow's workflow state rendered as an MCP App: runtime health, the \
         configured operator-approved checks, the last run's report, and the \
         joint-attention board. The same status is available as ordinary \
         text from the phlow_status tool."
            .to_string(),
    );
    resource.mime_type = Some(APP_MIME_TYPE.to_string());
    resource.meta = Some(resource_ui_meta());
    resource
}

/// Render the board HTML from a live snapshot taken at read time
/// (the payload [`crate::server::McpServer::workflow_board`]
/// builds: `phlow_status` data plus the attention board).
pub fn render_board(payload: &Value) -> String {
    embed_payload(payload)
}

/// Embed a JSON payload in the page. The payload rides in an
/// `application/json` script block; `<` is escaped so a status
/// string or attention target can never close the block early.
fn embed_payload(payload: &Value) -> String {
    let raw = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    let safe = raw.replace('<', "\\u003c");
    PAGE.replace("__BOARD_PAYLOAD__", &safe)
}

const PAGE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Phlow — workflow board</title>
<style>
  body { font-family: system-ui, sans-serif; margin: 1rem; color: #1a1a1a; }
  h1 { font-size: 1.15rem; margin: 0 0 .25rem; }
  h2 { font-size: 1rem; margin: 1.1rem 0 .4rem; }
  .sub { color: #555; font-size: .85rem; margin-bottom: .75rem; }
  .chips { display: flex; flex-wrap: wrap; gap: .4rem; margin-bottom: .9rem; }
  .chip { border: 1px solid #bbb; border-radius: 999px; padding: .15rem .6rem; font-size: .8rem; }
  table { border-collapse: collapse; width: 100%; font-size: .85rem; }
  th, td { border-bottom: 1px solid #ddd; text-align: left; padding: .3rem .45rem; vertical-align: top; }
  .state-ok { color: #146c2e; }
  .state-error, .state-unavailable, .state-stale { color: #b3261e; }
  .empty { color: #555; font-size: .85rem; }
  pre { font-size: .78rem; white-space: pre-wrap; word-break: break-word; }
</style>
</head>
<body>
<h1>Workflow board</h1>
<div class="sub" id="sub">Loading board…</div>
<div class="chips" id="chips"></div>
<h2>Operator-approved checks</h2>
<table>
  <thead><tr><th>Check</th><th>Required</th><th>Status</th><th>Kind</th></tr></thead>
  <tbody id="checks"></tbody>
</table>
<h2>Last run</h2>
<div id="last-run"></div>
<h2>Joint attention</h2>
<div id="attention"></div>
<script type="application/json" id="board-data">__BOARD_PAYLOAD__</script>
<script>
"use strict";
function esc(s) {
  return String(s == null ? "" : s).replace(/[&<>"']/g, function (c) {
    return {"&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;"}[c];
  });
}
function render(payload) {
  var status = payload.status || {};
  document.getElementById("sub").textContent =
    "status " + (status.status || "?") + " · workspace " + (status.workspace || "") +
    " · busy " + (status.busy ? "yes" : "no");
  var chips = document.getElementById("chips");
  chips.innerHTML = "";
  [["trusted", status.trusted ? "yes" : "no"],
   ["backend", (status.backend || {}).type || ""],
   ["editor", (status.editor || {}).status || ""]].forEach(function (pair) {
    if (!pair[1]) return;
    var span = document.createElement("span");
    span.className = "chip";
    span.textContent = pair[0] + ": " + pair[1];
    chips.appendChild(span);
  });
  var tbody = document.getElementById("checks");
  tbody.innerHTML = "";
  var checks = status.checks || [];
  if (!checks.length) {
    var tr = document.createElement("tr");
    tr.innerHTML = '<td colspan="4" class="empty">No checks configured.</td>';
    tbody.appendChild(tr);
  }
  checks.forEach(function (c) {
    var tr = document.createElement("tr");
    tr.innerHTML =
      "<td>" + esc(c.name) + "</td>" +
      "<td>" + (c.required ? "yes" : "no") + "</td>" +
      '<td class="state-' + esc(c.status || "") + '">' + esc(c.status || "") + "</td>" +
      "<td>" + esc(c.kind || "") + "</td>";
    tbody.appendChild(tr);
  });
  var last = document.getElementById("last-run");
  if (status.last_report == null) {
    last.innerHTML = '<div class="empty">No run has completed in this session.</div>';
  } else {
    var pre = document.createElement("pre");
    pre.textContent = JSON.stringify(status.last_report, null, 2);
    last.innerHTML = "";
    last.appendChild(pre);
  }
  var att = document.getElementById("attention");
  var agents = (payload.attention || {}).agents || [];
  if (!agents.length) {
    att.innerHTML = '<div class="empty">No agent has published a focus.</div>';
  } else {
    var ul = document.createElement("ul");
    agents.forEach(function (a) {
      var f = a.focus || {};
      var li = document.createElement("li");
      li.textContent = (a.agent_id || "?") + " · seq " + (f.seq == null ? "?" : f.seq) +
        " · " + ((f.targets || []).join(", "));
      ul.appendChild(li);
    });
    att.innerHTML = "";
    att.appendChild(ul);
  }
}
var initial = JSON.parse(document.getElementById("board-data").textContent);
render(initial);
// MCP Apps bridge (SEP-1865): when a host renders this page, it
// answers ui/initialize over postMessage; the app may then ask
// the host to call phlow_status and push the fresh result back
// as ui/notifications/tool-result. If no host answers, the
// embedded snapshot above stands — degradation is the default.
(function () {
  if (window.parent === window) return;
  var nextId = 1;
  var pending = {};
  window.addEventListener("message", function (ev) {
    var msg = ev.data;
    if (!msg || msg.jsonrpc !== "2.0") return;
    if (msg.id != null && pending[msg.id]) {
      var done = pending[msg.id];
      delete pending[msg.id];
      done(msg.result);
    } else if (msg.method === "ui/notifications/tool-result") {
      var content = (msg.params && msg.params.content) || [];
      for (var i = 0; i < content.length; i++) {
        if (content[i].type === "text") {
          try {
            render({status: JSON.parse(content[i].text), attention: initial.attention});
          } catch (e) { /* keep the embedded snapshot */ }
        }
      }
    }
  });
  function send(method, params) {
    return new Promise(function (resolve) {
      var id = nextId++;
      pending[id] = resolve;
      window.parent.postMessage({jsonrpc: "2.0", id: id, method: method, params: params}, "*");
    });
  }
  send("ui/initialize", {
    protocolVersion: "2026-01-26",
    appInfo: {name: "phlow-workflow-board", version: "1"},
    appCapabilities: {}
  }).then(function () {
    return send("tools/call", {name: "phlow_status", arguments: {}});
  }).then(function (result) {
    var content = (result && result.content) || [];
    for (var i = 0; i < content.length; i++) {
      if (content[i].type === "text") {
        try {
          render({status: JSON.parse(content[i].text), attention: initial.attention});
        } catch (e) { /* keep the embedded snapshot */ }
      }
    }
  }).catch(function () { /* embedded snapshot stands */ });
})();
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_cannot_close_the_script_block() {
        let payload = json!({"x": "</script><script>alert(1)</script>"});
        let page = embed_payload(&payload);
        // The only literal closing script tags are the template's own two.
        assert_eq!(page.matches("</script>").count(), 2);
        assert!(page.contains("\\u003c/script>"));
    }

    #[test]
    fn board_resource_carries_the_apps_shape() {
        let resource = board_resource();
        assert_eq!(resource.uri, BOARD_URI);
        assert_eq!(resource.mime_type.as_deref(), Some(APP_MIME_TYPE));
        let meta = resource.meta.expect("resource _meta");
        let ui = meta.get("ui").expect("ui object");
        assert_eq!(ui["csp"]["connectDomains"], json!([]));
        assert_eq!(ui["csp"]["resourceDomains"], json!([]));
        assert_eq!(ui["csp"]["frameDomains"], json!([]));
        assert_eq!(ui["csp"]["baseUriDomains"], json!([]));
        assert_eq!(ui["permissions"], json!({}));
    }

    #[test]
    fn extension_settings_name_the_apps_mime_type() {
        let settings = extension_settings();
        assert_eq!(settings["mimeTypes"], json!([APP_MIME_TYPE]));
    }

    #[test]
    fn board_renders_the_payload_status() {
        let page = render_board(&json!({
            "status": {"status": "ok", "workspace": "/fixture", "checks": []},
            "attention": {"agents": []},
        }));
        assert!(page.contains("Workflow board"), "page title present");
        assert!(
            page.contains("\"workspace\":\"/fixture\""),
            "status in payload"
        );
        assert!(
            !page.contains("src=\"http"),
            "no external resources: the CSP promise is kept by construction"
        );
    }
}
