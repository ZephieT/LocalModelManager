//! Bridges Anthropic Messages (`/v1/messages`) requests onto OpenAI-compatible
//! `/v1/chat/completions` engines (for example `mlx-lm`, KoboldCpp, or external
//! Ollama / LM Studio servers) when an engine has no native Anthropic endpoint.

use serde_json::{json, Value};

/// Translates an Anthropic Messages request body into an OpenAI Chat Completions body.
/// Preserves system prompts, multimodal base64 images, tool definitions, tool_use /
/// tool_result turns, sampling parameters, and gateway-translated reasoning controls.
pub(crate) fn to_openai(v: &Value, upstream_model: &str, reasoning: Option<&Value>) -> Result<Value, String> {
    let mut messages: Vec<Value> = Vec::new();

    if let Some(sys) = v.get("system") {
        let text = collect_text(sys);
        if !text.is_empty() {
            messages.push(json!({"role": "system", "content": text}));
        }
    }

    let raw_messages = v.get("messages").and_then(Value::as_array).ok_or_else(|| "messages must be an array".to_string())?;
    for msg in raw_messages {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
        match msg.get("content") {
            Some(Value::String(s)) => {
                messages.push(json!({"role": role, "content": s}));
            }
            Some(Value::Array(blocks)) => {
                if role == "assistant" {
                    let mut text = String::new();
                    let mut tool_calls = Vec::new();
                    for b in blocks {
                        match b.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(t) = b.get("text").and_then(Value::as_str) {
                                    text.push_str(t);
                                }
                            }
                            Some("tool_use") => {
                                let id = b.get("id").and_then(Value::as_str).unwrap_or("call_0");
                                let name = b.get("name").and_then(Value::as_str).unwrap_or("");
                                let args = serde_json::to_string(b.get("input").unwrap_or(&json!({}))).unwrap_or_else(|_| "{}".into());
                                tool_calls.push(json!({
                                    "id": id,
                                    "type": "function",
                                    "function": {"name": name, "arguments": args},
                                }));
                            }
                            // Thinking blocks from earlier turns are omitted on input.
                            _ => {}
                        }
                    }
                    let mut out = json!({"role": "assistant"});
                    if !text.is_empty() || tool_calls.is_empty() {
                        out["content"] = Value::String(text);
                    } else {
                        out["content"] = Value::Null;
                    }
                    if !tool_calls.is_empty() {
                        out["tool_calls"] = Value::Array(tool_calls);
                    }
                    messages.push(out);
                } else {
                    // Tool results come first in a user turn and have to follow their calls
                    // directly. A tool message only carries text, so its images go into the
                    // user message after them.
                    let mut parts: Vec<Value> = Vec::new();
                    for b in blocks {
                        match b.get("type").and_then(Value::as_str) {
                            Some("tool_result") => {
                                let call_id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("call_0");
                                let content = b.get("content").unwrap_or(&Value::Null);
                                messages.push(json!({"role": "tool", "tool_call_id": call_id, "content": collect_text(content)}));
                                parts.extend(content.as_array().into_iter().flatten().filter_map(image_part));
                            }
                            Some("text") => {
                                if let Some(t) = b.get("text").and_then(Value::as_str) {
                                    parts.push(json!({"type": "text", "text": t}));
                                }
                            }
                            _ => parts.extend(image_part(b)),
                        }
                    }
                    match parts.as_slice() {
                        [] => {}
                        [only] if only["type"] == "text" => messages.push(json!({"role": role, "content": only["text"]})),
                        _ => messages.push(json!({"role": role, "content": parts})),
                    }
                }
            }
            _ => {
                messages.push(json!({"role": role, "content": ""}));
            }
        }
    }

    let stream = v.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let mut out = json!({
        "model": upstream_model,
        "messages": messages,
        "stream": stream,
    });
    if stream {
        out["stream_options"] = json!({"include_usage": true});
    }
    for (from, to) in
        [("max_tokens", "max_tokens"), ("temperature", "temperature"), ("top_p", "top_p"), ("top_k", "top_k"), ("stop_sequences", "stop")]
    {
        if let Some(val) = v.get(from).filter(|x| !x.is_null()) {
            out[to] = val.clone();
        }
    }
    if let Some(tools) = v.get("tools").and_then(Value::as_array).filter(|t| !t.is_empty()) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let name = t.get("name").and_then(Value::as_str)?;
                let mut f = json!({"name": name});
                if let Some(desc) = t.get("description").and_then(Value::as_str) {
                    f["description"] = Value::String(desc.to_string());
                }
                if let Some(schema) = t.get("input_schema") {
                    f["parameters"] = schema.clone();
                }
                Some(json!({"type": "function", "function": f}))
            })
            .collect();
        if !converted.is_empty() {
            out["tools"] = Value::Array(converted);
        }
    }
    if let Some(tc) = v.get("tool_choice") {
        match tc.get("type").and_then(Value::as_str) {
            Some("auto") => out["tool_choice"] = json!("auto"),
            Some("any") => out["tool_choice"] = json!("required"),
            Some("none") => out["tool_choice"] = json!("none"),
            Some("tool") => {
                if let Some(name) = tc.get("name").and_then(Value::as_str) {
                    out["tool_choice"] = json!({"type": "function", "function": {"name": name}});
                }
            }
            _ => {}
        }
    }
    if let Some(Value::Object(opts)) = reasoning {
        if let Some(obj) = out.as_object_mut() {
            for (k, val) in opts {
                obj.insert(k.clone(), val.clone());
            }
        }
    }
    Ok(out)
}

