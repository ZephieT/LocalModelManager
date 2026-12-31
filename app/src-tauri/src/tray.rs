//! What the tray menu says, worked out from the loaded models. `menu.rs` builds the native
//! menu from it and acts on the clicks.

/// How many models the "recently used" submenu lists.
const RECENT: usize = 3;

/// Longest model name in the menu, in characters.
const NAME: usize = 36;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum State {
    Loading,
    Running,
    Stopping,
}

impl State {
    fn text(self) -> &'static str {
        match self {
            State::Loading => "加载中",
            State::Running => "运行中",
            State::Stopping => "正在停止",
        }
    }
}

/// What a menu entry does. Its id carries the model id unchanged, whatever is in it.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Show,
    CopyUrl,
    UnloadAll,
    Quit,
    Load(String),
    Unload(String),
}

impl Action {
    pub fn id(&self) -> String {
        match self {
            Action::Show => "show".into(),
            Action::CopyUrl => "copy-url".into(),
            Action::UnloadAll => "unload-all".into(),
            Action::Quit => "quit".into(),
            Action::Load(model) => format!("load:{model}"),
            Action::Unload(model) => format!("unload:{model}"),
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Some(match id {
            "show" => Action::Show,
            "copy-url" => Action::CopyUrl,
            "unload-all" => Action::UnloadAll,
            "quit" => Action::Quit,
            _ => match id.split_once(':')? {
                ("load", model) => Action::Load(model.into()),
                ("unload", model) => Action::Unload(model.into()),
                _ => return None,
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Separator,
    /// Without an action it only says something and can't be clicked.
    Item {
        text: String,
        action: Option<Action>,
    },
    Submenu {
        text: String,
        entries: Vec<Entry>,
    },
}

fn item(text: &str, action: Action) -> Entry {
    Entry::Item { text: text.into(), action: Some(action) }
}

fn note(text: &str) -> Entry {
    Entry::Item { text: text.into(), action: None }
}

#[derive(Debug, Clone, Default)]
pub struct Models {
    pub loaded: Vec<(String, State)>,
    /// Models that aren't loaded, last used first.
    pub recent: Vec<String>,
}

/// The menu from top to bottom. `None` when another process runs the gateway: its models
/// aren't this app's to stop.
pub fn menu(models: Option<&Models>) -> Vec<Entry> {
    let show = item("显示窗口", Action::Show);
    let quit = item("卸载全部模型并退出", Action::Quit);
    let Some(models) = models else {
        return vec![show, quit];
    };
    let mut entries = vec![show, Entry::Separator];
    for (id, state) in &models.loaded {
        entries.push(Entry::Submenu {
            text: format!("{} · {}", shorten(id), state.text()),
            entries: vec![match state {
                State::Stopping => note("正在停止…"),
                _ => item("卸载", Action::Unload(id.clone())),
            }],
        });
    }
    if models.loaded.is_empty() {
        entries.push(note("没有加载模型"));
    }
    if !models.recent.is_empty() {
        let recent = models.recent.iter().map(|id| item(&shorten(id), Action::Load(id.clone()))).collect();
        entries.push(Entry::Submenu { text: "最近使用".into(), entries: recent });
    }
    entries.push(item("复制接口地址", Action::CopyUrl));
    entries.push(Entry::Separator);
    if models.loaded.iter().any(|(_, state)| *state != State::Stopping) {
        entries.push(item("卸载全部模型", Action::UnloadAll));
    }
    entries.push(quit);
    entries
}

/// The models used last that `offered` accepts. One can have several times: its requests,
/// and when it was loaded.
pub fn recent(used: impl IntoIterator<Item = (String, u64)>, offered: impl Fn(&str) -> bool) -> Vec<String> {
    let mut last = std::collections::BTreeMap::<String, u64>::new();
    for (id, at) in used {
        let newest = last.entry(id).or_default();
        *newest = at.max(*newest);
    }
    let mut last: Vec<_> = last.into_iter().filter(|(id, _)| offered(id)).collect();
    last.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    last.into_iter().take(RECENT).map(|(id, _)| id).collect()
}

/// Cuts a long name in the middle: the start says which model, the end which quantization.
pub fn shorten(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= NAME {
        return name.into();
    }
    let tail = NAME / 2 - 1;
    let head = NAME - tail - 1;
    chars[..head].iter().chain(&['…']).chain(&chars[chars.len() - tail..]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One line per entry, submenu entries indented, "-" for what can't be clicked.
    fn lines(entries: &[Entry]) -> Vec<String> {
        let mut out = Vec::new();
        for e in entries {
            match e {
                Entry::Separator => out.push("---".into()),
                Entry::Item { text, action: Some(a) } => out.push(format!("{text} [{}]", a.id())),
                Entry::Item { text, action: None } => out.push(format!("{text} -")),
                Entry::Submenu { text, entries } => {
                    out.push(format!("{text} >"));
                    out.extend(lines(entries).into_iter().map(|l| format!("  {l}")));
                }
            }
        }
        out
    }

    #[test]
    fn nothing_loaded() {
        assert_eq!(
            lines(&menu(Some(&Models::default()))),
            ["显示窗口 [show]", "---", "没有加载模型 -", "复制接口地址 [copy-url]", "---", "卸载全部模型并退出 [quit]"]
        );
    }

    #[test]
    fn loaded_and_recent_models() {
        let models = Models {
            loaded: vec![("a".into(), State::Running), ("b".into(), State::Loading), ("c".into(), State::Stopping)],
            recent: vec!["d".into(), "e".into()],
        };
        assert_eq!(
            lines(&menu(Some(&models))),
            [
                "显示窗口 [show]",
                "---",
                "a · 运行中 >",
                "  卸载 [unload:a]",
                "b · 加载中 >",
                "  卸载 [unload:b]",
                "c · 正在停止 >",
                "  正在停止… -",
                "最近使用 >",
                "  d [load:d]",
                "  e [load:e]",
                "复制接口地址 [copy-url]",
                "---",
                "卸载全部模型 [unload-all]",
                "卸载全部模型并退出 [quit]",
            ]
        );
        let stopping = Models { loaded: vec![("c".into(), State::Stopping)], ..Default::default() };
        assert!(!lines(&menu(Some(&stopping))).iter().any(|l| l.contains("unload-all")), "nothing left to unload");
    }

    #[test]
    fn another_process_runs_the_gateway() {
        assert_eq!(lines(&menu(None)), ["显示窗口 [show]", "卸载全部模型并退出 [quit]"]);
    }

    #[test]
    fn ids_survive_odd_model_ids() {
        for id in ["qwen", "org/model:q4", "load:x", "quit", "", "a b & c", "模型：一", "unload:unload:"] {
            for action in [Action::Load(id.into()), Action::Unload(id.into())] {
                assert_eq!(Action::parse(&action.id()), Some(action));
            }
        }
        for action in [Action::Show, Action::CopyUrl, Action::UnloadAll, Action::Quit] {
            assert_eq!(Action::parse(&action.id()), Some(action));
        }
        assert_eq!(Action::parse("something"), None);
        assert_eq!(Action::parse("other:x"), None);
    }

    #[test]
    fn long_names_keep_both_ends() {
        assert_eq!(shorten("gemma-4-31b-it-q4_k_m"), "gemma-4-31b-it-q4_k_m");
        let long = shorten("some-publisher-with-a-long-name-qwen4-coder-next-80b-a3b-instruct-ud-q4_k_xl");
        assert_eq!(long, "some-publisher-wit…struct-ud-q4_k_xl");
        assert_eq!(long.chars().count(), NAME);
        assert_eq!(shorten(&"模".repeat(50)).chars().count(), NAME, "counts characters, not bytes");
    }

    #[test]
    fn recent_models_are_the_last_used_ones_on_offer() {
        let used = [("old", 1), ("a", 5), ("b", 9), ("a", 20), ("gone", 30), ("c", 7), ("d", 2)];
        let used = used.map(|(id, at)| (id.to_string(), at));
        assert_eq!(recent(used, |id| id != "gone"), ["a", "b", "c"]);
        assert_eq!(recent([], |_| true), Vec::<String>::new());
    }
}
