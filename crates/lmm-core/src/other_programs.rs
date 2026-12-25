//! Other programs that hold models in memory: Ollama, LM Studio, a llama-server started
//! by hand. They share the machine with the models this app loads, so what they hold comes
//! off the budget and the user gets to see who has it. Nothing here stops or contacts them.
//!
//! Which programs count is in `engines/inference-programs.toml`; installed engines started
//! outside this app are recognised too.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::manager::Manager;
use crate::orphans::{is_engine_process, is_generic, EngineProgram, ProcInfo};

/// A process below this is a window, a tray icon or an idle server, which the part of
/// memory outside the budget already covers like any other app.
const SMALLEST: u64 = 1 << 30;
/// Smaller files on a command line aren't model weights.
const SMALLEST_FILE: u64 = 64 << 20;
/// A scan is reused this long, so a preview followed by a load looks once.
const FRESH: Duration = Duration::from_secs(3);

/// A program that holds a model in memory, with all its processes together.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OtherProgram {
    pub name: String,
    /// About how much its model processes hold.
    pub memory_bytes: u64,
    /// Process id and memory of each of them.
    #[serde(skip)]
    pub(crate) processes: Vec<(u32, u64)>,
}

/// The last scan.
#[derive(Default)]
pub struct Tracker {
    last: tokio::sync::Mutex<Option<(Instant, Vec<OtherProgram>)>>,
}

/// What a new model may use right now.
#[derive(Debug, Clone, Default)]
pub struct Admission {
    pub budget: u64,
    /// The system is short of memory, so the budget is lower than usual.
    pub pressure_limited: bool,
    pub others: Vec<OtherProgram>,
    /// How much of the configured budget `others` take (0 when the setting is off).
    pub other_bytes: u64,
}

#[derive(Deserialize)]
struct Rules {
    program: Vec<Rule>,
}

#[derive(Deserialize)]
struct Rule {
    name: String,
    #[serde(default)]
    commands: Vec<String>,
    #[serde(default)]
    paths: Vec<String>,
}

const RULES: &str = include_str!("../../../engines/inference-programs.toml");

fn rules() -> &'static [Rule] {
    static PARSED: std::sync::OnceLock<Vec<Rule>> = std::sync::OnceLock::new();
    PARSED.get_or_init(|| {
        let mut rules = toml::from_str::<Rules>(RULES).expect("invalid inference program rules").program;
        for rule in &mut rules {
            rule.commands.iter_mut().chain(rule.paths.iter_mut()).for_each(|s| *s = s.to_lowercase());
        }
        rules
    })
}

/// Last part of a path in either notation, lower case.
fn base_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_lowercase()
}

impl Rule {
    fn matches(&self, p: &ProcInfo) -> bool {
        let exe = p.exe.as_ref().map(|e| e.to_string_lossy().replace('\\', "/").to_lowercase()).unwrap_or_default();
        if self.paths.iter().any(|part| exe.contains(part.as_str())) {
            return true;
        }
        let named = |name: &str| {
            let name = base_name(name);
            self.commands.iter().any(|c| name.strip_prefix(c.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('.')))
        };
        if named(&p.name) || named(&exe) {
            return true;
        }
        // "python3 /path/to/vllm serve" and "python3 -m mlx_lm.server": the script names the program.
        let program = if exe.is_empty() { p.name.to_lowercase() } else { base_name(&exe) };
        let interpreter = ["python", "node", "ruby"].iter().any(|i| program.starts_with(i));
        let script = p.cmd.iter().skip(1).find(|a| !a.starts_with('-'));
        interpreter && script.is_some_and(|s| named(s))
    }
}

