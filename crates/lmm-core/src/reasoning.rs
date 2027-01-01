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
        // Only inspect Jinja expressions and statements, ignoring prose and comments.
        let blocks = jinja_code(template);
        for code in &blocks {
            for token in code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                match token {
                    "enable_thinking" => toggle = true,
                    "reasoning_effort" => effort = true,
                    _ => {}
                }
            }
        }
        let mut levels = blocks
            .iter()
            .filter(|code| code.contains("reasoning_effort"))
            .map(|code| declared_levels(code, &blocks))
            .find(|l| !l.is_empty())
            .unwrap_or_default();
        // Harmony templates interpolate the effort without checking an allowlist.
        if levels.is_empty() && effort && matches!(architecture, Some("gpt-oss" | "gptoss")) {
            levels = vec!["low".into(), "medium".into(), "high".into()];
        }
        (toggle || !levels.is_empty()).then_some(Self { toggle, levels, default: None })
    }

    /// Levels an engine's description lists. None for anything but ordered, known levels.
    pub fn declared(levels: &[String]) -> Option<Self> {
        Self::from_remote(&json!({ "toggle": false, "levels": levels }))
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

    /// For comparing only what the model offers.
    pub fn forget_default(&mut self) {
        self.default = None;
    }

    pub fn is_toggle_only(&self) -> bool {
        self.levels.is_empty() && self.toggle
    }

    pub fn has_off(&self) -> bool {
        self.toggle || self.levels.iter().any(|l| matches!(l.as_str(), "off" | "none"))
    }

    pub fn default_effort(&self) -> Option<&str> {
        self.default.as_deref()
    }

    pub fn levels(&self) -> &[String] {
        &self.levels
    }

    /// Effort names normalized for clients that spell the off choice as `"none"`.
    pub fn discovery_efforts(&self) -> Vec<&str> {
        self.levels.iter().map(|l| if l == "off" { "none" } else { l.as_str() }).collect()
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
            let (_, body) =
                self.options().find(|(id, _)| *id == effort || (matches!(effort, "off" | "none") && matches!(*id, "off" | "none")))?;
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

    // Anthropic clients send `thinking` on or off and `output_config.effort`.
    // Returns None for a choice this template rejects, Some(None) to keep the
    // template default. Anthropic clients send `thinking` by habit, so an on/off
    // switch the template can't express is not an error.
    pub fn anthropic(&self, effort: Option<&str>, thinking: Option<bool>) -> Option<Option<Value>> {
        let Some(effort) = effort else {
            return Some(thinking.and_then(|on| self.request(None, Some(on))));
        };
        let off = matches!(effort, "off" | "none");
        if thinking.is_some_and(|on| on == off) {
            return None;
        }
        // An on/off template has no strength. Any named effort means thinking on,
        // including the `on` that our catalog lists for it.
        if self.levels.is_empty() {
            let known = effort == "on" || LEVELS.contains(&effort);
            return known.then(|| self.request(None, Some(!off))).flatten().map(Some);
        }
        self.request(Some(effort), None).map(Some)
    }
}

// The code inside each `{{ }}` and `{% %}` block, skipping `{# #}` comments.
// Closing delimiters inside strings or nested brackets do not end a block, so a
// dict literal such as `{'low': 8}` stays inside its statement.
fn jinja_code(template: &str) -> Vec<&str> {
    let bytes = template.as_bytes();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        let close = match (bytes[i], bytes[i + 1]) {
            (b'{', b'{') => b'}',
            (b'{', b'%') => b'%',
            (b'{', b'#') => {
                let Some(end) = template[i + 2..].find("#}") else { break };
                i += end + 4;
                continue;
            }
            _ => {
                i += 1;
                continue;
            }
        };
        let start = i + 2;
        let (mut j, mut depth, mut quote) = (start, 0usize, None);
        let end = loop {
            let Some(&c) = bytes.get(j) else { break None };
            match quote {
                Some(_) if c == b'\\' => j += 1,
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None => match c {
                    b'\'' | b'"' => quote = Some(c),
                    _ if depth == 0 && c == close && bytes.get(j + 1) == Some(&b'}') => break Some(j),
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                    _ => {}
                },
            }
            j += 1;
        };
        let Some(end) = end else { break };
        blocks.push(&template[start..end]);
        i = end + 2;
    }
    blocks
}

