//! Per-request controls exposed by the model's chat template. Never copy template
//! text or arbitrary template values into a client's configuration.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const LEVELS: [&str; 8] = ["off", "none", "minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Reasoning {
    toggle: bool,
    levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default: Option<String>,
}

impl Reasoning {
    pub fn from_template(template: &str, architecture: Option<&str>) -> Option<Self> {
        let mut toggle = false;
        let mut effort = false;
        let mut levels = Vec::new();
        // Only inspect Jinja expressions and statements, ignoring prose and comments.
        for block in template.split('}') {
            let Some((_, expression)) = block.split_once('{') else { continue };
            let Some(code) = expression.strip_prefix(['%', '{']) else { continue };
            for token in code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                match token {
                    "enable_thinking" => toggle = true,
                    "reasoning_effort" => effort = true,
                    _ => {}
                }
            }
            if code.contains("reasoning_effort") && levels.is_empty() {
                levels = declared_levels(code);
            }
        }
        // Harmony templates interpolate the effort without checking an allowlist.
        if levels.is_empty() && effort && matches!(architecture, Some("gpt-oss" | "gptoss")) {
            levels = vec!["low".into(), "medium".into(), "high".into()];
        }
        (toggle || !levels.is_empty()).then_some(Self { toggle, levels, default: None })
    }

    pub fn available(engine: &str, args: &[String]) -> bool {
        match engine {
            "llamacpp" => {
                !args.iter().any(|arg| matches!(arg.split('=').next(), Some("--no-jinja" | "--chat-template" | "--chat-template-file")))
            }
            "splash" => !args.iter().any(|arg| matches!(arg.split('=').next(), Some("--reasoning-effort" | "--chat-template-file"))),
            _ => false,
        }
    }

    pub fn from_remote(value: &Value) -> Option<Self> {
        let mut controls: Self = serde_json::from_value(value.clone()).ok()?;
        let mut allowed = LEVELS.into_iter();
        // Take only ordered, unique levels emitted by the template reader.
        if (!controls.toggle && controls.levels.is_empty()) || !controls.levels.iter().all(|level| allowed.any(|id| id == level)) {
            return None;
        }
        if controls.default.as_ref().is_some_and(|id| !controls.ids().contains(&id.as_str())) {
            controls.default = None;
        }
        Some(controls)
    }

    // Only advertise an unambiguous default from the actual launch command.
    // An omitted choice must still reach the engine unchanged.
    pub fn with_default(mut self, args: &[String]) -> Self {
        let mut choice = None;
        for (i, arg) in args.iter().enumerate() {
            let (flag, inline) = arg.split_once('=').map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
            match flag {
                "--reasoning" | "-rea" | "--reasoning-effort" | "--default-reasoning-effort" => {
                    let value = inline.or_else(|| args.get(i + 1).map(String::as_str));
                    if choice.is_some() || value.is_none() {
                        return self;
                    }
                    choice = value;
                }
                "--chat-template-kwargs" => return self,
                _ => {}
            }
        }
        self.default = choice.filter(|id| self.ids().contains(id)).map(str::to_owned);
        self
    }

    pub fn ollama_thinking(&self) -> Option<Value> {
        let default = self.default.as_deref()?;
        let value = |id: &str| match id {
            "off" | "none" => json!(false),
            "on" => json!(true),
            level => json!(level),
        };
        let values = self.ids().into_iter().map(value).collect::<Vec<_>>();
        Some(json!({"values":values, "default":value(default)}))
    }

    pub fn ids(&self) -> Vec<&str> {
        if self.levels.is_empty() {
            vec!["off", "on"]
        } else {
            self.levels.iter().map(String::as_str).collect()
        }
    }

    pub fn options(&self) -> impl Iterator<Item = (&str, Value)> {
        self.ids().into_iter().map(|level| {
            let mut body = json!({});
            if !self.levels.is_empty() {
                body["reasoning_effort"] = json!(level);
            }
            if self.toggle {
                body["chat_template_kwargs"] = json!({"enable_thinking": !matches!(level, "off" | "none")});
            }
            (level, body)
        })
    }

    // Convert either wire format to the same restricted bodies we advertise.
    // An explicit effort and toggle must agree. A boolean alone can leave the
    // template's default effort in effect.
    pub fn request(&self, effort: Option<&str>, enabled: Option<bool>) -> Option<Value> {
        if let Some(effort) = effort {
            let (_, body) = self.options().find(|(id, _)| *id == effort)?;
            if enabled.is_some_and(|on| body["chat_template_kwargs"]["enable_thinking"] != on) {
                return None;
            }
            return Some(body);
        }
        let enabled = enabled?;
        if !enabled {
            if let Some((_, body)) = self.options().find(|(id, _)| matches!(*id, "off" | "none")) {
                return Some(body);
            }
        }
        self.toggle.then(|| json!({"chat_template_kwargs":{"enable_thinking":enabled}}))
    }
}

// Qwen4 and similar templates validate the request against a literal tuple
// or list. A default or a comparison with one value does not imply a range.
fn declared_levels(code: &str) -> Vec<String> {
    let words = code.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some((_, list)) = words.split_once("reasoning_effort not in") else { return Vec::new() };
    let Some(list) = list.trim_start().strip_prefix(['(', '[']) else { return Vec::new() };
    let Some((items, _)) = list.split_once([')', ']']) else { return Vec::new() };
    let values: Vec<_> = items.split(',').map(|s| s.trim().trim_matches(['\'', '"'])).collect();
    LEVELS.into_iter().filter(|level| values.contains(level)).map(String::from).collect()
}