/// Puts every process that belongs to an inference program under that program's name.
/// `skip` are processes counted elsewhere (this app, engines without a manager); what they
/// started is left out with them.
fn group<'a>(procs: &'a [ProcInfo], skip: &HashSet<u32>, engines: &[EngineProgram]) -> Vec<(String, Vec<&'a ProcInfo>)> {
    let by_pid: HashMap<u32, &ProcInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    let direct: HashMap<u32, &str> =
        procs.iter().filter_map(|p| rules().iter().find(|r| r.matches(p)).map(|r| (p.pid, r.name.as_str()))).collect();
    let mut out: Vec<(String, Vec<&ProcInfo>)> = Vec::new();
    'process: for p in procs {
        // The outermost known program owns a process: the llama-server inside Ollama is Ollama's.
        let mut owner = None;
        let mut at = Some(p);
        for _ in 0..64 {
            let Some(q) = at else { break };
            if skip.contains(&q.pid) {
                continue 'process;
            }
            owner = direct.get(&q.pid).copied().or(owner);
            at = q.parent.filter(|pp| *pp != q.pid).and_then(|pp| by_pid.get(&pp).copied());
        }
        // A bare interpreter says nothing: every Python program would count as that engine.
        let known = |e: &&EngineProgram| !(e.prefix_args.is_empty() && is_generic(&base_name(&e.program.to_string_lossy())));
        let owner = owner.or_else(|| engines.iter().filter(known).find(|e| is_engine_process(p, e)).map(|e| e.name.as_str()));
        let Some(name) = owner else { continue };
        match out.iter_mut().find(|(n, _)| n == name) {
            Some((_, list)) => list.push(p),
            None => out.push((name.to_string(), vec![p])),
        }
    }
    out
}

/// Model files a command line names, whatever they are called (Ollama's have no extension).
fn model_files(cmd: &[String]) -> Vec<PathBuf> {
    let mut files = crate::engine::mapped_model_files(cmd);
    for arg in cmd.iter().skip(1) {
        let path = Path::new(arg.split_once('=').map_or(arg.as_str(), |(_, v)| v));
        if path.is_absolute() && path.metadata().is_ok_and(|m| m.is_file() && m.len() >= SMALLEST_FILE) {
            files.push(path.to_path_buf());
        }
    }
    files.sort();
    files.dedup();
    files
}

/// What a process holds, from the memory the system reports for it (`mapped` of it mapped
/// files), and its model files' pages in memory: those counted here first and those
/// already counted for another process.
fn held(memory: u64, mapped: u64, files: u64, shared: u64) -> u64 {
    let private = memory.saturating_sub(mapped);
    // The GPU can read a mapped file without its pages showing up in the process. When the
    // process has at least that much of its own, it read the file in instead (--no-mmap)
    // and what the system still caches of it can go.
    let of_files = if files > mapped && private < files { files } else { mapped.saturating_sub(shared) };
    private.saturating_add(of_files)
}

fn scan(skip: HashSet<u32>, engines: Vec<EngineProgram>, our_files: Vec<PathBuf>) -> Vec<OtherProgram> {
    let procs = crate::orphans::all_processes();
    // Pages of a model file count once, however many processes map it.
    let real = |f: PathBuf| f.canonicalize().unwrap_or(f);
    let mut counted: HashSet<PathBuf> = our_files.into_iter().map(real).collect();
    let mut found = Vec::new();
    for (name, list) in group(&procs, &skip, &engines) {
        let mut program = OtherProgram { name, memory_bytes: 0, processes: vec![] };
        for p in list {
            let (memory, mapped) = crate::monitor::process_memory(p.pid, p.memory);
            let (mut files, mut shared) = (0, 0);
            for f in model_files(&p.cmd).into_iter().map(real) {
                let pages = crate::monitor::file_bytes_in_memory(&f).unwrap_or(0);
                *(if counted.insert(f) { &mut files } else { &mut shared }) += pages;
            }
            let memory = held(memory, mapped, files, shared);
            if memory >= SMALLEST {
                program.memory_bytes += memory;
                program.processes.push((p.pid, memory));
            }
        }
        if program.memory_bytes > 0 {
            found.push(program);
        }
    }
    found.sort_by(|a, b| b.memory_bytes.cmp(&a.memory_bytes).then(a.name.cmp(&b.name)));
    found
}

/// "Ollama (about 5.2 GiB), LM Studio (about 2.0 GiB)"
pub(crate) fn describe(list: &[OtherProgram]) -> String {
    list.iter().map(|p| format!("{} (about {:.1} GiB)", p.name, p.memory_bytes as f64 / (1u64 << 30) as f64)).collect::<Vec<_>>().join(", ")
}

