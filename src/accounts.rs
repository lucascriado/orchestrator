//! Contas: pergunta às próprias CLIs quem está conectado e abre o login delas
//! num terminal de verdade. Nenhuma credencial passa por aqui.
use crate::model::Provider;
use crate::runner::{clean, Bins, PAID_ENV};
use anyhow::Result;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

#[derive(Serialize, Default)]
pub struct Account {
    pub installed: bool,
    pub version: String,
    pub connected: bool,
    pub detail: String,
    /// Uma chave de API no ambiente, que o orchestrator ignora.
    pub ignored_env: Vec<&'static str>,
}

async fn output(bins: &Bins, p: Provider, args: &[&str]) -> Option<String> {
    let mut c = Command::new(bins.get(p));
    c.args(args).stdin(Stdio::null()).kill_on_drop(true);
    for k in PAID_ENV {
        c.env_remove(k);
    }
    let out = tokio::time::timeout(Duration::from_secs(20), c.output()).await.ok()?.ok()?;
    // O Codex responde o estado do login na saída de erro.
    let raw = if p == Provider::Codex && out.stdout.is_empty() { &out.stderr } else { &out.stdout };
    Some(clean(&String::from_utf8_lossy(raw)))
}

fn ignored(prefix: &str) -> Vec<&'static str> {
    PAID_ENV.iter().copied().filter(|k| k.starts_with(prefix) && std::env::var_os(k).is_some()).collect()
}

pub async fn claude(bins: &Bins) -> Account {
    let p = Provider::Claude;
    let (version, status) = tokio::join!(output(bins, p, &["--version"]), output(bins, p, &["auth", "status"]));
    let Some(version) = version else { return Account::default() };
    let v: Value = status.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let detail = ["email", "subscriptionType", "authMethod"].iter().filter_map(|k| v[k].as_str()).collect::<Vec<_>>().join(" · ");
    Account {
        installed: true,
        version: version.trim().into(),
        connected: v["loggedIn"] == true,
        detail,
        ignored_env: ignored("ANTHROPIC"),
    }
}

/// Nomes na seção de credenciais de `opencode auth list` (sem as do ambiente).
fn opencode_credentials(list: &str) -> Vec<String> {
    list.lines()
        .take_while(|l| !l.contains("Environment"))
        .filter_map(|l| l.trim().strip_prefix(['●', '•']))
        .map(|l| l.trim().to_string())
        .collect()
}

pub async fn opencode(bins: &Bins) -> Account {
    let p = Provider::Opencode;
    let (version, list) = tokio::join!(output(bins, p, &["--version"]), output(bins, p, &["auth", "list"]));
    let Some(version) = version else { return Account::default() };
    let creds = opencode_credentials(&list.unwrap_or_default());
    Account {
        installed: true,
        version: version.trim().into(),
        connected: !creds.is_empty(),
        detail: creds.join(" · "),
        ignored_env: vec![],
    }
}

/// Só aceita a conta do ChatGPT: com chave de API, cada uso seria cobrado.
fn chatgpt_login(status: &str) -> Result<String, String> {
    if status.contains("API key") || status.contains("Bedrock") {
        return Err("o Codex está com uma chave de API, que cobra por uso; conecte a conta do ChatGPT em Contas".into());
    }
    let line = status.lines().map(str::trim).find(|l| l.starts_with("Logged in"));
    line.map(str::to_string).ok_or_else(|| "o ChatGPT não está conectado; entre em Contas".into())
}

pub async fn codex_login(bins: &Bins) -> Result<String, String> {
    let status = output(bins, Provider::Codex, &["login", "status"]).await;
    chatgpt_login(&status.ok_or("CLI não encontrada: codex. Veja a aba Contas.")?)
}

pub async fn codex(bins: &Bins) -> Account {
    let (version, login) = tokio::join!(output(bins, Provider::Codex, &["--version"]), codex_login(bins));
    let Some(version) = version else { return Account::default() };
    let connected = login.is_ok();
    // Sem login não há detalhe a dar, a não ser a chave de API que recusamos.
    let detail = login.map(|_| "conta do ChatGPT".to_string()).unwrap_or_else(|e| if e.contains("chave") { e } else { String::new() });
    Account { installed: true, version: version.trim().into(), connected, detail, ignored_env: [ignored("OPENAI"), ignored("CODEX")].concat() }
}