// Templates validate the request against an allowlist: a literal tuple or list
// after `not in` (Qwen4 and similar), or a collection the template assigns to
// a variable, such as `reasoning_effort in reasoning_effort_map` (Muse Glimmer).
// A default, a comparison with one value or an inline `in [...]` branch does
// not imply a range.
fn declared_levels(code: &str, blocks: &[&str]) -> Vec<String> {
    let words = code.split_whitespace().collect::<Vec<_>>().join(" ");
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    for (at, _) in words.match_indices("reasoning_effort") {
        if words[..at].chars().next_back().is_some_and(ident) {
            continue;
        }
        let rest = &words[at + "reasoning_effort".len()..];
        let (negated, rest) = match rest.strip_prefix(" not") {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let Some(rest) = rest.strip_prefix(" in") else { continue };
        if rest.starts_with(ident) {
            continue;
        }
        let rest = rest.trim_start();
        let values = if rest.starts_with(['(', '[']) {
            if !negated {
                continue;
            }
            literal_items(rest)
        } else {
            let name: String = rest.chars().take_while(|&c| ident(c)).collect();
            let after = &rest[name.len()..];
            if name.is_empty() || (after.starts_with('.') && !after.starts_with(".keys()")) {
                continue;
            }
            assigned(&name, blocks).and_then(literal_items)
        };
        let values = values.unwrap_or_default();
        let levels: Vec<_> = LEVELS.into_iter().filter(|level| values.contains(level)).map(String::from).collect();
        if !levels.is_empty() {
            return levels;
        }
    }
    Vec::new()
}

// The literal assigned by `set name = ...` anywhere in the template.
fn assigned<'a>(name: &str, blocks: &[&'a str]) -> Option<&'a str> {
    blocks.iter().find_map(|code| {
        let code = code.trim_start_matches(['-', '+']).trim_start();
        let value = code.strip_prefix("set")?.trim_start().strip_prefix(name)?.trim_start().strip_prefix('=')?.trim_start();
        value.starts_with(['(', '[', '{']).then_some(value)
    })
}