/// An Anthropic image block as an OpenAI content part; None for any other block.
fn image_part(block: &Value) -> Option<Value> {
    if block["type"] != "image" {
        return None;
    }
    let source = &block["source"];
    let url = if source["type"] == "base64" {
        format!("data:{};base64,{}", source["media_type"].as_str().unwrap_or("image/png"), source["data"].as_str()?)
    } else {
        source["url"].as_str()?.to_string()
    };
    Some(json!({"type": "image_url", "image_url": {"url": url}}))
}

fn collect_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                if let Some(s) = item.as_str() {
                    Some(s)
                } else if item.get("type").and_then(Value::as_str) == Some("text") {
                    item.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn map_stop_reason(reason: Option<&str>, has_tools: bool) -> &'static str {
    match reason {
        Some("tool_calls" | "function_call") => "tool_use",
        Some("length") => "max_tokens",
        Some("stop") | None if has_tools => "tool_use",
        _ => "end_turn",
    }
}

fn usage_to_anthropic(u: &Value) -> Value {
    let prompt = u["prompt_tokens"].as_u64().unwrap_or(0);
    let cached = u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
    let uncached = prompt.saturating_sub(cached);
    let output = u["completion_tokens"].as_u64().unwrap_or(0);
    let mut out = json!({"input_tokens": uncached, "output_tokens": output});
    if cached > 0 {
        out["cache_read_input_tokens"] = json!(cached);
    }
    out
}

/// Converts a non-streaming OpenAI Chat Completions JSON reply into an Anthropic Message.
pub(crate) fn from_openai_json(v: &Value, requested_model: &str) -> Value {
    let choice = &v["choices"][0];
    let msg = &choice["message"];
    let mut content: Vec<Value> = Vec::new();
    if let Some(thinking) = msg["reasoning_content"].as_str().or(msg["reasoning"].as_str()).filter(|s| !s.is_empty()) {
        content.push(json!({"type": "thinking", "thinking": thinking, "signature": ""}));
    }
    if let Some(text) = msg["content"].as_str().filter(|s| !s.is_empty()) {
        content.push(json!({"type": "text", "text": text}));
    }
    let mut has_tools = false;
    if let Some(calls) = msg["tool_calls"].as_array() {
        for c in calls {
            has_tools = true;
            let id = tool_id(c);
            let name = c["function"]["name"].as_str().unwrap_or("");
            let input: Value = c["function"]["arguments"]
                .as_str()
                .and_then(|s| serde_json::from_str(s).ok())
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            content.push(json!({"type": "tool_use", "id": id, "name": name, "input": input}));
        }
    }
    if content.is_empty() {
        content.push(json!({"type": "text", "text": ""}));
    }
    let stop_reason = map_stop_reason(choice["finish_reason"].as_str(), has_tools);
    let id = v["id"].as_str().map(|s| format!("msg_{s}")).unwrap_or_else(|| format!("msg_{}", uuid::Uuid::new_v4().simple()));
    json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": requested_model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": usage_to_anthropic(&v["usage"]),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Thinking,
    Text,
    /// Position in `StreamBridge::tools`.
    Tool(usize),
}

