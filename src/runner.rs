//! Executa uma CLI de agente em modo não interativo e traduz o stream JSON
//! dela para texto de terminal.
use crate::model::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Comandos liberados no modo `dev`. O resto é negado, sem travar esperando
/// resposta: não há ninguém para responder no modo não interativo.
const DEV_COMMANDS: &[&str] = &[
    "awk", "bun", "bundle", "cargo", "cat", "cd", "composer", "cp", "deno", "diff", "dotnet", "echo", "find", "git add",
    "git blame", "git diff", "git log", "git ls-files", "git mv", "git show", "git status", "go", "gradle", "grep",
    "head", "java", "jq", "ls", "make", "mkdir", "mv", "mvn", "node", "npm", "npx", "php", "pip", "pnpm", "poetry",
    "pwd", "pytest", "python", "python3", "rg", "ruby", "ruff", "rustc", "rustfmt", "sed", "sort", "tail", "test",
    "touch", "tsc", "uv", "wc", "which", "yarn", "./gradlew", "./mvnw",
];

const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RED: &str = "\x1b[31m";
const BLUE: &str = "\x1b[34m";
const RESET: &str = "\x1b[0m";

pub struct Bins {
    pub claude: PathBuf,
    pub opencode: PathBuf,
}

impl Bins {
    pub fn from_env() -> Self {
        let find = |var: &str, name: &str| {
            std::env::var_os(var).map(PathBuf::from).or_else(|| which::which(name).ok()).unwrap_or_else(|| name.into())
        };
        Self { claude: find("ORCHESTRATOR_CLAUDE", "claude"), opencode: find("ORCHESTRATOR_OPENCODE", "opencode") }
    }
    pub fn get(&self, p: Provider) -> &Path {
        match p {
            Provider::Claude => &self.claude,
            Provider::Opencode => &self.opencode,
        }
    }
}

/// Tira do ambiente o que faria a CLI cobrar por uso em vez da assinatura.
pub const PAID_ENV: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

fn opencode_permission(agent: &Agent) -> Value {
    if agent.role == Role::Execute && agent.permission == Permission::Total {
        return json!("allow");
    }
    // No OpenCode vale a última regra que casar. O serde_json ordena as chaves,
    // e `*` vem antes de letras e de `.`, então a regra geral fica primeiro.
    let read = json!({"*": "allow", "*.env": "deny", "*.env.*": "deny", "*.env.example": "allow"});
    if agent.role != Role::Execute {
        return json!({"*": "deny", "read": read, "grep": "allow", "glob": "allow", "list": "allow"});
    }
    let mut bash = serde_json::Map::new();
    bash.insert("*".into(), json!("deny"));
    for c in DEV_COMMANDS {
        bash.insert(format!("{c} *"), json!("allow"));
        bash.insert((*c).into(), json!("allow"));
    }
    json!({"*": "deny", "read": read, "grep": "allow", "glob": "allow", "list": "allow", "edit": "allow",
           "todowrite": "allow", "webfetch": "allow", "bash": bash})
}

fn command(bins: &Bins, agent: &Agent, session: Option<&str>, dir: &Path, images: &[PathBuf]) -> Command {
    let mut c = Command::new(bins.get(agent.provider));
    match agent.provider {
        Provider::Claude => {
            c.args(["-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages"]);
            // MCPs atrasam a partida e enchem o contexto de ferramentas.
            c.arg("--strict-mcp-config");
            // Libera a leitura das imagens, que ficam fora do projeto.
            if let Some(d) = images.first().and_then(|i| i.parent()) {
                c.arg("--add-dir").arg(d);
            }
            c.args(["--model", &agent.model]);
            if !agent.effort.is_empty() {
                c.args(["--effort", &agent.effort]);
            }
            if let Some(s) = session {
                c.args(["--resume", s]);
            }
            match (agent.role, agent.permission) {
                (Role::Execute, Permission::Total) => {
                    c.args(["--permission-mode", "bypassPermissions"]);
                }
                (Role::Execute, Permission::Dev) => {
                    let allow: Vec<_> = DEV_COMMANDS.iter().map(|x| format!("Bash({x} *)")).collect();
                    c.args(["--permission-mode", "acceptEdits", "--allowedTools"]);
                    c.arg(format!("{},WebFetch", allow.join(",")));
                }
                _ => {
                    c.args(["--tools", "Read,Grep,Glob"]);
                }
            }
            // Sem subagentes: quem delega é o orquestrador.
            c.args(["--disallowedTools", "Agent,Task,AskUserQuestion"]);
        }
        Provider::Opencode => {
            // Com título definido o OpenCode não gasta uma chamada extra para criar um.
            c.args(["run", "--format", "json", "--title", "orchestrator", "-m", &agent.model]);
            if !agent.effort.is_empty() {
                c.args(["--variant", &agent.effort]);
            }
            if let Some(s) = session {
                c.args(["-s", s]);
            }
            for i in images {
                c.arg("-f").arg(i);
            }
            c.env("OPENCODE_PERMISSION", opencode_permission(agent).to_string());
            c.env("OPENCODE_DISABLE_AUTOUPDATE", "1");
        }
    }
    for k in PAID_ENV {
        c.env_remove(k);
    }
    c.env_remove("CLAUDECODE");
    c.current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(unix)]
    c.process_group(0);
    c
}