/// Pergunta ao `codex app-server`, pelo protocolo dele. Nada vai ao modelo.
pub async fn codex_ask(bins: &Bins, method: &str, params: Value) -> Result<Value, String> {
    let mut c = Command::new(bins.get(Provider::Codex));
    c.arg("app-server").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    for k in PAID_ENV {
        c.env_remove(k);
    }
    let mut child = c.spawn().map_err(|_| "o Codex não está instalado")?;
    let (mut stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let info = json!({"name": "orchestrator", "title": "orchestrator", "version": env!("CARGO_PKG_VERSION")});
    let answer = tokio::time::timeout(Duration::from_secs(20), async {
        let mut lines = BufReader::new(stdout).lines();
        // Só pergunta depois que a apresentação foi aceita.
        for (id, m, p) in [(1, "initialize", json!({"clientInfo": info})), (2, method, params)] {
            let hello = if id == 2 { "{\"method\":\"initialized\"}\n" } else { "" };
            let ask = format!("{hello}{}\n", json!({"id": id, "method": m, "params": p}));
            stdin.write_all(ask.as_bytes()).await.ok()?;
            loop {
                let v: Value = serde_json::from_str(&lines.next_line().await.ok()??).unwrap_or_default();
                if v["id"] == id && v.get("method").is_none() {
                    if id == 2 || v["error"].is_object() {
                        return Some(v);
                    }
                    break;
                }
            }
        }
        None
    })
    .await;
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
    let v = answer.ok().flatten().ok_or("o Codex não respondeu; confira se ele está atualizado")?;
    match v["error"]["message"].as_str() {
        Some(e) => Err(clean(e)),
        None => Ok(v["result"].clone()),
    }
}

#[derive(Serialize)]
pub struct CodexModel {
    pub id: String,
    pub name: String,
    pub default: bool,
    pub efforts: Vec<String>,
}

pub async fn codex_models(bins: &Bins) -> Vec<CodexModel> {
    let v = codex_ask(bins, "model/list", json!({})).await.unwrap_or_default();
    let list = v["data"].as_array().into_iter().flatten().filter(|m| m["hidden"] != true);
    list.filter_map(|m| {
        let efforts = m["supportedReasoningEfforts"].as_array().into_iter().flatten().filter_map(|e| e["reasoningEffort"].as_str());
        Some(CodexModel {
            id: m["model"].as_str()?.into(),
            name: m["displayName"].as_str().or(m["model"].as_str())?.into(),
            default: m["isDefault"] == true,
            // Estes dois delegam ou seguem trabalhando sozinhos: quem faz isso é o fluxo.
            efforts: efforts.filter(|e| !["ultra", "persistent"].contains(e)).map(str::to_string).collect(),
        })
    })
    .collect()
}

pub async fn opencode_models(bins: &Bins) -> Vec<String> {
    let out = output(bins, Provider::Opencode, &["models"]).await.unwrap_or_default();
    out.lines().map(str::trim).filter(|l| l.contains('/') && !l.contains(' ')).map(str::to_string).collect()
}

/// Só estes comandos podem ser abertos pela interface.
pub fn action(provider: &str, action: &str) -> Option<(Provider, &'static [&'static str])> {
    Some(match (provider, action) {
        ("claude", "login") => (Provider::Claude, &["auth", "login"]),
        ("claude", "logout") => (Provider::Claude, &["auth", "logout"]),
        ("opencode", "login") => (Provider::Opencode, &["auth", "login", "-p", "opencode-go"]),
        ("opencode", "outro") => (Provider::Opencode, &["auth", "login"]),
        ("opencode", "logout") => (Provider::Opencode, &["auth", "logout"]),
        ("codex", "login") => (Provider::Codex, &["login"]),
        ("codex", "codigo") => (Provider::Codex, &["login", "--device-auth"]),
        ("codex", "logout") => (Provider::Codex, &["logout"]),
        _ => return None,
    })
}

pub enum Input {
    Data(String),
    Resize(u16, u16),
}

pub struct Pty {
    pub output: mpsc::Receiver<Vec<u8>>,
    pub input: std::sync::mpsc::Sender<Input>,
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.killer.kill();
    }
}

pub fn open_pty(bins: &Bins, p: Provider, args: &[&str], cols: u16, rows: u16) -> Result<Pty> {
    let size = |cols, rows| PtySize { cols, rows, pixel_width: 0, pixel_height: 0 };
    let pair = native_pty_system().openpty(size(cols, rows))?;
    let mut cmd = CommandBuilder::new(bins.get(p));
    cmd.args(args);
    cmd.env("TERM", "xterm-256color");
    for k in PAID_ENV {
        cmd.env_remove(k);
    }
    if let Some(home) = std::env::home_dir() {
        cmd.cwd(home);
    }
    let mut child = pair.slave.spawn_command(cmd)?;
    drop(pair.slave);
    let killer = child.clone_killer();
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let (out_tx, output) = mpsc::channel(64);
    let (input, in_rx) = std::sync::mpsc::channel();
    let exit_tx = out_tx.clone();
    std::thread::spawn(move || {
        let mut b = [0u8; 4096];
        while let Ok(n @ 1..) = reader.read(&mut b) {
            if out_tx.blocking_send(b[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let master = pair.master;
    std::thread::spawn(move || {
        while let Ok(i) = in_rx.recv() {
            let ok = match i {
                Input::Data(d) => writer.write_all(d.as_bytes()).and_then(|_| writer.flush()).is_ok(),
                Input::Resize(c, r) => master.resize(size(c, r)).is_ok(),
            };
            if !ok {
                break;
            }
        }
    });
    std::thread::spawn(move || {
        let _ = child.wait();
        // Dá tempo de o leitor entregar o final; o vetor vazio marca o fim.
        std::thread::sleep(Duration::from_millis(150));
        let _ = exit_tx.blocking_send(vec![]);
    });
    Ok(Pty { output, input, killer })
}

#[cfg(test)]
mod tests {
    #[test]
    fn codex_only_with_chatgpt() {
        assert!(super::chatgpt_login("WARNING: x\nLogged in using ChatGPT\n").is_ok());
        assert!(super::chatgpt_login("API key configured - sk-***\n").unwrap_err().contains("cobra por uso"));
        assert!(super::chatgpt_login("Not logged in\n").is_err());
    }

    #[test]
    fn credentials_ignore_environment_keys() {
        let list = "T  Credentials /x/auth.json\n|\n●  OpenCode Go api\n|\n—  1 credentials\n\nT  Environment\n|\n●  GitHub Copilot GITHUB_TOKEN\n";
        assert_eq!(super::opencode_credentials(list), ["OpenCode Go api"]);
    }
}
