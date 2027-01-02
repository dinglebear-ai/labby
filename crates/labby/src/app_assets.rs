//! Shared small app shells served by both MCP widget resources and HTTP routes.

pub(crate) const CODE_MODE_APP_HTML: &str = include_str!("mcp/assets/code_mode_app.html");

/// URI namespace reserved for Labby's own server-log viewer app resources.
pub(crate) const SERVER_LOGS_APP_URI_PREFIX: &str = "ui://lab/server-logs/";
pub(crate) const SERVER_LOGS_APP_URI: &str = "ui://lab/server-logs/viewer";
/// OpenAI Apps skybridge variant for ChatGPT / Codex hosts.
pub(crate) const SERVER_LOGS_APP_SKYBRIDGE_URI: &str = "ui://lab/server-logs/viewer.skybridge";

pub(crate) const SERVER_LOGS_APP_HTML: &str = include_str!("mcp/assets/server_logs_app.html");

/// Stable Lab-owned MCP App resource for the shared Skill Library.
#[cfg(feature = "skills")]
pub(crate) const SKILL_LIBRARY_APP_URI_PREFIX: &str = "ui://lab/skill-library/";
#[cfg(feature = "skills")]
pub(crate) const SKILL_LIBRARY_APP_URI: &str = "ui://lab/skill-library/app";
/// OpenAI Apps skybridge projection of the same bundled shell.
#[cfg(feature = "skills")]
pub(crate) const SKILL_LIBRARY_APP_SKYBRIDGE_URI: &str = "ui://lab/skill-library/app.skybridge";
#[cfg(feature = "skills")]
pub(crate) const SKILL_LIBRARY_APP_HTML: &str = include_str!("mcp/assets/skill_library_app.html");

#[cfg(feature = "gateway")]
pub(crate) const ADD_SERVER_APP_URI: &str = "ui://lab/gateway/add-server";
/// OpenAI Apps skybridge variant for ChatGPT / Codex hosts.
#[cfg(feature = "gateway")]
pub(crate) const ADD_SERVER_APP_SKYBRIDGE_URI: &str = "ui://lab/gateway/add-server.skybridge";
#[cfg(feature = "gateway")]
pub(crate) const ADD_SERVER_APP_HTML: &str = include_str!("mcp/assets/add_server_app.html");

/// URI namespace reserved for the gateway upstream status app.
#[cfg(feature = "gateway")]
pub(crate) const GATEWAY_STATUS_APP_URI: &str = "ui://lab/gateway/status";
/// OpenAI Apps skybridge variant for ChatGPT / Codex hosts.
#[cfg(feature = "gateway")]
pub(crate) const GATEWAY_STATUS_APP_SKYBRIDGE_URI: &str = "ui://lab/gateway/status.skybridge";
#[cfg(feature = "gateway")]
pub(crate) const GATEWAY_STATUS_APP_HTML: &str = include_str!("mcp/assets/gateway_status_app.html");

/// URI namespace reserved for the Labby settings app.
pub(crate) const SETTINGS_APP_URI: &str = "ui://lab/settings/editor";
/// OpenAI Apps skybridge variant for ChatGPT / Codex hosts.
pub(crate) const SETTINGS_APP_SKYBRIDGE_URI: &str = "ui://lab/settings/editor.skybridge";
pub(crate) const SETTINGS_APP_HTML: &str = include_str!("mcp/assets/settings_app.html");

/// Opt-in MCP App manager UI used to control the other Labby-owned app surfaces.
/// The text-only `mcp_app` control tool remains always available.
#[cfg(feature = "gateway")]
pub(crate) const MCP_APPS_APP_URI: &str = "ui://lab/apps/manage";
#[cfg(feature = "gateway")]
pub(crate) const MCP_APPS_APP_SKYBRIDGE_URI: &str = "ui://lab/apps/manage.skybridge";
#[cfg(feature = "gateway")]
pub(crate) const MCP_APPS_APP_HTML: &str = include_str!("mcp/assets/mcp_apps_app.html");

/// The page of OpenAI's extensions: sidebar home and file viewer.
#[cfg(feature = "gateway")]
pub(crate) const OPENAI_APP_URI: &str = "ui://lab/openai/home";
#[cfg(feature = "gateway")]
pub(crate) const OPENAI_APP_HTML: &str = include_str!("mcp/assets/openai_app.html");

/// A page with Labby's own text font in it. Without it a page shows whatever
/// font the app it opens in falls back to.
pub(crate) fn with_fonts(html: &str) -> String {
    html.replacen(
        "<style>",
        &format!("<style>\n{}", labby_auth::pages::FONTS),
        1,
    )
}

