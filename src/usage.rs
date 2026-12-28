//! Uso das assinaturas. O Claude Code informa os limites pela própria CLI. A do
//! OpenCode ainda não faz isso: a chave do Go é lida do arquivo dela e vai só para
//! opencode.ai, sem ser guardada. Consultar não gasta tokens.
use crate::model::{now, Provider, Task, Tokens};
use crate::runner::{Bins, PAID_ENV};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;

const GO_URL: &str = "https://opencode.ai/zen/go/v1/usage";
const HOUR: u64 = 3_600_000;
const KEEP: u64 = 62 * 24 * HOUR;

/// Uma janela de limite da assinatura.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Window {
    pub name: String,
    /// 0 a 100.
    pub percent: f64,
    /// Quando renova, como a origem informou (texto ISO ou época).
    pub resets: Value,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Limits {
    pub windows: Vec<Window>,
    /// A conta cobra à parte quando o limite acaba.
    pub extra: bool,
    pub error: String,
    /// Quando `windows` foi lido.
    pub at: u64,
}

enum Fail {
    /// Não há o que mostrar: sem conta, sem assinatura.
    Gone(&'static str),
    /// Falhou agora; o último valor lido ainda serve.
    Now(String),
}

#[derive(Default)]
pub struct Cache {
    claude: Mutex<(u64, Limits)>,
    opencode: Mutex<(u64, Limits)>,
    codex: Mutex<(u64, Limits)>,
}

impl Cache {
    /// Consulta no máximo uma vez por minuto (10 s quando a pessoa pede
    /// ou ainda não há o que mostrar, como logo depois de conectar), porque a
    /// origem recusa quem pergunta demais.
    pub async fn get(&self, bins: &Bins, p: Provider, force: bool) -> Limits {
        let slot = match p {
            Provider::Claude => &self.claude,
            Provider::Opencode => &self.opencode,
            Provider::Codex => &self.codex,
        };
        let mut slot = slot.lock().await;
        if slot.0 > 0 && now().saturating_sub(slot.0) < if force || slot.1.windows.is_empty() { 10_000 } else { 60_000 } {
            return slot.1.clone();
        }
        let read = match p {
            Provider::Claude => claude(bins).await,
            Provider::Opencode => opencode_go().await,
            Provider::Codex => codex(bins).await,
        };
        let limits = match read {
            Ok(l) => Limits { at: now(), ..l },
            Err(Fail::Gone(e)) => Limits { error: e.into(), ..Default::default() },
            Err(Fail::Now(error)) => Limits { error, ..slot.1.clone() },
        };
        *slot = (now(), limits.clone());
        limits
    }
}

fn window(name: &str, v: &Value) -> Option<Window> {
    let percent = v["utilization"].as_f64().or(v["percent"].as_f64())?;
    let resets = [&v["resets_at"], &v["resetsAt"]].into_iter().find(|r| !r.is_null()).cloned().unwrap_or_default();
    Some(Window { name: name.into(), percent: percent.clamp(0.0, 100.0), resets })
}

/// Pergunta pelo protocolo de controle da CLI: nenhuma mensagem vai ao modelo.
async fn claude(bins: &Bins) -> Result<Limits, Fail> {
    let mut c = Command::new(bins.get(Provider::Claude));
    c.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]);
    c.args(["--strict-mcp-config", "--no-session-persistence"]);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    for k in PAID_ENV {
        c.env_remove(k);
    }
    c.env_remove("CLAUDECODE");
    if let Some(home) = std::env::home_dir() {
        c.current_dir(home);
    }
    let mut child = c.spawn().map_err(|_| Fail::Gone("o Claude Code não está instalado"))?;
    let (mut stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let ask = json!({"type": "control_request", "request_id": "uso", "request": {"subtype": "get_usage", "skip_behaviors": true}});
    let answer = tokio::time::timeout(Duration::from_secs(25), async {
        stdin.write_all(format!("{ask}\n").as_bytes()).await.ok()?;
        stdin.flush().await.ok()?;
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            let v: Value = serde_json::from_str(&l).unwrap_or_default();
            if v["type"] == "control_response" && v["response"]["request_id"] == "uso" {
                return Some(v["response"].clone());
            }
        }
        None
    })
    .await;
    // Fechar a entrada encerra a CLI, inclusive atrás do .cmd do Windows.
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
    match answer {
        Err(_) => Err(Fail::Now("o Claude Code não respondeu".into())),
        Ok(None) => Err(Fail::Now("não consegui perguntar ao Claude Code; confira se ele está atualizado".into())),
        Ok(Some(v)) => claude_limits(&v),
    }
}

