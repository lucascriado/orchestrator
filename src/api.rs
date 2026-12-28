//! HTTP e WebSocket para a interface.
use crate::accounts::{self, Input};
use crate::attachments::{self, NewAttachment};
use crate::engine::Engine;
use crate::flow::valid_handle;
use crate::model::*;
use crate::projects;
use crate::snapshot;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;

pub type App = State<Arc<Engine>>;

pub struct Error(pub StatusCode, pub String);

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl<T: ToString> From<T> for Error {
    fn from(e: T) -> Self {
        Error(StatusCode::BAD_REQUEST, e.to_string())
    }
}

pub type Res<T> = Result<T, Error>;

#[derive(rust_embed::Embed)]
#[folder = "web"]
struct Web;

pub fn router(engine: Arc<Engine>) -> Router {
    Router::new()
        .route("/api/state", get(state))
        .route("/api/projects", post(add_project))
        .route("/api/folders", get(folders))
        .route("/api/projects/{id}", delete(projects::remove).patch(projects::rename))
        .route("/api/projects/{id}/git", get(projects::git))
        .route("/api/projects/{id}/diff", get(projects::diff))
        .route("/api/projects/{id}/branch", post(projects::switch))
        .route("/api/projects/{id}/commit", post(projects::commit))
        .route("/api/projects/{id}/fetch", post(projects::fetch))
        .route("/api/tasks", post(create_task))
        .route("/api/tasks/{id}", delete(delete_task))
        .route("/api/tasks/{id}/message", post(message))
        .route("/api/tasks/{id}/retry", post(retry))
        .route("/api/tasks/{id}/cancel", post(cancel))
        .route("/api/tasks/{id}/log/{agent}", get(log))
        .route("/api/tasks/{id}/diff", get(diff))
        .route("/api/tasks/{id}/attachments/{token}", get(attachment))
        .route("/api/uploads", post(upload).layer(DefaultBodyLimit::max(attachments::MAX_BYTES)))
        .route("/api/agents", put(put_agents))
        .route("/api/settings", put(put_settings))
        .route("/api/accounts", get(get_accounts))
        .route("/api/models", get(models))
        .route("/api/usage", get(usage))
        .route("/ws", get(events))
        .route("/ws/pty/{provider}/{action}", get(pty))
        .fallback(asset)
        .layer(middleware::from_fn(local_only))
        .with_state(engine)
}

/// Este servidor executa código na máquina da pessoa. Um site qualquer aberto
/// no navegador consegue mandar requisições para localhost, então só aceitamos
/// `Host` local (contra DNS rebinding) e `Origin` igual ao host (contra CSRF).
fn is_local(h: &HeaderMap) -> bool {
    let get = |k| h.get(k).and_then(|v: &header::HeaderValue| v.to_str().ok());
    let Some(host) = get(header::HOST) else { return false };
    let name = host.rsplit_once(':').map_or(host, |(n, _)| n);
    if !matches!(name, "localhost" | "127.0.0.1") {
        return false;
    }
    match h.get(header::ORIGIN) {
        None => true,
        Some(o) => o.to_str().is_ok_and(|o| o == format!("http://{host}")),
    }
}

async fn local_only(req: Request, next: Next) -> Response {
    if !is_local(req.headers()) {
        return (StatusCode::FORBIDDEN, "acesso permitido só por localhost").into_response();
    }
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    let csp = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; frame-ancestors 'none'";
    h.insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static(csp));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    h.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-cache"));
    res
}

async fn asset(uri: Uri) -> Response {
    let path = match uri.path().trim_start_matches('/') {
        "" => "index.html",
        p => p,
    };
    let Some(f) = Web::get(path) else { return StatusCode::NOT_FOUND.into_response() };
    let mime = match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("woff2") => "font/woff2",
        _ => "text/plain; charset=utf-8",
    };
    ([(header::CONTENT_TYPE, mime)], f.data).into_response()
}

async fn state(State(e): App) -> Json<serde_json::Value> {
    Json(e.store.read(|db| {
        json!({"tasks": db.tasks, "projects": db.projects, "agents": db.agents, "settings": db.settings})
    }))
}

#[derive(Deserialize)]
struct NewProject {
    path: String,
    #[serde(default)]
    init: bool,
}

async fn add_project(State(e): App, Json(b): Json<NewProject>) -> Res<Json<Project>> {
    register_project(&e, &b.path, b.init).await.map(Json)
}