impl Manager {
    /// Other programs that hold models in memory, the largest first.
    pub async fn other_programs(&self) -> Vec<OtherProgram> {
        let mut last = self.others.last.lock().await;
        // Unit tests set the list themselves instead of reading the machine they run on.
        let stale = !cfg!(test) && last.as_ref().is_none_or(|(at, _)| at.elapsed() > FRESH);
        if stale {
            let mut skip: HashSet<u32> = self.strays().iter().map(|s| s.pid).collect();
            skip.insert(std::process::id());
            let files: Vec<PathBuf> = self.instances.read().await.values().flat_map(|i| i.mapped_files.clone()).collect();
            let engines = self.engine_programs().await;
            let found = tokio::task::spawn_blocking(move || scan(skip, engines, files)).await.unwrap_or_default();
            *last = Some((Instant::now(), found));
        }
        // An engine reported as left without a manager since the scan counts there.
        let strays: HashSet<u32> = self.strays().iter().map(|s| s.pid).collect();
        let mut list = last.as_ref().map(|(_, l)| l.clone()).unwrap_or_default();
        list.retain_mut(|p| {
            let twice: u64 = p.processes.iter().filter(|(pid, _)| strays.contains(pid)).map(|(_, m)| m).sum();
            p.memory_bytes = p.memory_bytes.saturating_sub(twice);
            p.memory_bytes > 0
        });
        list
    }

    /// Drops the last scan, so the next look at the budget reads the processes again. A
    /// load right after the user quit another program must not be refused for its memory.
    pub(crate) async fn recheck_other_programs(&self) {
        if !cfg!(test) {
            *self.others.last.lock().await = None;
        }
    }

    #[cfg(test)]
    pub(crate) async fn set_other_programs(&self, list: &[(&str, u64)]) {
        let list = list.iter().map(|(n, b)| OtherProgram { name: n.to_string(), memory_bytes: *b, processes: vec![] }).collect();
        *self.others.last.lock().await = Some((Instant::now(), list));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, parent: u32, exe: &str, cmd: &[&str]) -> ProcInfo {
        ProcInfo {
            pid,
            name: exe.rsplit(['/', '\\']).next().unwrap().to_string(),
            exe: Some(exe.into()),
            cmd: cmd.iter().map(|s| s.to_string()).collect(),
            start: 1,
            parent: Some(parent),
            memory: 0,
        }
    }

    fn names(procs: &[ProcInfo], skip: &[u32], engines: &[EngineProgram]) -> Vec<(String, Vec<u32>)> {
        group(procs, &skip.iter().copied().collect(), engines)
            .into_iter()
            .map(|(n, l)| (n, l.into_iter().map(|p| p.pid).collect()))
            .collect()
    }

    #[test]
    fn rules_parse_and_every_program_can_be_found() {
        assert!(rules().iter().all(|r| !r.commands.is_empty() || !r.paths.is_empty()));
        assert!(rules().iter().flat_map(|r| &r.paths).all(|p| p.starts_with('/') && p.ends_with('/')));
    }

    #[test]
    fn engines_inside_a_program_count_under_its_name() {
        let procs = [
            process(10, 1, "/Applications/Ollama.app/Contents/MacOS/Ollama", &["Ollama"]),
            process(11, 10, "/Applications/Ollama.app/Contents/Resources/ollama", &["ollama", "serve"]),
            process(12, 11, "/private/tmp/runners/llama-server", &["llama-server", "--model", "/blobs/sha256-1"]),
            process(20, 1, "/Applications/Bionic.app/Contents/MacOS/Bionic", &["Bionic"]),
            // Bionic and LM Studio share the engines in ~/.lmstudio.
            process(21, 20, "/Users/me/.lmstudio/extensions/backends/splash/python/bin/python3", &["python3", "launcher.py"]),
            process(22, 1, "/Users/me/.lmstudio/llmster/llmster", &["llmster"]),
            process(30, 1, r"C:\Users\me\AppData\Local\Programs\LM Studio\LM Studio.exe", &["LM Studio.exe"]),
            process(40, 5, "/opt/homebrew/bin/llama-server", &["llama-server", "-m", "/m/a.gguf"]),
            process(50, 1, "/bin/zsh", &["zsh", "-c", "tail -f ollama.log"]),
            process(51, 1, "/usr/bin/vim", &["vim", "ollama"]),
        ];
        assert_eq!(
            names(&procs, &[], &[]),
            [
                ("Ollama".to_string(), vec![10, 11, 12]),
                ("LM Studio Bionic".to_string(), vec![20, 21]),
                ("LM Studio".to_string(), vec![22, 30]),
                ("llama.cpp".to_string(), vec![40]),
            ]
        );
    }