struct ToolCall {
    index: Option<u64>,
    id: String,
}

/// Clients match results to calls by id across the whole conversation, so an id we make
/// up must not come back in a later answer.
fn tool_id(call: &Value) -> String {
    call["id"].as_str().filter(|s| !s.is_empty()).map_or_else(|| format!("toolu_{}", uuid::Uuid::new_v4().simple()), str::to_string)
}

/// Converts an OpenAI Chat Completions SSE stream into Anthropic Messages SSE events.
pub(crate) struct StreamBridge {
    id: String,
    model: String,
    /// A shared device: engine errors may hold paths, so it only gets fixed text.
    remote: bool,
    started: bool,
    finished: bool,
    buf: Vec<u8>,
    block_index: usize,
    open_block: Option<BlockKind>,
    tools: Vec<ToolCall>,
    stop_reason: Option<String>,
    input_tokens: u64,
    cached_tokens: u64,
    output_tokens: u64,
}

impl StreamBridge {
    pub(crate) fn new(requested_model: String, remote: bool) -> Self {
        Self {
            id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
            model: requested_model,
            remote,
            started: false,
            finished: false,
            buf: Vec::new(),
            block_index: 0,
            open_block: None,
            tools: Vec::new(),
            stop_reason: None,
            input_tokens: 0,
            cached_tokens: 0,
            output_tokens: 0,
        }
    }

    fn emit(out: &mut String, event: &str, data: &Value) {
        out.push_str("event: ");
        out.push_str(event);
        out.push_str("\ndata: ");
        out.push_str(&data.to_string());
        out.push_str("\n\n");
    }

    fn ensure_started(&mut self, out: &mut String) {
        if self.started {
            return;
        }
        self.started = true;
        Self::emit(
            out,
            "message_start",
            &json!({
                "type": "message_start",
                "message": {
                    "id": self.id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.model,
                    "content": [],
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": {"input_tokens": self.input_tokens, "output_tokens": 0}
                }
            }),
        );
    }

    fn close_block(&mut self, out: &mut String) {
        if self.open_block.take().is_some() {
            Self::emit(out, "content_block_stop", &json!({"type": "content_block_stop", "index": self.block_index}));
            self.block_index += 1;
        }
    }

    fn open(&mut self, out: &mut String, kind: BlockKind, block: Value) {
        if self.open_block == Some(kind) {
            return;
        }
        self.close_block(out);
        self.open_block = Some(kind);
        Self::emit(out, "content_block_start", &json!({"type": "content_block_start", "index": self.block_index, "content_block": block}));
    }