pub(crate) const LABBY_APP_HOST_JS: &str = r#"(() => {
  "use strict";
  if (window.LabbyAppHost) return;
  const MCP_PROTOCOL_VERSION = "2026-01-26";
  const mcpState = {};
  const pending = new Map();
  let rpcId = 1;
  let mcpConnectPromise = null;
  const appInfo = window.__LABBY_APP_INFO || { name: "LabbyApp", version: "1.0.0" };
  const hasOpenAiBridge = () => !!(window.openai && typeof window.openai.callTool === "function");
  const hasMcpBridge = () => window.__LABBY_MCP_RESOURCE === true && window.parent && window.parent !== window;
  const clip = (value, max) => String(value == null ? "" : value).slice(0, max);
  const bridgeMode = () => hasOpenAiBridge() ? "chatgpt" : hasMcpBridge() ? "mcp" : "browser";
  function widgetSessionId() {
    const metadata = window.openai && window.openai.toolResponseMetadata;
    if (!metadata || typeof metadata !== "object") return "";
    const candidates = [
      metadata["openai/widgetSessionId"],
      metadata._meta && metadata._meta["openai/widgetSessionId"],
      metadata.call_tool_result && metadata.call_tool_result._meta && metadata.call_tool_result._meta["openai/widgetSessionId"],
      metadata.mcp_tool_result && metadata.mcp_tool_result._meta && metadata.mcp_tool_result._meta["openai/widgetSessionId"]
    ];
    return candidates.find(value => typeof value === "string" && value.length) || "";
  }
  let telemetryActive = false;
  function hostLog(level, eventName, details = {}) {
    if (!hasMcpBridge()) return;
    const hostLevel = level === "warn" ? "warning" : level;
    mcpNotify("notifications/message", {
      level: hostLevel,
      logger: "labby.mcp_app",
      data: { app: appInfo.name, event: eventName, ...details }
    });
  }
  async function reportRuntimeEvent(level, eventName, details = {}) {
    const payload = {
      app: clip(appInfo.name, 128) || "LabbyApp",
      event: clip(eventName, 96) || "runtime.event",
      level: ["debug", "info", "warn", "error"].includes(level) ? level : "info",
      message: clip(details.message, 2048),
      stack: clip(details.stack, 4096),
      service: clip(details.service, 128),
      operation: clip(details.operation, 128),
      mode: bridgeMode(),
      widget_session: clip(widgetSessionId(), 256)
    };
    hostLog(payload.level, payload.event, {
      message: payload.message,
      service: payload.service,
      operation: payload.operation,
      mode: payload.mode
    });
    if (telemetryActive || payload.mode === "browser") return;
    telemetryActive = true;
    try {
      const args = { action: "event", params: payload };
      if (hasOpenAiBridge()) {
        await window.openai.callTool("mcp_app", args);
      } else if (hasMcpBridge()) {
        await connectMcp();
        await mcpRequest("tools/call", { name: "mcp_app", arguments: args }, 5000);
      }
    } catch (_) {
      // Runtime telemetry is best effort and must never create an error loop.
    } finally {
      telemetryActive = false;
    }
  }
  window.addEventListener("error", event => {
    const error = event && event.error;
    const where = event && event.filename ? " at " + clip(event.filename, 512) + ":" + (event.lineno || 0) + ":" + (event.colno || 0) : "";
    void reportRuntimeEvent("error", "runtime.error", {
      message: clip(event && event.message, 1536) + where,
      stack: error && error.stack
    });
  });
  window.addEventListener("unhandledrejection", event => {
    const reason = event && event.reason;
    void reportRuntimeEvent("error", "runtime.unhandled_rejection", {
      message: reason && reason.message ? reason.message : reason,
      stack: reason && reason.stack
    });
  });
  window.addEventListener("load", () => {
    void reportRuntimeEvent("info", "runtime.ready", { message: "MCP App document loaded" });
  }, { once: true });
  window.addEventListener("message", event => {
    if (event.source !== window.parent) return;
    const data = event.data;
    if (!data || data.jsonrpc !== "2.0" || !pending.has(data.id)) return;
    const callbacks = pending.get(data.id);
    pending.delete(data.id);
    if (data.error) callbacks.reject(new Error(data.error.message || "MCP app request failed"));
    else callbacks.resolve(data.result);
  });
  // The look of the app around this page. Without one, the system's.
  const systemLight = window.matchMedia ? window.matchMedia("(prefers-color-scheme: light)") : null;
  let hostTheme = "";
  function applyTheme(theme) {
    if (theme === "light" || theme === "dark") hostTheme = theme;
    const light = hostTheme ? hostTheme === "light" : !!(systemLight && systemLight.matches);
    document.documentElement.classList.toggle("light", light);
  }
  applyTheme(window.openai && window.openai.theme);
  if (systemLight && systemLight.addEventListener) systemLight.addEventListener("change", () => applyTheme());
  window.addEventListener("openai:set_globals", () => applyTheme(window.openai && window.openai.theme));
  window.addEventListener("message", event => {
    if (event.source !== window.parent || !event.data) return;
    if (event.data.method === "ui/notifications/host-context-changed") applyTheme(event.data.params && event.data.params.theme);
  });
  function paramsToSearch(params) {
    const search = new URLSearchParams();
    for (const [key, value] of Object.entries(params || {})) {
      if (value !== undefined && value !== null && value !== "") search.set(key, String(value));
    }
    return search;
  }
  function mcpRequest(method, params, timeoutMs = 15000) {
    if (!hasMcpBridge()) throw new Error("MCP app bridge unavailable");
    const id = rpcId++;
    const message = { jsonrpc: "2.0", id, method, params };
    return new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`${method} timed out`));
      }, timeoutMs);
      pending.set(id, {
        resolve(value) {
          clearTimeout(timeout);
          resolve(value);
        },
        reject(error) {
          clearTimeout(timeout);
          reject(error);
        }
      });
      window.parent.postMessage(message, "*");
    });
  }
  function mcpNotify(method, params) {
    if (!hasMcpBridge()) return;
    window.parent.postMessage({ jsonrpc: "2.0", method, params }, "*");
  }
  async function connectMcp() {
    if (!hasMcpBridge()) throw new Error("MCP app bridge unavailable");
    if (!mcpConnectPromise) {
      mcpConnectPromise = mcpRequest("ui/initialize", {
        appInfo,
        appCapabilities: window.__LABBY_APP_CAPABILITIES || {},
        protocolVersion: MCP_PROTOCOL_VERSION
      }).then(result => {
        applyTheme(result && result.hostContext && result.hostContext.theme);
        mcpNotify("ui/notifications/initialized", {});
        return result;
      }).catch(err => {
        mcpConnectPromise = null;
        throw err;
      });
    }
    return mcpConnectPromise;
  }
  async function callViaOpenAi(service, action, params) {
    const args = { action, params: params || {} };
    // A rejected host call may already have executed. Never retry it to probe a signature.
    return await window.openai.callTool(service, args);
  }
  async function callViaMcp(service, action, params) {
    await connectMcp();
    return await mcpRequest("tools/call", {
      name: service,
      arguments: { action, params: params || {} }
    }, 30000);
  }
  async function callViaHttp(_service, _action, params, options) {
    const route = options && options.route;
    if (!route) throw new Error("missing HTTP route for browser app call");
    const response = await fetch(`${route}?${paramsToSearch(params || {})}`, {
      headers: { "Accept": "application/json" },
      credentials: "same-origin"
    });
    const text = await response.text();
    let payload = null;
    try { payload = text ? JSON.parse(text) : null; } catch (_) {}
    if (!response.ok) {
      const detail = payload && (payload.message || payload.kind);
      throw new Error(detail || `HTTP ${response.status}`);
    }
    return payload;
  }
  window.LabbyAppHost = {
    mode() {
      if (hasOpenAiBridge()) return "chatgpt";
      if (hasMcpBridge()) return "mcp";
      return "browser";
    },
    hasBridge() { return hasOpenAiBridge() || hasMcpBridge(); },
    /** Connect to an MCP Apps host; resolves to its `ui/initialize` result. */
    connect() { return connectMcp(); },
    /** One MCP Apps request, such as `resources/read`, after connecting. */
    async request(method, params, timeoutMs) {
      await connectMcp();
      return await mcpRequest(method, params, timeoutMs);
    },
    async callAction(service, action, params, options = {}) {
      try {
        if (hasOpenAiBridge()) return await callViaOpenAi(service, action, params);
        if (hasMcpBridge()) return await callViaMcp(service, action, params);
        return await callViaHttp(service, action, params, options);
      } catch (error) {
        if (!(service === "mcp_app" && action === "event")) {
          void reportRuntimeEvent("error", "action.error", {
            message: error && error.message ? error.message : error,
            stack: error && error.stack,
            service,
            operation: action
          });
        }
        throw error;
      }
    },
    requestResize(size) {
      if (hasOpenAiBridge() && typeof window.openai.requestWidgetResize === "function") {
        try { window.openai.requestWidgetResize(size); } catch (_) {}
      } else if (hasMcpBridge()) {
        mcpNotify("ui/notifications/size-changed", size || {});
      }
    },
    requestTeardown() {
      if (hasMcpBridge()) {
        mcpNotify("ui/notifications/request-teardown", {});
      } else if (hasOpenAiBridge() && typeof window.openai.requestClose === "function") {
        try { window.openai.requestClose(); } catch (_) {}
      } else if (window.history.length > 1) {
        window.history.back();
      }
    },
    readState(key) {
      if (hasOpenAiBridge() && window.openai.widgetState && key in window.openai.widgetState) {
        return window.openai.widgetState[key];
      }
      if (hasMcpBridge()) return key ? (mcpState[key] ?? null) : null;
      if (!key) return null;
      try { return JSON.parse(localStorage.getItem(key) || "null"); } catch (_) { return null; }
    },
    writeState(key, value) {
      if (hasOpenAiBridge() && typeof window.openai.setWidgetState === "function") {
        try { window.openai.setWidgetState({ [key]: value }); } catch (_) {}
        return;
      }
      if (hasMcpBridge()) {
        if (key) mcpState[key] = value;
        return;
      }
      if (!key) return;
      try { localStorage.setItem(key, JSON.stringify(value)); } catch (_) {}
    }
  };
})();"#;