fn claude_limits(v: &Value) -> Result<Limits, Fail> {
    if v["subtype"] != "success" {
        return Err(Fail::Gone("esta versão do Claude Code não informa o uso; atualize com claude update"));
    }
    let r = &v["response"];
    if r["rate_limits_available"] != true {
        return Err(Fail::Gone("sem limites para mostrar; confira se a conta Pro ou Max está conectada"));
    }
    let l = &r["rate_limits"];
    let mut windows: Vec<_> = [
        ("5 horas", "five_hour"),
        ("semana", "seven_day"),
        ("semana, só Opus", "seven_day_opus"),
        ("semana, só Sonnet", "seven_day_sonnet"),
    ]
    .iter()
    .filter_map(|(name, k)| window(name, &l[k]))
    .collect();
    for m in l["model_scoped"].as_array().into_iter().flatten() {
        let name = format!("semana, só {}", m["display_name"].as_str().unwrap_or("um modelo"));
        if !windows.iter().any(|w| w.name == name) {
            windows.extend(window(&name, m));
        }
    }
    if windows.is_empty() {
        return Err(Fail::Now("o Claude Code não conseguiu ler os limites agora".into()));
    }
    Ok(Limits { windows, extra: l["extra_usage"]["is_enabled"] == true, ..Default::default() })
}

/// O mesmo lugar em que a CLI do OpenCode guarda os logins, em todos os sistemas.
fn go_key() -> Option<String> {
    let data = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    let data = data.or_else(|| Some(std::env::home_dir()?.join(".local").join("share")))?;
    let v: Value = serde_json::from_slice(&std::fs::read(data.join("opencode").join("auth.json")).ok()?).ok()?;
    let key = v["opencode-go"]["key"].as_str()?.trim();
    // Vai entre aspas na configuração do curl: nada que possa sair delas.
    let safe = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || "-_.~+/=".contains(c));
    safe.then(|| key.to_string())
}

/// Usa o curl do sistema (vem no Windows, no macOS e em quase todo Linux), que já
/// respeita o proxy e os certificados da máquina. A chave vai pela entrada, para
/// não aparecer na lista de processos.
async fn opencode_go() -> Result<Limits, Fail> {
    let key = go_key().ok_or(Fail::Gone("conecte o OpenCode Go em Contas para ver o uso"))?;
    let mut c = Command::new("curl");
    c.args(["-q", "-sS", "--proto", "=https", "--max-time", "15", "-w", "\n%{http_code}", "-K", "-", GO_URL]);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let mut child = c.spawn().map_err(|_| Fail::Gone("o curl não está instalado, e é com ele que consulto o uso"))?;
    let mut stdin = child.stdin.take().unwrap();
    let _ = stdin.write_all(format!("header = \"Authorization: Bearer {key}\"\nheader = \"Accept: application/json\"\n").as_bytes()).await;
    drop(stdin);
    let offline = || Fail::Now("não consegui falar com opencode.ai".into());
    let out = child.wait_with_output().await.map_err(|_| offline())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, status) = text.rsplit_once('\n').ok_or_else(offline)?;
    go_limits(status.trim(), body)
}

fn go_limits(status: &str, body: &str) -> Result<Limits, Fail> {
    match status {
        "200" => {}
        "000" => return Err(Fail::Now("não consegui falar com opencode.ai".into())),
        "401" => return Err(Fail::Gone("o OpenCode recusou a chave; reconecte em Contas")),
        "403" => return Err(Fail::Gone("esta conta não tem assinatura OpenCode Go")),
        s => return Err(Fail::Now(format!("o OpenCode respondeu com erro {s}"))),
    }
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let u = &v["usage"];
    let windows: Vec<_> =
        [("5 horas", "rolling"), ("semana", "weekly"), ("mês", "monthly")].iter().filter_map(|(n, k)| window(n, &u[k])).collect();
    if windows.is_empty() {
        return Err(Fail::Now("não entendi a resposta do OpenCode".into()));
    }
    Ok(Limits { windows, ..Default::default() })
}

async fn codex(bins: &Bins) -> Result<Limits, Fail> {
    crate::accounts::codex_login(bins).await.map_err(|e| {
        Fail::Gone(if e.contains("chave") {
            "o Codex está com uma chave de API, que cobra por uso; conecte a conta do ChatGPT em Contas"
        } else {
            "conecte o ChatGPT em Contas para ver o uso"
        })
    })?;
    codex_limits(&crate::accounts::codex_ask(bins, "account/rateLimits/read", Value::Null).await.map_err(Fail::Now)?)
}

fn codex_limits(v: &Value) -> Result<Limits, Fail> {
    let main = &v["rateLimits"];
    // Alguns modelos têm um limite próprio, fora do geral.
    let others = v["rateLimitsByLimitId"].as_object().into_iter().flat_map(|m| m.values()).filter(|l| l["limitId"] != main["limitId"]);
    let mut windows = vec![];
    for (l, only) in std::iter::once((main, false)).chain(others.map(|l| (l, true))) {
        for w in [&l["primary"], &l["secondary"]] {
            let Some(percent) = w["usedPercent"].as_f64() else { continue };
            let mut name = match w["windowDurationMins"].as_u64() {
                Some(10_080) => "semana".to_string(),
                Some(40_000..=45_000) => "mês".into(),
                Some(m) if m >= 1440 => format!("{} dias", m / 1440),
                Some(m) => format!("{} horas", m.div_ceil(60)),
                None => "limite".into(),
            };
            if only {
                name += &format!(", só {}", l["limitName"].as_str().or(l["limitId"].as_str()).unwrap_or("um modelo"));
            }
            windows.push(Window { name, percent: percent.clamp(0.0, 100.0), resets: w["resetsAt"].clone() });
        }
    }
    if windows.is_empty() {
        return Err(Fail::Now("o Codex não informou nenhum limite".into()));
    }
    Ok(Limits { windows, ..Default::default() })
}