fn expand(path: &str) -> Res<PathBuf> {
    let path = path.trim();
    let full = match (path.strip_prefix('~'), std::env::home_dir()) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(['/', '\\']) => home.join(rest.trim_start_matches(['/', '\\'])),
        _ => PathBuf::from(path),
    };
    if !full.is_absolute() {
        return Err("use o caminho completo da pasta".into());
    }
    if !full.is_dir() {
        return Err("essa pasta não existe".into());
    }
    // Remontar pelos componentes tira barras repetidas e a do final.
    Ok(full.components().collect())
}

#[derive(Serialize)]
struct Folder {
    name: String,
    path: String,
    git: bool,
}

fn subfolders(dir: &FsPath) -> Res<Vec<Folder>> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("não consegui abrir {}: {e}", dir.display()))?;
    let mut out: Vec<Folder> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(name, _)| !name.starts_with(['.', '$']))
        .map(|(name, p)| Folder { name, git: p.join(".git").exists(), path: p.to_string_lossy().into_owned() })
        .collect();
    out.sort_by_key(|f| f.name.to_lowercase());
    Ok(out)
}

#[derive(Deserialize)]
struct FolderQuery {
    #[serde(default)]
    path: String,
}

/// Navegação para o seletor de pastas: só nomes de pastas, nunca arquivos.
async fn folders(Query(q): Query<FolderQuery>) -> Res<Json<serde_json::Value>> {
    tokio::task::spawn_blocking(move || {
        let dir = expand(if q.path.trim().is_empty() { "~" } else { &q.path })?;
        let drives: Vec<String> = if cfg!(windows) {
            ('C'..='Z').map(|c| format!("{c}:\\")).filter(|d| FsPath::new(d).is_dir()).collect()
        } else {
            vec![]
        };
        Ok(Json(json!({
            "path": dir.to_string_lossy(),
            "parent": dir.parent().map(|p| p.to_string_lossy()),
            "git": dir.join(".git").exists(),
            "folders": subfolders(&dir)?,
            "drives": drives,
        })))
    })
    .await?
}

pub async fn register_project(e: &Engine, path: &str, init: bool) -> Res<Project> {
    let full = expand(path)?;
    if let Err(err) = snapshot::root(&full).await {
        // Outros erros (git ausente, pasta de outro dono) não se resolvem com git init.
        if !err.to_string().contains("not a git repository") {
            return Err(err.into());
        }
        if full.parent().is_none() || std::env::home_dir().is_some_and(|h| h == full) {
            return Err("essa pasta é ampla demais; escolha a pasta de um projeto".into());
        }
        let inner = subfolders(&full)?.into_iter().find(|f| f.git);
        if let Some(f) = inner {
            return Err(format!("essa pasta reúne vários projetos; escolha um deles, como {}", f.name).into());
        }
        if !init {
            return Err(Error(StatusCode::CONFLICT, "a pasta não é um repositório git; ele é usado para saber o que cada tarefa mudou".into()));
        }
        snapshot::init(&full).await?;
    }
    let path = full.to_string_lossy().into_owned();
    if let Some(p) = e.store.read(|db| db.projects.iter().find(|p| FsPath::new(&p.path) == full).cloned()) {
        return Ok(p);
    }
    let name = full.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
    let p = Project { id: e.store.new_id("p"), name, path };
    e.store.write(|db| db.projects.push(p.clone()));
    e.store.send(json!({"type": "reload"}));
    Ok(p)
}

#[derive(Deserialize)]
struct NewTask {
    text: String,
    project_id: String,
    mode: Mode,
    #[serde(default)]
    attachments: Vec<NewAttachment>,
}

async fn create_task(State(e): App, Json(b): Json<NewTask>) -> Res<Json<Task>> {
    Ok(Json(e.create(&b.text, &b.project_id, b.mode, &b.attachments)?))
}