/// Tira caracteres de controle do que veio do modelo ou de um comando.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            if it.peek() == Some(&'[') {
                it.next();
                while it.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            }
        } else if c == '\n' || c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

fn preview(s: &str, lines: usize) -> String {
    let s = clean(s);
    let all: Vec<&str> = s.trim_end().lines().collect();
    let mut out = String::new();
    for l in all.iter().take(lines) {
        let cut: String = l.chars().take(200).collect();
        out += &format!("{DIM}  {cut}{RESET}\n");
    }
    if all.len() > lines {
        out += &format!("{DIM}  … mais {} linhas{RESET}\n", all.len() - lines);
    }
    out
}

fn tool_line(name: &str, input: &Value) -> String {
    let s = |k: &str| input.get(k).and_then(Value::as_str);
    if let Some(cmd) = s("command") {
        return format!("{BOLD}$ {}{RESET}\n", clean(cmd));
    }
    let arg = ["file_path", "filePath", "pattern", "path", "url", "query"].iter().find_map(|k| s(k)).unwrap_or("");
    format!("{BLUE}→ {}{RESET} {}\n", clean(name), clean(arg))
}

#[derive(Default)]
pub struct Parser {
    pub session: Option<String>,
    pub text: String,
    pub error: Option<String>,
    pub tokens: Tokens,
    /// A CLI já entregou a resposta final; o processo só precisa sair.
    pub finished: bool,
    mid_line: bool,
}

impl Parser {
    fn block(&mut self, s: String) -> String {
        let nl = if self.mid_line { "\n" } else { "" };
        self.mid_line = !s.ends_with('\n');
        format!("{nl}{s}")
    }

    /// Consome uma linha do stream e devolve o que mostrar no terminal.
    pub fn line(&mut self, provider: Provider, line: &str) -> String {
        if line.trim().is_empty() {
            return String::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return self.block(format!("{DIM}{}{RESET}\n", clean(line)));
        };
        match provider {
            Provider::Claude => self.claude(&v),
            Provider::Opencode => self.opencode(&v),
        }
    }

