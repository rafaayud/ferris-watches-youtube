//! Driving adapter: MCP over Streamable HTTP, stateless JSON responses (no SSE stream).
//! Two tools wrap the same job API the HTTP routes use.

use crate::http::{JobState, Shared, Submit, submit, wait};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

pub async fn handle(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(msg): Json<Value>,
) -> Response {
    // DNS-rebinding guard required by the MCP spec for local servers.
    if let Some(origin) = headers.get("origin").and_then(|o| o.to_str().ok()) {
        let host = origin
            .split("://")
            .nth(1)
            .unwrap_or("")
            .split([':', '/'])
            .next()
            .unwrap_or("");
        if !matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let Some(id) = msg.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response(); // notification
    };
    let method = msg["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "youtube-transcriber", "version": env!("CARGO_PKG_VERSION") },
            "instructions": "Transcribe a video URL to markdown. Call transcribe_video, then get_transcript with wait_secs until state is done. Screenshots are off unless asked for; captions are used when the video has them."
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => Ok(call(&app, &msg["params"]).await),
        _ => Err(json!({ "code": -32601, "message": format!("method not found: {method}") })),
    };
    let body = match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
    };
    Json(body).into_response()
}

fn tools() -> Value {
    let wait = json!({ "type": "integer", "description": "Seconds to wait for completion before returning (max 600).", "default": 0 });
    let include = json!({ "type": "boolean", "description": "Include the markdown text when done.", "default": true });
    json!([
        {
            "name": "transcribe_video",
            "description": "Start (or reuse) a transcript of a YouTube/yt-dlp URL. Returns the job; markdown lands in transcript.md with screenshots in frames/.",
            "inputSchema": {
                "type": "object",
                "required": ["url"],
                "properties": {
                    "url": { "type": "string" },
                    "screenshots": { "type": "boolean", "default": false, "description": "Embed frames whose picture changed. Ask the user; slides are often not needed." },
                    "pdf": { "type": "boolean", "default": false, "description": "Also compile transcript.pdf via pandoc + XeLaTeX." },
                    "delete_media": { "type": "boolean", "default": true },
                    "use_captions": { "type": "boolean", "default": true, "description": "Use the video's human-made captions instead of Whisper when present." },
                    "language": { "type": "string", "description": "ISO code; default auto." },
                    "interval_secs": { "type": "integer", "default": 5 },
                    "crop_left": { "type": "number", "default": 0, "description": "Left share of the frame ignored for change detection (speaker inset)." },
                    "min_changed": { "type": "number", "default": 0.003 },
                    "max_frames": { "type": "integer", "default": 300 },
                    "force": { "type": "boolean", "default": false, "description": "Ignore a cached transcript." },
                    "wait_secs": wait,
                    "include_markdown": include
                }
            }
        },
        {
            "name": "get_transcript",
            "description": "Status of a transcript job by video id; includes the markdown once done.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": { "id": { "type": "string" }, "wait_secs": wait, "include_markdown": include }
            }
        }
    ])
}

async fn call(app: &Shared, params: &Value) -> Value {
    let (text, failed) = run_tool(app, params)
        .await
        .unwrap_or_else(|error| (error, true));
    json!({ "content": [{ "type": "text", "text": text }], "isError": failed })
}

async fn run_tool(app: &Shared, params: &Value) -> Result<(String, bool), String> {
    let args = &params["arguments"];
    let wait_secs = args["wait_secs"].as_u64().unwrap_or(0);
    let include = args["include_markdown"].as_bool().unwrap_or(true);
    let job = match params["name"].as_str().unwrap_or_default() {
        "transcribe_video" => {
            let mut request = args.clone();
            if let Some(fields) = request.as_object_mut() {
                fields.remove("wait_secs");
                fields.remove("include_markdown");
            }
            let req = serde_json::from_value::<Submit>(request)
                .map_err(|e| format!("bad arguments: {e}"))?;
            submit(app.clone(), req).await
        }
        "get_transcript" => app.status(args["id"].as_str().ok_or("missing id")?),
        other => return Err(format!("unknown tool {other}")),
    }
    .map_err(|e| e.1)?;
    let job = wait(app, job, wait_secs).await.map_err(|e| e.1)?;
    let mut text = serde_json::to_string_pretty(&job).map_err(|e| e.to_string())?;
    if include && job.state == JobState::Done {
        text.push_str("\n\n---\n\n");
        text.push_str(&app.markdown(&job).map_err(|e| e.1)?);
    }
    Ok((text, job.state == JobState::Failed))
}