async fn delete_task(State(e): App, Path(id): Path<String>) -> Res<StatusCode> {
    if e.is_running(&id) {
        return Err("pare a tarefa antes de apagar".into());
    }
    if e.store.task(&id).is_none() {
        return Err("tarefa não encontrada".into());
    }
    e.store.delete_task(&id);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Text {
    text: String,
    #[serde(default)]
    attachments: Vec<NewAttachment>,
}

async fn upload(State(e): App, body: Bytes) -> Res<Json<serde_json::Value>> {
    let id = attachments::upload(&e.store.uploads(), &e.store.new_id("u"), &body)?;
    Ok(Json(json!({"id": id})))
}

async fn attachment(State(e): App, Path((id, token)): Path<(String, String)>) -> Res<Response> {
    let t = e.store.task(&id).ok_or("tarefa não encontrada")?;
    let a = t.attachments.iter().find(|a| a.token == token).ok_or("anexo não encontrado")?;
    let bytes = std::fs::read(e.store.attachments_dir(&id).join(&a.file)).map_err(|_| "o arquivo do anexo sumiu")?;
    Ok(([(header::CONTENT_TYPE, attachments::mime(&a.file))], bytes).into_response())
}

async fn message(State(e): App, Path(id): Path<String>, Json(b): Json<Text>) -> Res<StatusCode> {
    e.message(&id, &b.text, &b.attachments)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn retry(State(e): App, Path(id): Path<String>) -> Res<StatusCode> {
    e.retry(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel(State(e): App, Path(id): Path<String>) -> StatusCode {
    e.cancel(&id);
    StatusCode::NO_CONTENT
}

async fn log(State(e): App, Path((id, agent)): Path<(String, String)>) -> Res<Vec<u8>> {
    // Os dois viram nome de arquivo.
    if !valid_handle(&agent) || e.store.task(&id).is_none() {
        return Err("terminal não encontrado".into());
    }
    Ok(e.store.log(&id, &agent))
}

async fn diff(State(e): App, Path(id): Path<String>) -> Res<String> {
    let t = e.store.task(&id).ok_or("tarefa não encontrada")?;
    if t.status == Status::Running {
        let dir = e.store.read(|db| db.projects.iter().find(|p| p.id == t.project_id).map(|p| PathBuf::from(&p.path)));
        if let (Some(dir), Some(base)) = (dir, t.flow.base_tree) {
            let tree = snapshot::take(&dir).await?;
            return Ok(snapshot::diff(&dir, &base, &tree).await?);
        }
    }
    Ok(e.store.diff(&id))
}

async fn put_agents(State(e): App, Json(mut agents): Json<Vec<Agent>>) -> Res<StatusCode> {
    for (i, a) in agents.iter_mut().enumerate() {
        a.id = a.id.trim().trim_start_matches('@').to_lowercase();
        a.model = a.model.trim().to_string();
        if attachments::is_token(&a.id) {
            return Err(format!("{} é reservado para imagens", a.id).into());
        }
        if !valid_handle(&a.id) || a.id == "você" || a.id == "fluxo" {
            return Err(format!("nome inválido no agente {}: use letras, números, - e _", i + 1).into());
        }
        // Os valores viram argumentos da CLI; não podem ser lidos como opções.
        if a.model.is_empty() || a.model.starts_with('-') || a.effort.starts_with('-') {
            return Err(format!("modelo ou esforço inválido em @{}", a.id).into());
        }
    }
    let wrong = |a: &&Agent| match a.provider {
        Provider::Opencode => !a.model.contains('/'),
        Provider::Claude => a.model.contains('/') || a.model.starts_with("gpt-"),
        Provider::Codex => a.model.contains('/') || a.model.starts_with("claude"),
    };
    if let Some(a) = agents.iter().find(wrong) {
        return Err(match a.provider {
            Provider::Opencode => format!("@{}: no OpenCode o modelo tem a forma provedor/modelo", a.id),
            Provider::Claude => format!("@{}: {} não é um modelo do Claude Code", a.id, a.model),
            Provider::Codex => format!("@{}: {} não é um modelo do Codex", a.id, a.model),
        }
        .into());
    }
    let mut ids: Vec<_> = agents.iter().map(|a| a.id.clone()).collect();
    ids.sort();
    ids.dedup();
    if ids.len() != agents.len() {
        return Err("dois agentes têm o mesmo nome".into());
    }
    if !agents.iter().any(|a| a.role == Role::Execute) {
        return Err("é preciso ter pelo menos um executor".into());
    }
    e.store.write(|db| {
        // Uma sessão só existe na CLI que a criou.
        for old in &db.agents {
            if agents.iter().find(|a| a.id == old.id).is_none_or(|a| a.provider != old.provider) {
                db.tasks.iter_mut().for_each(|t| drop(t.sessions.remove(&old.id)));
            }
        }
        db.agents = agents;
    });
    e.store.send(json!({"type": "reload"}));
    Ok(StatusCode::NO_CONTENT)
}

async fn put_settings(State(e): App, Json(s): Json<Settings>) -> Res<StatusCode> {
    if s.max_steps == 0 || s.max_steps > 50 || s.max_fix_rounds > 10 {
        return Err("use de 1 a 50 execuções e de 0 a 10 correções".into());
    }
    if !(10..=86_400).contains(&s.step_timeout_secs) || !(10..=86_400).contains(&s.idle_timeout_secs) {
        return Err("os tempos precisam ficar entre 10 segundos e 24 horas".into());
    }
    e.store.write(|db| db.settings = s);
    e.store.send(json!({"type": "reload"}));
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct UsageQuery {
    #[serde(default)]
    force: bool,
}

async fn usage(State(e): App, Query(q): Query<UsageQuery>) -> Json<serde_json::Value> {
    let get = |p| e.limits.get(&e.bins, p, q.force);
    let (claude, opencode, codex) = tokio::join!(get(Provider::Claude), get(Provider::Opencode), get(Provider::Codex));
    Json(json!({"claude": claude, "opencode": opencode, "codex": codex, "spent": e.store.read(|db| db.spent.clone())}))
}

async fn get_accounts(State(e): App) -> Json<serde_json::Value> {
    let (claude, opencode, codex) = tokio::join!(accounts::claude(&e.bins), accounts::opencode(&e.bins), accounts::codex(&e.bins));
    Json(json!({"claude": claude, "opencode": opencode, "codex": codex}))
}

async fn models(State(e): App) -> Json<serde_json::Value> {
    let (opencode, codex) = tokio::join!(accounts::opencode_models(&e.bins), accounts::codex_models(&e.bins));
    Json(json!({"opencode": opencode, "codex": codex}))
}

async fn events(State(e): App, ws: WebSocketUpgrade) -> Response {
    let mut rx = e.store.events.subscribe();
    ws.on_upgrade(move |mut s: WebSocket| async move {
        loop {
            tokio::select! {
                ev = rx.recv() => {
                    let msg = match ev {
                        Ok(m) => m,
                        // A interface ficou para trás: ela recarrega tudo.
                        Err(RecvError::Lagged(_)) => json!({"type": "resync"}).to_string(),
                        Err(RecvError::Closed) => break,
                    };
                    if s.send(Message::Text(msg.into())).await.is_err() { break; }
                }
                m = s.recv() => if !matches!(m, Some(Ok(_))) { break; },
            }
        }
    })
}

#[derive(Deserialize)]
struct Size {
    cols: u16,
    rows: u16,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum PtyMsg {
    In(String),
    Resize(u16, u16),
}

async fn pty(State(e): App, Path((provider, action)): Path<(String, String)>, Query(q): Query<Size>, ws: WebSocketUpgrade) -> Res<Response> {
    let (p, args) = accounts::action(&provider, &action).ok_or("ação desconhecida")?;
    Ok(ws.on_upgrade(move |mut s: WebSocket| async move {
        let mut pty = match accounts::open_pty(&e.bins, p, args, q.cols.max(20), q.rows.max(5)) {
            Ok(p) => p,
            Err(err) => {
                let _ = s.send(Message::Text(format!("não consegui abrir: {err:#}\r\n").into())).await;
                return;
            }
        };
        loop {
            tokio::select! {
                out = pty.output.recv() => match out {
                    Some(b) if !b.is_empty() => if s.send(Message::Binary(b.into())).await.is_err() { break; },
                    _ => break,
                },
                m = s.recv() => match m {
                    Some(Ok(Message::Text(t))) => {
                        let _ = match serde_json::from_str(&t) {
                            Ok(PtyMsg::In(d)) => pty.input.send(Input::Data(d)),
                            Ok(PtyMsg::Resize(c, r)) => pty.input.send(Input::Resize(c, r)),
                            Err(_) => Ok(()),
                        };
                    }
                    Some(Ok(_)) => {}
                    _ => break,
                },
            }
        }
        let _ = s.send(Message::Close(None)).await;
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_same_origin_localhost() {
        let ok = |host: &str, origin: Option<&str>| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, host.parse().unwrap());
            if let Some(o) = origin {
                h.insert(header::ORIGIN, o.parse().unwrap());
            }
            is_local(&h)
        };
        assert!(ok("localhost:4700", None));
        assert!(ok("127.0.0.1:4700", Some("http://127.0.0.1:4700")));
        assert!(!ok("evil.com:4700", None));
        assert!(!ok("localhost:4700", Some("https://evil.com")));
        assert!(!ok("localhost:4700", Some("http://localhost:3000")));
        assert!(!ok("localhost:4700", Some("null")));
    }
}