    #[test]
    fn python_programs_are_known_by_their_script() {
        let python = "/opt/homebrew/bin/python3.13";
        let procs = [
            process(1, 0, python, &["python3", "-m", "mlx_lm.server", "--model", "x"]),
            process(2, 0, python, &["python3", "/venv/bin/vllm", "serve", "x"]),
            process(3, 0, python, &["python3", "notes.py", "vllm"]),
        ];
        assert_eq!(names(&procs, &[], &[]), [("MLX LM".to_string(), vec![1]), ("vLLM".to_string(), vec![2])]);
    }

    #[test]
    fn what_this_app_runs_is_left_out() {
        let splash = EngineProgram {
            id: "splash".into(),
            name: "Splash".into(),
            program: "/opt/splash/python/bin/python3".into(),
            prefix_args: vec!["/opt/splash/install/launcher.py".into()],
        };
        let launcher = ["python3", "/opt/splash/install/launcher.py", "serve"];
        let procs = [
            process(100, 1, "/Applications/Local Model Manager.app/Contents/MacOS/lmm", &["lmm"]),
            process(101, 100, "/opt/homebrew/bin/llama-server", &["llama-server"]),
            process(102, 101, "/opt/homebrew/bin/llama-server", &["llama-server", "worker"]),
            // An engine left without a manager is reported and counted by itself.
            process(103, 1, "/opt/homebrew/bin/llama-server", &["llama-server"]),
            // The same engines, started in a terminal.
            process(104, 9, "/opt/splash/python/bin/python3", &launcher),
        ];
        assert_eq!(names(&procs, &[100, 103], &[splash]), [("Splash".to_string(), vec![104])]);
    }

    #[test]
    fn a_plain_interpreter_is_no_engine() {
        let engine = EngineProgram { id: "x".into(), name: "X".into(), program: "/usr/bin/python3".into(), prefix_args: vec![] };
        let procs = [process(1, 0, "/usr/bin/python3", &["python3", "-m", "jupyter"])];
        assert!(names(&procs, &[], &[engine]).is_empty());
    }

    #[test]
    fn model_file_pages_count_once() {
        const G: u64 = 1 << 30;
        // Mapped, and in the process's figures.
        assert_eq!(held(12 * G, 10 * G, 10 * G, 0), 12 * G);
        // Mapped, but only the GPU touched the pages.
        assert_eq!(held(3 * G, G, 10 * G, 0), 12 * G);
        // Read into memory; the system still caches the file.
        assert_eq!(held(12 * G, 0, 10 * G, 0), 12 * G);
        // One of our own engines maps the same file.
        assert_eq!(held(12 * G, 10 * G, 0, 10 * G), 2 * G);
    }

    #[test]
    fn a_parent_loop_ends() {
        let procs = [process(1, 2, "/bin/a", &[]), process(2, 1, "/usr/local/bin/ollama", &[]), process(3, 3, "/bin/b", &[])];
        assert_eq!(names(&procs, &[], &[]), [("Ollama".to_string(), vec![1, 2])]);
    }

    #[test]
    fn finds_model_files_without_an_extension() {
        let dir = tempfile::tempdir().unwrap();
        let blob = dir.path().join("sha256-abc");
        std::fs::File::create(&blob).unwrap().set_len(SMALLEST_FILE).unwrap();
        let small = dir.path().join("template");
        std::fs::write(&small, "x").unwrap();
        let cmd: Vec<String> =
            ["ollama", "runner", "--model", blob.to_str().unwrap(), small.to_str().unwrap(), "--port", "1"].map(String::from).to_vec();
        assert_eq!(model_files(&cmd), std::slice::from_ref(&blob));
        assert_eq!(model_files(&["x".into(), format!("--model={}", blob.display())]), [blob]);
    }
}