// Top-level items of a tuple, list or dict literal, unquoted. For a dict, the keys.
fn literal_items(literal: &str) -> Option<Vec<&str>> {
    let dict = literal.starts_with('{');
    let mut items = Vec::new();
    let (mut depth, mut quote, mut start) = (0usize, None, 1);
    for (i, c) in literal.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '\'' | '"' => quote = Some(c),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        items.push(&literal[start..i]);
                        let items = items.into_iter().map(|item| if dict { item.split_once(':').map_or(item, |(k, _)| k) } else { item });
                        return Some(items.map(|item| item.trim().trim_matches(['\'', '"'])).collect());
                    }
                }
                ',' if depth == 1 => {
                    items.push(&literal[start..i]);
                    start = i + 1;
                }
                _ => {}
            },
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels(template: &str) -> Option<Vec<String>> {
        Reasoning::from_template(template, None).map(|r| r.levels)
    }

    #[test]
    fn anthropic_effort_and_thinking_map_to_template_options() {
        let levels = Reasoning { toggle: true, levels: vec!["off".into(), "low".into(), "high".into()], default: None };
        let on_off = Reasoning { toggle: true, levels: vec![], default: None };
        let fixed = Reasoning { toggle: false, levels: vec!["low".into(), "high".into()], default: None };
        assert_eq!(
            levels.anthropic(Some("high"), Some(true)),
            Some(Some(json!({"reasoning_effort":"high","chat_template_kwargs":{"enable_thinking":true}})))
        );
        assert_eq!(levels.anthropic(Some("off"), None).unwrap().unwrap()["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(levels.anthropic(Some("max"), None), None);
        assert_eq!(levels.anthropic(Some("high"), Some(false)), None);
        assert_eq!(levels.anthropic(Some("off"), Some(true)), None);
        assert_eq!(levels.anthropic(None, None), Some(None));
        // Any named effort turns an on/off template on; an unknown word does not.
        assert_eq!(on_off.anthropic(Some("medium"), None), Some(Some(json!({"chat_template_kwargs":{"enable_thinking":true}}))));
        assert_eq!(on_off.anthropic(None, Some(false)), Some(Some(json!({"chat_template_kwargs":{"enable_thinking":false}}))));
        assert_eq!(on_off.anthropic(Some("on"), None), Some(Some(json!({"chat_template_kwargs":{"enable_thinking":true}}))));
        assert_eq!(on_off.anthropic(Some("on"), Some(false)), None);
        assert_eq!(on_off.anthropic(Some("turbo"), None), None);
        assert_eq!(levels.anthropic(Some("on"), None), None);
        // A template without a switch keeps its default when a client sends one.
        assert_eq!(fixed.anthropic(None, Some(false)), Some(None));
        assert_eq!(fixed.anthropic(Some("high"), Some(true)), Some(Some(json!({"reasoning_effort":"high"}))));
    }

    #[test]
    fn reads_levels_from_a_mapping_the_template_checks_against() {
        // From the chat template of Muse Glimmer 1.5 30B GGUF.
        let template = r#"{%- set reasoning_effort = reasoning_effort | default('xhigh', true) -%}
{%- set cutoff_date = cutoff_date | default('2026-02-28') -%}
{%- set current_date = current_date | default(strftime_now('%Y-%m-%d') if strftime_now is defined else none) -%}
{%- set reasoning_effort_map = {'low': 8, 'medium': 32, 'high': 256, 'xhigh': 512} -%}
{%- if not (reasoning_effort is string and reasoning_effort in reasoning_effort_map) -%}
    {{- raise_exception('Unsupported reasoning_effort: ' ~ reasoning_effort ~ '. Expected one of: low, medium, high, xhigh.') -}}
{%- endif -%}
{{- bos_token }}"#;
        assert_eq!(
            Reasoning::from_template(template, None),
            Some(Reasoning { toggle: false, levels: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()], default: None })
        );
    }

    #[test]
    fn mapping_may_be_declared_after_the_check_and_hold_nested_values() {
        let template = "{% if reasoning_effort not in budgets.keys() %}{{ raise_exception('bad') }}{% endif %}\
                        {% set budgets = {\"high\": {'tokens': 256}, \"low\": {'tokens': 8}} %}";
        assert_eq!(levels(template), Some(vec!["low".into(), "high".into()]));
        let list = "{% set allowed = ['minimal', 'max'] %}{% if reasoning_effort not in allowed %}{% endif %}";
        assert_eq!(levels(list), Some(vec!["minimal".into(), "max".into()]));
    }

    #[test]
    fn keeps_reading_literal_allowlists() {
        let qwen = "{%- if enable_thinking and reasoning_effort not in ('xhigh', 'high', 'low', 'off') -%}";
        assert_eq!(
            Reasoning::from_template(qwen, None),
            Some(Reasoning { toggle: true, levels: vec!["off".into(), "low".into(), "high".into(), "xhigh".into()], default: None })
        );
        assert_eq!(levels("{% if reasoning_effort not in ['low', 'high'] %}"), Some(vec!["low".into(), "high".into()]));
    }

    #[test]
    fn a_mapping_or_branch_without_an_allowlist_check_declares_nothing() {
        // A map named after the effort, a lookup or an inline branch does not list every level.
        assert_eq!(levels("{% set reasoning_effort_map = {'low': 8, 'high': 256} %}{{ reasoning_effort_map[reasoning_effort] }}"), None);
        assert_eq!(levels("{% if reasoning_effort in ['high', 'xhigh'] %}think hard{% endif %}"), None);
        assert_eq!(levels("{% if default_reasoning_effort in levels %}{% endif %}{% set levels = ['low'] %}"), None);
        assert_eq!(levels("{% if reasoning_effort in config.levels %}{% endif %}{% set config = {'low': 1} %}"), None);
    }

    #[test]
    fn ignores_comments_prose_and_braces_inside_strings() {
        assert_eq!(levels("{# enable_thinking reasoning_effort not in ('low') #}{{ message.content }}"), None);
        assert_eq!(levels(r#"Reply as {"name": "reasoning_effort not in ('low')"} {{ content }}"#), None);
        let strings = "{{ '}}' ~ enable_thinking }}{% set note = '%}' %}{% if reasoning_effort not in ('medium',) %}{% endif %}";
        assert_eq!(Reasoning::from_template(strings, None), Some(Reasoning { toggle: true, levels: vec!["medium".into()], default: None }));
    }

    #[test]
    fn none_effort_maps_to_off_only_when_model_allows_turning_thinking_off() {
        let qwen = Reasoning { toggle: true, levels: vec!["off".into(), "low".into(), "high".into()], default: Some("off".into()) };
        let on_off = Reasoning { toggle: true, levels: vec![], default: None };
        let fixed = Reasoning { toggle: false, levels: vec!["low".into(), "high".into()], default: None };
        assert_eq!(
            qwen.request(Some("none"), None),
            Some(json!({"reasoning_effort":"off","chat_template_kwargs":{"enable_thinking":false}}))
        );
        assert_eq!(
            qwen.anthropic(Some("none"), None),
            Some(Some(json!({"reasoning_effort":"off","chat_template_kwargs":{"enable_thinking":false}})))
        );
        assert_eq!(qwen.discovery_efforts(), vec!["none", "low", "high"]);
        assert_eq!(on_off.request(Some("none"), None), Some(json!({"chat_template_kwargs":{"enable_thinking":false}})));
        assert_eq!(fixed.request(Some("none"), None), None);
        assert_eq!(fixed.anthropic(Some("none"), None), None);
    }

    #[test]
    fn harmony_templates_still_use_the_fixed_levels() {
        let harmony = "Reasoning: {{ reasoning_effort }}";
        assert_eq!(
            Reasoning::from_template(harmony, Some("gpt-oss")).map(|r| r.levels),
            Some(vec!["low".into(), "medium".into(), "high".into()])
        );
        assert_eq!(Reasoning::from_template(harmony, None), None);
    }
}