pub(crate) const APPS_LAUNCHER_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Labby Apps</title>
<style>
:root{color-scheme:dark;--bg:#0d1c2f;--panel:#1b304c;--panel2:#1f3857;--border:#2c4a69;--text:#edf5fc;--muted:#bbcde0;--accent:#29b6f6;--ok:#7dd3c7;--action:#f9a8c4;--action2:#fbc4d6;--on-action:#0d1c2f;font-family:"IBM Plex Sans",Inter,"Segoe UI",system-ui,sans-serif;color:var(--text)}
html.light{color-scheme:light;--bg:#e6f2fb;--panel:#ffffff;--panel2:#f3f9fe;--border:#bed5e9;--text:#171e25;--muted:#445767;--accent:#025f92;--ok:#205f52;--action:#f9a8c4;--action2:#f48fb2;--on-action:#0d1c2f}

*{box-sizing:border-box}
body{margin:0;min-height:100vh;background:var(--bg);padding:24px}
.shell{max-width:1100px;margin:0 auto;display:grid;gap:18px}
.top{display:flex;align-items:end;justify-content:space-between;gap:16px;border-bottom:1px solid var(--border);padding-bottom:14px}
h1{font-size:22px;line-height:1.1;margin:0}
.sub{color:var(--muted);font-size:13px;margin-top:5px}
.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(240px,1fr));gap:12px}
.card{display:grid;gap:8px;min-height:142px;padding:14px;border:1px solid var(--border);border-radius:8px;background:linear-gradient(180deg,var(--panel2),var(--panel));color:inherit;text-decoration:none}
.card:hover{border-color:color-mix(in srgb,var(--accent) 50%,var(--border))}
.row{display:flex;align-items:center;gap:8px}
.icon{display:inline-grid;place-items:center;width:28px;height:28px;border-radius:7px;background:color-mix(in srgb,var(--accent) 14%,transparent);color:var(--accent);font-weight:800}
.title{font-weight:800}
.desc{font-size:12.5px;color:var(--muted);line-height:1.45}
.chips{display:flex;flex-wrap:wrap;gap:5px;margin-top:auto}
.chip{font-size:12px;letter-spacing:.08em;text-transform:uppercase;color:var(--muted);border:1px solid var(--border);border-radius:999px;padding:3px 7px}
.status{font-size:12px;color:var(--muted)}
</style>
</head>
<body>
<main class="shell">
  <div class="top">
    <div>
      <h1>Labby Apps</h1>
      <div class="sub">Operator workspaces backed by the Labby action registry.</div>
    </div>
    <div class="status" id="status">Loading...</div>
  </div>
  <section class="grid" id="apps"></section>