    fn claude(&mut self, v: &Value) -> String {
        if let Some(s) = v["session_id"].as_str() {
            self.session = Some(s.into());
        }
        match v["type"].as_str().unwrap_or("") {
            "stream_event" => {
                let e = &v["event"];
                match e["type"].as_str().unwrap_or("") {
                    "content_block_start" if e["content_block"]["type"] == "thinking" => {
                        self.block(format!("{DIM}· pensando{RESET}\n"))
                    }
                    "content_block_delta" => match e["delta"]["text"].as_str() {
                        Some(t) if !t.is_empty() => {
                            let t = clean(t);
                            self.mid_line = !t.ends_with('\n');
                            t
                        }
                        _ => String::new(),
                    },
                    _ => String::new(),
                }
            }
            "assistant" => {
                let mut out = String::new();
                for b in v["message"]["content"].as_array().into_iter().flatten() {
                    if b["type"] == "tool_use" {
                        out += &self.block(tool_line(b["name"].as_str().unwrap_or("?"), &b["input"]));
                    }
                }
                out
            }
            "user" => {
                let mut out = String::new();
                for b in v["message"]["content"].as_array().into_iter().flatten() {
                    if b["type"] != "tool_result" {
                        continue;
                    }
                    let text = match &b["content"] {
                        Value::String(s) => s.clone(),
                        Value::Array(a) => a.iter().filter_map(|x| x["text"].as_str()).collect::<Vec<_>>().join("\n"),
                        _ => String::new(),
                    };
                    out += &self.block(preview(&text, 8));
                }
                out
            }
            "result" => {
                self.finished = true;
                self.text = v["result"].as_str().unwrap_or("").to_string();
                let u = |k: &str| v["usage"][k].as_u64().unwrap_or(0);
                self.tokens = Tokens {
                    input: u("input_tokens") + u("cache_creation_input_tokens"),
                    output: u("output_tokens"),
                    cache: u("cache_read_input_tokens"),
                };
                if v["is_error"] == true || v["subtype"].as_str().is_some_and(|s| s != "success") {
                    let errs: Vec<_> = v["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    let msg = if !self.text.is_empty() { self.text.clone() } else { errs.join("\n") };
                    self.error = Some(if msg.is_empty() { v["subtype"].to_string() } else { msg });
                }
                if self.mid_line { self.block(String::new()) } else { String::new() }
            }
            _ => String::new(),
        }
    }

    fn opencode(&mut self, v: &Value) -> String {
        if let Some(s) = v["sessionID"].as_str() {
            self.session = Some(s.into());
        }
        let part = &v["part"];
        match v["type"].as_str().unwrap_or("") {
            "step_start" => {
                self.text.clear();
                self.finished = false;
                String::new()
            }
            "text" => {
                let t = part["text"].as_str().unwrap_or("").trim();
                if !self.text.is_empty() {
                    self.text.push('\n');
                }
                self.text.push_str(t);
                self.block(format!("{}\n", clean(t)))
            }
            "tool_use" => {
                let st = &part["state"];
                let mut out = tool_line(part["tool"].as_str().unwrap_or("?"), &st["input"]);
                if let Some(e) = st["error"].as_str() {
                    out += &format!("{RED}  {}{RESET}\n", clean(e));
                } else {
                    out += &preview(st["output"].as_str().unwrap_or(""), 8);
                }
                self.block(out)
            }
            "step_finish" => {
                let t = |p: &str| part["tokens"].pointer(p).and_then(Value::as_u64).unwrap_or(0);
                self.tokens.input += t("/input") + t("/cache/write");
                self.tokens.output += t("/output") + t("/reasoning");
                self.tokens.cache += t("/cache/read");
                self.finished = part["reason"] != "tool-calls";
                String::new()
            }
            "error" => {
                let e = &v["error"];
                let msg = e["data"]["message"].as_str().or(e["message"].as_str()).or(e["name"].as_str());
                self.error = Some(msg.map(str::to_string).unwrap_or_else(|| e.to_string()));
                String::new()
            }
            _ => String::new(),
        }
    }
}

pub struct Outcome {
    pub text: String,
    pub session: Option<String>,
    pub tokens: Tokens,
    pub result: Result<(), Failure>,
}

#[derive(Debug, PartialEq)]
pub enum Failure {
    Cancelled,
    Error(String),
}

pub struct Limits {
    pub total: Duration,
    pub idle: Duration,
}

fn pump<R: AsyncRead + Unpin + Send + 'static>(r: R, tx: mpsc::Sender<String>) {
    tokio::spawn(async move {
        let mut r = BufReader::new(r);
        let mut buf = vec![];
        while let Ok(n) = r.read_until(b'\n', &mut buf).await {
            if n == 0 || tx.send(String::from_utf8_lossy(&buf).into_owned()).await.is_err() {
                break;
            }
            buf.clear();
        }
    });
}

/// Encerra o agente e tudo que ele abriu (servidores de dev, watchers…).
async fn kill_tree(child: &mut Child, pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        // SAFETY: `pid` é o líder do grupo criado com process_group(0).
        unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
    }
    #[cfg(windows)]
    if let Some(pid) = pid {
        let _ = Command::new("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).output().await;
    }
    let _ = child.kill().await;
}