    /// Feeds raw OpenAI SSE bytes and returns translated Anthropic SSE bytes to forward.
    pub(crate) fn feed(&mut self, bytes: &[u8], tracker: &mut crate::monitor::Tracker) -> Vec<u8> {
        self.buf.extend_from_slice(bytes);
        let mut out = String::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            self.line(&line, tracker, &mut out);
        }
        out.into_bytes()
    }

    fn line(&mut self, line: &[u8], tracker: &mut crate::monitor::Tracker, out: &mut String) {
        let line = String::from_utf8_lossy(line);
        let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else { return };
        if data == "[DONE]" {
            tracker.complete();
            self.finish_into(out);
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else { return };
        tracker.observe(&v);
        if self.finished {
            return;
        }
        if crate::server::engine_error(&v) {
            let message = if self.remote { "inference request failed".into() } else { crate::monitor::error_text(Some(&v), b"") };
            self.fail_into(&message, out);
            return;
        }
        self.process_chunk(&v, out);
    }

    /// Ends the answer with Anthropic's error event, so the client doesn't take what it has for a whole answer.
    fn fail_into(&mut self, message: &str, out: &mut String) {
        self.finished = true;
        Self::emit(out, "error", &json!({"type": "error", "error": {"type": "api_error", "message": message}}));
    }

    fn process_chunk(&mut self, v: &Value, out: &mut String) {
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            let prompt = u["prompt_tokens"].as_u64().unwrap_or(0);
            let cached = u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
            if prompt > 0 {
                self.input_tokens = prompt.saturating_sub(cached);
                self.cached_tokens = cached;
            }
            if let Some(o) = u["completion_tokens"].as_u64() {
                self.output_tokens = o;
            }
        }
        let ch = &v["choices"][0];
        let delta = &ch["delta"];
        if let Some(thinking) = delta["reasoning_content"].as_str().or(delta["reasoning"].as_str()).filter(|s| !s.is_empty()) {
            self.ensure_started(out);
            self.open(out, BlockKind::Thinking, json!({"type": "thinking", "thinking": "", "signature": ""}));
            Self::emit(
                out,
                "content_block_delta",
                &json!({"type": "content_block_delta", "index": self.block_index, "delta": {"type": "thinking_delta", "thinking": thinking}}),
            );
        }
        if let Some(text) = delta["content"].as_str().filter(|s| !s.is_empty()) {
            self.ensure_started(out);
            self.open(out, BlockKind::Text, json!({"type": "text", "text": ""}));
            Self::emit(
                out,
                "content_block_delta",
                &json!({"type": "content_block_delta", "index": self.block_index, "delta": {"type": "text_delta", "text": text}}),
            );
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for c in calls {
                let partial = c["function"]["arguments"].as_str().filter(|s| !s.is_empty());
                let known = self.known_tool(c);
                let at = known.unwrap_or(self.tools.len());
                if known.is_none() {
                    let id = tool_id(c);
                    let name = c["function"]["name"].as_str().unwrap_or("");
                    self.ensure_started(out);
                    self.open(out, BlockKind::Tool(at), json!({"type": "tool_use", "id": id, "name": name, "input": {}}));
                    self.tools.push(ToolCall { index: c["index"].as_u64(), id });
                } else if self.open_block != Some(BlockKind::Tool(at)) {
                    if partial.is_none() {
                        continue;
                    }
                    // Anthropic streams one block after the other, so a finished call can't be
                    // continued. Dropping the piece would run the tool with broken arguments.
                    self.fail_into("engine mixed the pieces of parallel tool calls", out);
                    return;
                }
                if let Some(partial) = partial {
                    Self::emit(
                        out,
                        "content_block_delta",
                        &json!({"type": "content_block_delta", "index": self.block_index, "delta": {"type": "input_json_delta", "partial_json": partial}}),
                    );
                }
            }
        }
        if let Some(reason) = ch["finish_reason"].as_str() {
            self.stop_reason = Some(reason.to_string());
        }
    }

    /// Which call a piece belongs to; None starts a new one. The index alone doesn't tell:
    /// older Ollama versions send 0 for every call, older mlx-lm ones neither index nor id.
    fn known_tool(&self, call: &Value) -> Option<usize> {
        let index = call["index"].as_u64();
        let id = call["id"].as_str().filter(|s| !s.is_empty());
        let named = call["function"]["name"].as_str().is_some_and(|s| !s.is_empty());
        let at = match (index, id) {
            (Some(_), _) => self.tools.iter().rposition(|t| t.index == index)?,
            (None, Some(id)) => self.tools.iter().rposition(|t| t.id == id)?,
            (None, None) => self.tools.len().checked_sub(1)?,
        };
        let another = named && id.map_or(index.is_none(), |id| id != self.tools[at].id);
        (!another).then_some(at)
    }

    fn finish_into(&mut self, out: &mut String) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.ensure_started(out);
        self.close_block(out);
        let mut usage = json!({"output_tokens": self.output_tokens});
        if self.input_tokens > 0 {
            usage["input_tokens"] = json!(self.input_tokens);
        }
        if self.cached_tokens > 0 {
            usage["cache_read_input_tokens"] = json!(self.cached_tokens);
        }
        let reason = map_stop_reason(self.stop_reason.as_deref(), !self.tools.is_empty());
        Self::emit(
            out,
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": reason, "stop_sequence": Value::Null}, "usage": usage}),
        );
        Self::emit(out, "message_stop", &json!({"type": "message_stop"}));
    }

    /// The engine closed the connection. Some leave out `[DONE]` or the last line break,
    /// but without a finish reason the answer was cut off.
    pub(crate) fn end(&mut self, tracker: &mut crate::monitor::Tracker) -> Vec<u8> {
        let mut out = String::new();
        let rest = std::mem::take(&mut self.buf);
        self.line(&rest, tracker, &mut out);
        if self.stop_reason.is_some() {
            self.finish_into(&mut out);
        } else if !self.finished {
            const EARLY: &str = "engine ended the answer early";
            tracker.fail(EARLY);
            self.fail_into(EARLY, &mut out);
        }
        out.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn converts_anthropic_request_with_system_tools_images_and_tool_results() {
        let req = json!({
            "model": "m",
            "max_tokens": 256,
            "system": [{"type": "text", "text": "Be concise."}],
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "Look"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "QUJD"}}
                ]},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "hmm"},
                    {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {"path": "a.txt"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "hello"},
                    {"type": "text", "text": "Continue"}
                ]}
            ],
            "tools": [{"name": "read", "description": "Read a file", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "tool", "name": "read"},
            "stop_sequences": ["END"],
            "stream": true
        });
        let reasoning = json!({"chat_template_kwargs": {"enable_thinking": false}});
        let oa = to_openai(&req, "upstream-m", Some(&reasoning)).unwrap();
        assert_eq!(oa["model"], "upstream-m");
        assert_eq!(oa["stream_options"]["include_usage"], true);
        assert_eq!(oa["stop"], json!(["END"]));
        assert_eq!(oa["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(oa["tool_choice"]["function"]["name"], "read");
        let msgs = oa["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 5);
        assert_eq!(msgs[0], json!({"role": "system", "content": "Be concise."}));
        assert_eq!(msgs[1]["content"][1]["image_url"]["url"], "data:image/jpeg;base64,QUJD");
        assert_eq!(msgs[2]["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(msgs[3], json!({"role": "tool", "tool_call_id": "toolu_1", "content": "hello"}));
        assert_eq!(msgs[4], json!({"role": "user", "content": "Continue"}));
    }

    #[test]
    fn converts_openai_json_and_sse_stream_to_anthropic_events() {
        let oa = json!({
            "id": "chatcmpl-1",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "reasoning_content": "plan",
                    "content": "done",
                    "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "ls", "arguments": "{\"dir\":\".\"}"}}]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 100, "completion_tokens": 25, "prompt_tokens_details": {"cached_tokens": 80}}
        });
        let msg = from_openai_json(&oa, "local-m");
        assert_eq!(msg["stop_reason"], "tool_use");
        assert_eq!(msg["usage"], json!({"input_tokens": 20, "cache_read_input_tokens": 80, "output_tokens": 25}));
        assert_eq!(msg["content"][0]["type"], "thinking");
        assert_eq!(msg["content"][1]["type"], "text");
        assert_eq!(msg["content"][2]["type"], "tool_use");
        assert_eq!(msg["content"][2]["input"]["dir"], ".");

        let mon = Arc::new(crate::monitor::Monitor::default());
        let mut tracker = mon.begin("anthropic", "/v1/messages", true);
        let mut bridge = StreamBridge::new("local-m".into(), false);
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_9\",\"function\":{\"name\":\"get\",\"arguments\":\"{\\\"k\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":10}}\n\n",
            "data: [DONE]\n\n"
        );
        let out = String::from_utf8(bridge.feed(sse.as_bytes(), &mut tracker)).unwrap();
        assert!(out.contains("event: message_start"));
        assert!(out.contains("thinking_delta"));
        assert!(out.contains("text_delta"));
        assert!(out.contains("input_json_delta"));
        assert!(out.contains("\"stop_reason\":\"tool_use\""));
        assert!(out.contains("event: message_stop"));
        tracker.set_status(200);
        tracker.finish();
        let rec = mon.view().last.unwrap();
        assert_eq!((rec.prompt_tokens, rec.completion_tokens), (Some(50), Some(10)));
    }

    fn bridge(parts: &[&[u8]]) -> Vec<Value> {
        let mon = Arc::new(crate::monitor::Monitor::default());
        let mut tracker = mon.begin("anthropic", "/v1/messages", true);
        let mut bridge = StreamBridge::new("local-m".into(), true);
        let mut out = Vec::new();
        for part in parts {
            out.extend(bridge.feed(part, &mut tracker));
        }
        out.extend(bridge.end(&mut tracker));
        events(&out)
    }

    /// The events, after checking what every Anthropic client relies on: one open block at
    /// a time, indexes without gaps, `event:` and `type` agree, nothing after the end.
    fn events(raw: &[u8]) -> Vec<Value> {
        let text = std::str::from_utf8(raw).unwrap();
        let mut out: Vec<Value> = Vec::new();
        let (mut open, mut next) = (None, 0);
        for block in text.split_terminator("\n\n") {
            let (name, data) = block.split_once('\n').unwrap();
            let v: Value = serde_json::from_str(data.strip_prefix("data: ").unwrap()).unwrap();
            assert_eq!(name.strip_prefix("event: "), v["type"].as_str());
            assert!(!out.last().is_some_and(|l| matches!(l["type"].as_str(), Some("message_stop" | "error"))), "after the end: {v}");
            match v["type"].as_str().unwrap() {
                "message_start" => assert!(out.is_empty()),
                "content_block_start" => {
                    assert_eq!((open, v["index"].as_u64()), (None, Some(next)));
                    open = Some(next);
                    next += 1;
                }
                "content_block_delta" => assert_eq!(v["index"].as_u64(), open),
                "content_block_stop" => assert_eq!(v["index"].as_u64(), open.take()),
                "message_delta" | "message_stop" => assert_eq!(open, None),
                "error" => {}
                other => panic!("unexpected {other}"),
            }
            out.push(v);
        }
        out
    }

    fn sse(chunks: &[Value]) -> Vec<u8> {
        chunks.iter().map(|c| format!("data: {c}\n\n")).collect::<String>().into_bytes()
    }

    fn tool(call: Value) -> Value {
        json!({"choices": [{"delta": {"tool_calls": [call]}}]})
    }

    fn stop(reason: &str) -> Value {
        json!({"choices": [{"delta": {}, "finish_reason": reason}]})
    }

    /// (id, name, arguments) of each tool_use block.
    fn tools(events: &[Value]) -> Vec<(String, String, String)> {
        let mut out: Vec<(String, String, String)> = Vec::new();
        for e in events {
            if e["content_block"]["type"] == "tool_use" {
                let field = |k: &str| e["content_block"][k].as_str().unwrap().to_string();
                out.push((field("id"), field("name"), String::new()));
            }
            if let Some(part) = e["delta"]["partial_json"].as_str() {
                out.last_mut().unwrap().2.push_str(part);
            }
        }
        out
    }

    #[test]
    fn a_stream_cut_anywhere_gives_the_same_events() {
        let whole = sse(&[
            json!({"choices": [{"delta": {"reasoning_content": "想一想"}}]}),
            json!({"choices": [{"delta": {"content": "你好，"}}]}),
            json!({"choices": [{"delta": {"content": "世界🌏"}}]}),
            tool(json!({"index": 0, "id": "call_a", "function": {"name": "读", "arguments": "{\"p\":\"文"}})),
            tool(json!({"index": 0, "function": {"arguments": "件\"}"}})),
            tool(json!({"index": 1, "id": "call_b", "function": {"name": "ls", "arguments": "{}"}})),
            stop("tool_calls"),
            json!({"choices": [], "usage": {"prompt_tokens": 9, "completion_tokens": 7}}),
        ]);
        let mut whole = whole;
        whole.extend_from_slice(b"data: [DONE]\n\n");
        let strip = |mut events: Vec<Value>| {
            events[0]["message"]["id"] = Value::Null;
            events
        };
        let want = strip(bridge(&[&whole]));
        assert_eq!(tools(&want), [("call_a".into(), "读".into(), "{\"p\":\"文件\"}".into()), ("call_b".into(), "ls".into(), "{}".into())]);
        let bytes: Vec<&[u8]> = whole.chunks(1).collect();
        assert_eq!(strip(bridge(&bytes)), want);
        // CRLF line ends, comments and event names are part of SSE too.
        let crlf = String::from_utf8(whole.clone()).unwrap().replace('\n', "\r\n");
        assert_eq!(strip(bridge(&[b": ping\r\n\r\nevent: x\r\n", crlf.as_bytes()])), want);
    }

    #[test]
    fn a_failed_or_cut_off_stream_does_not_end_like_a_whole_answer() {
        let text = json!({"choices": [{"delta": {"content": "half"}}]});
        // The engine reports an error after it began to answer.
        let failed = bridge(&[&sse(&[text.clone(), json!({"error": {"message": "/private/path: out of memory"}})]), b"data: [DONE]\n\n"]);
        assert_eq!(failed.last().unwrap()["type"], "error", "{failed:?}");
        assert!(!failed.iter().any(|e| e["type"] == "message_stop" || e.to_string().contains("/private")), "{failed:?}");
        // The connection closes without a finish_reason or [DONE], or before anything came.
        for cut in [bridge(&[&sse(std::slice::from_ref(&text))]), bridge(&[]), bridge(&[b"{\"detail\":\"not a stream\"}"])] {
            assert_eq!(cut.last().map(|e| e["type"].clone()), Some(json!("error")), "{cut:?}");
        }
        // Some servers never send [DONE], or leave out the last line break.
        let whole = bridge(&[&sse(&[text.clone(), stop("length")])]);
        assert_eq!(whole[whole.len() - 2]["delta"]["stop_reason"], "max_tokens");
        let raw = [sse(&[text]), format!("data: {}", stop("stop")).into_bytes()].concat();
        let whole = bridge(&[&raw]);
        assert_eq!(whole[whole.len() - 2]["delta"]["stop_reason"], "end_turn");
    }

    #[test]
    fn parallel_tool_calls_stay_apart_without_a_usable_index() {
        // Every call with index 0 (older Ollama), or no index and no id (older mlx-lm).
        let same = bridge(&[&sse(&[
            tool(json!({"index": 0, "id": "call_a", "function": {"name": "read", "arguments": "{\"p\":1}"}})),
            tool(json!({"index": 0, "id": "call_b", "function": {"name": "read", "arguments": "{\"p\":2}"}})),
            stop("tool_calls"),
        ])]);
        let calls = tools(&same);
        assert_eq!(
            calls.iter().map(|c| (c.0.as_str(), c.2.as_str())).collect::<Vec<_>>(),
            [("call_a", "{\"p\":1}"), ("call_b", "{\"p\":2}")]
        );
        let bare = bridge(&[&sse(&[
            json!({"choices": [{"delta": {"tool_calls": [
                {"id": null, "type": "function", "function": {"name": "read", "arguments": "{\"p\":1}"}},
                {"id": null, "type": "function", "function": {"name": "ls", "arguments": "{}"}}
            ]}}]}),
            stop("tool_calls"),
        ])]);
        let calls = tools(&bare);
        assert_eq!(calls.iter().map(|c| (c.1.as_str(), c.2.as_str())).collect::<Vec<_>>(), [("read", "{\"p\":1}"), ("ls", "{}")]);
        assert_ne!(calls[0].0, calls[1].0);
        // Repeating the id with every piece doesn't start a new call.
        let repeated = bridge(&[&sse(&[
            tool(json!({"index": 0, "id": "call_a", "function": {"name": "read", "arguments": "{\"p\""}})),
            tool(json!({"index": 0, "id": "call_a", "function": {"name": "read", "arguments": ":1}"}})),
            stop("tool_calls"),
        ])]);
        assert_eq!(tools(&repeated), [("call_a".into(), "read".into(), "{\"p\":1}".into())]);
        // An empty last piece for a finished call is no new call.
        let trailing = bridge(&[&sse(&[
            tool(json!({"index": 0, "id": "call_a", "function": {"name": "read", "arguments": "{}"}})),
            tool(json!({"index": 1, "id": "call_b", "function": {"name": "ls", "arguments": "{}"}})),
            tool(json!({"index": 0, "function": {"arguments": ""}})),
            stop("tool_calls"),
        ])]);
        assert_eq!(tools(&trailing).len(), 2, "{trailing:?}");
    }

    #[test]
    fn made_up_tool_ids_differ_between_answers() {
        let reply = json!({"choices": [{"message": {"tool_calls": [{"id": "", "function": {"name": "ls", "arguments": "{}"}}]}, "finish_reason": "stop"}]});
        let id = || from_openai_json(&reply, "m")["content"][0]["id"].as_str().unwrap().to_string();
        assert!(!id().is_empty());
        assert_ne!(id(), id());
        let stream = || {
            tools(&bridge(&[&sse(&[tool(json!({"index": 0, "function": {"name": "ls", "arguments": "{}"}})), stop("stop")])]))[0].0.clone()
        };
        assert_ne!(stream(), stream());
    }

    #[test]
    fn thinking_blocks_have_the_signature_field_clients_expect() {
        let reply = json!({"choices": [{"message": {"reasoning_content": "hm", "content": "ok"}, "finish_reason": "stop"}]});
        assert_eq!(from_openai_json(&reply, "m")["content"][0], json!({"type": "thinking", "thinking": "hm", "signature": ""}));
        let events = bridge(&[&sse(&[json!({"choices": [{"delta": {"reasoning_content": "hm"}}]}), stop("stop")])]);
        assert_eq!(events[1]["content_block"], json!({"type": "thinking", "thinking": "", "signature": ""}));
    }

    #[test]
    fn images_in_tool_results_reach_the_model() {
        let image = |data: &str| json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": data}});
        let req = json!({"messages": [
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "a", "name": "read", "input": {}},
                {"type": "tool_use", "id": "b", "name": "read", "input": {}}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "a", "content": [{"type": "text", "text": "shot"}, image("QQ==")]},
                {"type": "tool_result", "tool_use_id": "b", "content": "plain"},
                {"type": "text", "text": "What is it?"}
            ]}
        ]});
        let oa = to_openai(&req, "m", None).unwrap();
        // The tool answers must follow the calls directly; a tool message can only carry text.
        assert_eq!(oa["messages"][1], json!({"role": "tool", "tool_call_id": "a", "content": "shot"}));
        assert_eq!(oa["messages"][2], json!({"role": "tool", "tool_call_id": "b", "content": "plain"}));
        assert_eq!(
            oa["messages"][3],
            json!({"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,QQ=="}},
                {"type": "text", "text": "What is it?"}
            ]})
        );
        assert_eq!(oa["messages"].as_array().unwrap().len(), 4);
    }
}