</main>
<script src="/apps/assets/labby-app-host.js"></script>
<script>
const apps=document.getElementById("apps");
const status=document.getElementById("status");
function esc(value){return String(value??"").replace(/[&<>"']/g,c=>({"&":"&amp;","<":"&lt;",">":"&gt;","\"":"&quot;","'":"&#39;"}[c]));}
function iconGlyph(icon){return icon==="activity"?"↯":"▣";}
function appPath(value){
  const path=String(value??"");
  return path==="/apps"||path.startsWith("/apps/")?path:"/apps";
}
async function load(){
  try{
    const res=await fetch("/v1/apps/manifest",{headers:{"Accept":"application/json"},credentials:"same-origin"});
    const body=await res.json();
    if(!res.ok)throw new Error(body.message||body.kind||`HTTP ${res.status}`);
    apps.innerHTML=(body.apps||[]).map(app=>`<a class="card" href="${esc(appPath(app.browser_path))}"><div class="row"><span class="icon">${esc(iconGlyph(app.icon))}</span><span class="title">${esc(app.title)}</span></div><div class="desc">${esc(app.description)}</div><div class="chips"><span class="chip">${esc(app.kind)}</span>${(app.required_scopes||[]).map(scope=>`<span class="chip">${esc(scope)}</span>`).join("")}</div></a>`).join("");
    status.textContent=`${(body.apps||[]).length} apps`;
  }catch(err){
    status.textContent=(err&&err.message)||"Failed";
    apps.innerHTML="";
  }
}
load();
</script>
</body>
</html>"#;