/// Tokens gastos pelo orchestrator em uma hora, por modelo. Fica mesmo depois de
/// apagar a tarefa.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Spent {
    /// Início da hora, em ms.
    pub hour: u64,
    pub provider: Provider,
    pub model: String,
    pub runs: u32,
    pub tokens: Tokens,
}

pub fn record(rows: &mut Vec<Spent>, at: u64, provider: Provider, model: &str, t: &Tokens) {
    let hour = at - at % HOUR;
    let i = rows.iter().position(|r| r.hour == hour && r.provider == provider && r.model == model).unwrap_or_else(|| {
        rows.retain(|r| r.hour + KEEP > now());
        rows.push(Spent { hour, provider, model: model.into(), runs: 0, tokens: Tokens::default() });
        rows.len() - 1
    });
    let r = &mut rows[i];
    r.runs += 1;
    r.tokens.input += t.input;
    r.tokens.output += t.output;
    r.tokens.cache += t.cache;
}

/// Aproveita o que já rodou antes de existir este registro. A tarefa não guardava
/// o modelo: vale o que o agente usa hoje.
pub fn from_tasks(tasks: &[Task], agents: &[crate::model::Agent]) -> Vec<Spent> {
    let mut rows = vec![];
    for s in tasks.iter().flat_map(|t| &t.steps) {
        if let Some(a) = agents.iter().find(|a| a.id == s.agent) {
            record(&mut rows, s.started, a.provider, &a.model, &s.tokens);
        }
    }
    rows.retain(|r| r.hour + KEEP > now());
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_answer() {
        let v = json!({"subtype": "success", "response": {"rate_limits_available": true, "rate_limits": {
            "five_hour": {"utilization": 32.4, "resets_at": "2026-12-28T20:00:00Z"},
            "seven_day": {"utilization": 120, "resets_at": null}, "seven_day_opus": null,
            "model_scoped": [{"display_name": "Fable", "utilization": 5, "resets_at": null}],
            "extra_usage": {"is_enabled": true}}}});
        let l = claude_limits(&v).ok().unwrap();
        let got: Vec<_> = l.windows.iter().map(|w| (w.name.as_str(), w.percent)).collect();
        assert_eq!(got, [("5 horas", 32.4), ("semana", 100.0), ("semana, só Fable", 5.0)]);
        assert!(l.extra && l.windows[0].resets == "2026-12-28T20:00:00Z");
        assert!(matches!(claude_limits(&json!({"subtype": "error"})), Err(Fail::Gone(_))));
        assert!(matches!(claude_limits(&json!({"subtype": "success", "response": {"rate_limits_available": true}})), Err(Fail::Now(_))));
    }

    #[test]
    fn codex_answer() {
        let w = |p: u32, m: u32| json!({"usedPercent": p, "windowDurationMins": m, "resetsAt": 1798480000});
        let main = json!({"limitId": "codex", "primary": w(20, 300), "secondary": w(61, 10080)});
        let mini = json!({"limitId": "x", "limitName": "Luna", "primary": w(5, 43200), "secondary": null});
        let l = codex_limits(&json!({"rateLimits": main, "rateLimitsByLimitId": {"codex": main, "x": mini}})).ok().unwrap();
        let got: Vec<_> = l.windows.iter().map(|w| (w.name.as_str(), w.percent)).collect();
        assert_eq!(got, [("5 horas", 20.0), ("semana", 61.0), ("mês, só Luna", 5.0)]);
        assert!(codex_limits(&json!({"rateLimits": {}})).is_err());
    }

    #[test]
    fn go_answer() {
        let body = r#"{"usage":{"rolling":{"status":"ok","percent":12,"resetsAt":"x"},"weekly":{"percent":30},"monthly":{"percent":55}}}"#;
        let l = go_limits("200", body).ok().unwrap();
        assert_eq!(l.windows.iter().map(|w| w.percent).collect::<Vec<_>>(), [12.0, 30.0, 55.0]);
        assert!(matches!(go_limits("403", ""), Err(Fail::Gone(_))));
        assert!(matches!(go_limits("200", "<html>"), Err(Fail::Now(_))));
    }

    #[test]
    fn spent_groups_by_hour_and_forgets_old() {
        let (mut rows, t) = (vec![], Tokens { input: 1, output: 2, cache: 3 });
        let base = now() / HOUR * HOUR;
        record(&mut rows, base - KEEP - 1, Provider::Claude, "a", &t);
        record(&mut rows, base + 1, Provider::Claude, "a", &t);
        record(&mut rows, base + 2, Provider::Claude, "a", &t);
        record(&mut rows, base, Provider::Claude, "b", &t);
        assert_eq!(rows.iter().map(|r| (r.model.as_str(), r.runs, r.tokens.output)).collect::<Vec<_>>(), [("a", 2, 4), ("b", 1, 2)]);
    }
}
