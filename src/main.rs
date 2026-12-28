mod accounts;
mod api;
mod attachments;
mod engine;
mod flow;
mod model;
mod projects;
mod runner;
mod snapshot;
mod store;
mod usage;
#[cfg(all(test, unix))]
mod e2e;

use anyhow::{Context, Result};
use std::path::PathBuf;

const HELP: &str = "orchestrator: agentes locais com Claude Code, OpenCode e Codex (ChatGPT)

uso: orchestrator [opções]

  --port N       porta em 127.0.0.1 (padrão 4700)
  --data PASTA   onde guardar tarefas e terminais (padrão ~/.orchestrator)
  --no-open      não abrir o navegador
  -h, --help     esta ajuda

Rodando dentro de um repositório git, ele já entra na lista de projetos.";

fn open_browser(url: &str) {
    let (cmd, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[url])
    } else if cfg!(windows) {
        ("explorer", &[url])
    } else {
        ("xdg-open", &[url])
    };
    let null = std::process::Stdio::null;
    let _ = std::process::Command::new(cmd).args(args).stdin(null()).stdout(null()).stderr(null()).spawn();
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut port = 4700u16;
    let mut open = true;
    let mut data: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = args.next().and_then(|p| p.parse().ok()).context("--port precisa de um número")?,
            "--data" => data = Some(args.next().context("--data precisa de uma pasta")?.into()),
            "--no-open" => open = false,
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            _ => anyhow::bail!("opção desconhecida: {a}\n\n{HELP}"),
        }
    }
    let data = match data {
        Some(d) => d,
        None => std::env::home_dir().context("não achei a pasta do usuário; use --data")?.join(".orchestrator"),
    };
    // A porta vem antes do estado: uma segunda cópia para aqui, sem mexer no arquivo.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("a porta {port} está ocupada; o orchestrator já está aberto? (use --port para mudar)"))?;
    let engine = engine::Engine::new(store::Store::open(data)?, runner::Bins::from_env());
    if let Ok(cwd) = std::env::current_dir() {
        if snapshot::root(&cwd).await.is_ok() {
            let _ = api::register_project(&engine, &cwd.to_string_lossy(), false).await;
        }
    }
    let url = format!("http://localhost:{port}");
    println!("orchestrator em {url}");
    if open {
        open_browser(&url);
    }
    tokio::select! {
        r = axum::serve(listener, api::router(engine.clone())) => r?,
        _ = tokio::signal::ctrl_c() => {
            engine.cancel_all();
            // Espera os agentes encerrarem para não deixar processo órfão.
            for _ in 0..50 {
                if engine.store.read(|db| !db.tasks.iter().any(|t| t.status.active())) { break; }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }
    Ok(())
}