#[allow(clippy::too_many_arguments)]
pub async fn run(
    bins: &Bins,
    agent: &Agent,
    session: Option<&str>,
    dir: &Path,
    prompt: String,
    images: &[PathBuf],
    limits: Limits,
    cancel: &CancellationToken,
    mut emit: impl FnMut(&str),
) -> Outcome {
    let mut p = Parser::default();
    let fail = |e: String| Outcome { text: String::new(), session: None, tokens: Tokens::default(), result: Err(Failure::Error(e)) };
    let mut child = match command(bins, agent, session, dir, images).spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return fail(format!("CLI não encontrada: {}. Veja a aba contas.", bins.get(agent.provider).display()))
        }
        Err(e) => return fail(format!("não consegui iniciar a CLI: {e}")),
    };
    let pid = child.id();
    let mut stdin = child.stdin.take().expect("stdin piped");
    tokio::spawn(async move {
        let _ = stdin.write_all(prompt.as_bytes()).await;
    });
    let (tx, mut rx) = mpsc::channel(256);
    pump(child.stdout.take().expect("stdout piped"), tx);
    let mut stderr = child.stderr.take().expect("stderr piped");
    let (err_tx, mut err_rx) = mpsc::channel::<Vec<u8>>(64);
    tokio::spawn(async move {
        let mut b = [0u8; 4096];
        while let Ok(n @ 1..) = stderr.read(&mut b).await {
            if err_tx.send(b[..n].to_vec()).await.is_err() {
                break;
            }
        }
    });

    let hard = Instant::now() + limits.total;
    let mut idle = Instant::now() + limits.idle;
    let mut errs: Vec<u8> = vec![];
    let mut failure = None;
    let mut exit = None;
    let mut grace: Option<Instant> = None;
    loop {
        let deadline = grace.unwrap_or(hard.min(idle));
        tokio::select! {
            biased;
            _ = cancel.cancelled() => { failure = Some(Failure::Cancelled); break; }
            line = rx.recv() => match line {
                Some(l) => {
                    idle = Instant::now() + limits.idle;
                    let out = p.line(agent.provider, &l);
                    if !out.is_empty() { emit(&out); }
                    // Um processo em segundo plano pode segurar o stdout aberto;
                    // depois da resposta final só damos um tempo curto.
                    grace = p.finished.then(|| Instant::now() + Duration::from_secs(5));
                }
                None => break,
            },
            Some(b) = err_rx.recv() => {
                errs.extend(b);
                let cut = errs.len().saturating_sub(4096);
                errs.drain(..cut);
            }
            s = child.wait(), if exit.is_none() => {
                exit = Some(s);
                grace.get_or_insert(Instant::now() + Duration::from_secs(2));
            }
            _ = tokio::time::sleep_until(deadline) => {
                if grace.is_none() {
                    failure = Some(Failure::Error(if deadline == hard {
                        format!("passou do limite de {} min", limits.total.as_secs() / 60)
                    } else {
                        format!("ficou {} s sem responder", limits.idle.as_secs())
                    }));
                }
                break;
            }
        }
    }
    if exit.is_none() && failure.is_none() {
        exit = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.ok();
    }
    kill_tree(&mut child, pid).await;
    while let Ok(b) = err_rx.try_recv() {
        errs.extend(b);
    }

    if failure.is_none() {
        let errs = clean(&String::from_utf8_lossy(&errs)).trim().to_string();
        if let Some(e) = p.error.take() {
            failure = Some(Failure::Error(e));
        } else if !p.finished {
            let code = match exit {
                Some(Ok(s)) => s.to_string(),
                _ => "sem código de saída".into(),
            };
            failure = Some(Failure::Error(if errs.is_empty() { format!("a CLI terminou sem resposta ({code})") } else { errs }));
        }
    }
    if let Some(Failure::Error(e)) = &failure {
        emit(&p.block(format!("{RED}✗ {}{RESET}\n", clean(e))));
    }
    Outcome { text: p.text, session: p.session, tokens: p.tokens, result: failure.map_or(Ok(()), Err) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_stream() {
        let mut p = Parser::default();
        let mut out = String::new();
        for l in [
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"vou ler"}},"session_id":"s1"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"vou ler"},{"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}]},"session_id":"s1"}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"\u001b[32mok\u001b[0m"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"pronto","usage":{"input_tokens":2,"cache_creation_input_tokens":3,"cache_read_input_tokens":7,"output_tokens":5}}"#,
        ] {
            out += &p.line(Provider::Claude, l);
        }
        assert_eq!(out, format!("vou ler\n{BOLD}$ cargo test{RESET}\n{DIM}  ok{RESET}\n"));
        assert_eq!((p.text.as_str(), p.session.as_deref(), p.finished), ("pronto", Some("s1"), true));
        assert_eq!(p.tokens, Tokens { input: 5, output: 5, cache: 7 });
    }

    #[test]
    fn opencode_final_text_is_the_last_step() {
        let mut p = Parser::default();
        for l in [
            r#"{"type":"step_start","sessionID":"ses_1","part":{}}"#,
            r#"{"type":"text","sessionID":"ses_1","part":{"text":"vou olhar"}}"#,
            r#"{"type":"step_finish","part":{"reason":"tool-calls","tokens":{"input":10,"output":5,"reasoning":0,"cache":{"write":0,"read":0}}}}"#,
        ] {
            p.line(Provider::Opencode, l);
        }
        assert!(!p.finished);
        for l in [
            r#"{"type":"step_start","part":{}}"#,
            r#"{"type":"text","part":{"text":"APROVADO"}}"#,
            r#"{"type":"step_finish","part":{"reason":"stop","tokens":{"input":10,"output":5,"reasoning":1,"cache":{"write":0,"read":4}}}}"#,
        ] {
            p.line(Provider::Opencode, l);
        }
        assert!(p.finished);
        assert_eq!(p.text, "APROVADO");
        assert_eq!(p.tokens, Tokens { input: 20, output: 11, cache: 4 });
    }

    #[test]
    fn reviewer_is_read_only_everywhere() {
        let mut rev = default_agents().pop().unwrap();
        rev.permission = Permission::Total;
        let perm = opencode_permission(&rev);
        assert_eq!(perm["*"], "deny");
        assert!(perm.get("edit").is_none() && perm.get("bash").is_none());
        // A ordem das chaves importa para o OpenCode.
        assert!(perm.to_string().starts_with(r#"{"*":"deny""#));
    }
}
