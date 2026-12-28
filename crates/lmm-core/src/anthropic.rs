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
                    // User turn may interleave tool_result blocks and normal text/image parts.
                    let mut user_parts: Vec<Value> = Vec::new();
                    let flush_user = |parts: &mut Vec<Value>, out: &mut Vec<Value>| {
                        if parts.is_empty() {
                            return;
                        }
                        if parts.len() == 1 && parts[0]["type"] == "text" {
                            out.push(json!({"role": role, "content": parts[0]["text"]}));
                        } else {
                            out.push(json!({"role": role, "content": Value::Array(parts.clone())}));
                        }
                        parts.clear();
                    };
                    for b in blocks {
                        match b.get("type").and_then(Value::as_str) {
                            Some("tool_result") => {
                                flush_user(&mut user_parts, &mut messages);
                                let call_id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("call_0");
                                let content = match b.get("content") {
                                    Some(Value::String(s)) => s.clone(),
                                    Some(other) => collect_text(other),
                                    None => String::new(),
                                };
                                messages.push(json!({
                                    "role": "tool",
                                    "tool_call_id": call_id,
                                    "content": content,
                                }));
                            }
                            Some("text") => {
                                if let Some(t) = b.get("text").and_then(Value::as_str) {
                                    user_parts.push(json!({"type": "text", "text": t}));
                                }
                            }
                            Some("image") => {
                                if let Some(src) = b.get("source") {
                                    if src.get("type").and_then(Value::as_str) == Some("base64") {
                                        let media = src.get("media_type").and_then(Value::as_str).unwrap_or("image/png");
                                        if let Some(data) = src.get("data").and_then(Value::as_str) {
                                            user_parts.push(json!({
                                                "type": "image_url",
                                                "image_url": {"url": format!("data:{media};base64,{data}")}
                                            }));
                                        }
                                    } else if let Some(url) = src.get("url").and_then(Value::as_str) {
                                        user_parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    flush_user(&mut user_parts, &mut messages);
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
        Some("stop") if has_tools => "tool_use",
        Some("stop") | None => "end_turn",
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
        content.push(json!({"type": "thinking", "thinking": thinking}));
    }
    if let Some(text) = msg["content"].as_str().filter(|s| !s.is_empty()) {
        content.push(json!({"type": "text", "text": text}));
    }
    let mut has_tools = false;
    if let Some(calls) = msg["tool_calls"].as_array() {
        for (i, c) in calls.iter().enumerate() {
            has_tools = true;
            let id = c["id"].as_str().map(str::to_string).unwrap_or_else(|| format!("toolu_{i}"));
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
    Tool(usize),
}

/// Converts an OpenAI Chat Completions SSE stream into Anthropic Messages SSE events.
pub(crate) struct StreamBridge {
    id: String,
    model: String,
    started: bool,
    finished: bool,
    buf: Vec<u8>,
    block_index: usize,
    open_block: Option<BlockKind>,
    has_tools: bool,
    stop_reason: Option<String>,
    input_tokens: u64,
    cached_tokens: u64,
    output_tokens: u64,
}

impl StreamBridge {
    pub(crate) fn new(requested_model: String) -> Self {
        Self {
            id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
            model: requested_model,
            started: false,
            finished: false,
            buf: Vec::new(),
            block_index: 0,
            open_block: None,
            has_tools: false,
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
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim().strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                self.finish_into(&mut out);
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            tracker.observe(&v);
            self.process_chunk(&v, &mut out);
        }
        out.into_bytes()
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
            self.open(out, BlockKind::Thinking, json!({"type": "thinking", "thinking": ""}));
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
                self.has_tools = true;
                let idx = c["index"].as_u64().unwrap_or(0) as usize;
                let id = c["id"].as_str().map(str::to_string).unwrap_or_else(|| format!("toolu_{idx}"));
                let name = c["function"]["name"].as_str().unwrap_or("");
                self.ensure_started(out);
                if self.open_block != Some(BlockKind::Tool(idx)) {
                    self.open(out, BlockKind::Tool(idx), json!({"type": "tool_use", "id": id, "name": name, "input": {}}));
                }
                if let Some(partial) = c["function"]["arguments"].as_str().filter(|s| !s.is_empty()) {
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
        let reason = map_stop_reason(self.stop_reason.as_deref(), self.has_tools);
        Self::emit(
            out,
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": reason, "stop_sequence": Value::Null}, "usage": usage}),
        );
        Self::emit(out, "message_stop", &json!({"type": "message_stop"}));
    }

    /// Flushes closing events when the upstream stream ends without `[DONE]`.
    pub(crate) fn end(&mut self) -> Vec<u8> {
        let mut out = String::new();
        if self.started && !self.finished {
            self.finish_into(&mut out);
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
        let mut bridge = StreamBridge::new("local-m".into());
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
}
