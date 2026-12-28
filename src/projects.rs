//! Git de cada projeto: branches, alterações e commit, sempre a pedido da pessoa.
use crate::api::{App, Error, Res};
use crate::engine::Engine;
use crate::model::{Project, Status};
use crate::snapshot;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;
use tokio::sync::OwnedMutexGuard;

fn find(e: &Engine, id: &str) -> Res<PathBuf> {
    let p = e.store.read(|db| db.projects.iter().find(|p| p.id == id).map(|p| PathBuf::from(&p.path)));
    let p = p.ok_or("projeto não encontrado")?;
    if !p.is_dir() {
        return Err(format!("a pasta {} não existe mais", p.display()).into());
    }
    Ok(p)
}

/// Impede mexer no repositório enquanto um agente trabalha nele, e vice-versa.
async fn exclusive(e: &Engine, dir: &std::path::Path) -> Res<OwnedMutexGuard<()>> {
    e.lock_for(dir)
        .await?
        .try_lock_owned()
        .map_err(|_| Error(StatusCode::CONFLICT, "há uma tarefa rodando neste repositório; espere ou pare antes".into()))
}

#[derive(Deserialize)]
pub struct Rename {
    name: String,
}

pub async fn rename(State(e): App, Path(id): Path<String>, Json(b): Json<Rename>) -> Res<Json<Project>> {
    let name = b.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 60 {
        return Err("o nome precisa ter de 1 a 60 caracteres".into());
    }
    let p = e.store.write(|db| {
        let p = db.projects.iter_mut().find(|p| p.id == id)?;
        p.name = name;
        Some(p.clone())
    });
    e.store.send(json!({"type": "reload"}));
    Ok(Json(p.ok_or("projeto não encontrado")?))
}

/// Tira o projeto e o histórico dele daqui. A pasta no disco não muda.
pub async fn remove(State(e): App, Path(id): Path<String>) -> Res<StatusCode> {
    let tasks: Vec<_> = e
        .store
        .read(|db| db.tasks.iter().filter(|t| t.project_id == id).map(|t| (t.id.clone(), t.status)).collect());
    if tasks.iter().any(|(t, s): &(String, Status)| s.active() || e.is_running(t)) {
        return Err("há uma tarefa rodando neste projeto".into());
    }
    e.store.write(|db| db.projects.retain(|p| p.id != id));
    for (t, _) in tasks {
        e.store.delete_task(&t);
    }
    e.store.send(json!({"type": "reload"}));
    Ok(StatusCode::NO_CONTENT)
}

pub async fn git(State(e): App, Path(id): Path<String>) -> Res<Json<snapshot::GitState>> {
    Ok(Json(snapshot::state(&find(&e, &id)?).await?))
}

/// Tudo que ainda não foi commitado, incluindo arquivos novos.
pub async fn diff(State(e): App, Path(id): Path<String>) -> Res<String> {
    let dir = find(&e, &id)?;
    let (head, now) = (snapshot::head(&dir).await?, snapshot::take(&dir).await?);
    Ok(snapshot::diff(&dir, &head, &now).await?)
}

#[derive(Deserialize)]
pub struct Switch {
    name: String,
    kind: snapshot::Target,
}

pub async fn switch(State(e): App, Path(id): Path<String>, Json(b): Json<Switch>) -> Res<Json<snapshot::GitState>> {
    let dir = find(&e, &id)?;
    let _guard = exclusive(&e, &dir).await?;
    snapshot::switch(&dir, b.name.trim(), b.kind).await?;
    Ok(Json(snapshot::state(&dir).await?))
}

#[derive(Deserialize)]
pub struct Commit {
    message: String,
}

pub async fn commit(State(e): App, Path(id): Path<String>, Json(b): Json<Commit>) -> Res<Json<snapshot::GitState>> {
    let dir = find(&e, &id)?;
    if b.message.trim().is_empty() {
        return Err("escreva a mensagem do commit".into());
    }
    let _guard = exclusive(&e, &dir).await?;
    snapshot::commit(&dir, b.message.trim()).await?;
    Ok(Json(snapshot::state(&dir).await?))
}

pub async fn fetch(State(e): App, Path(id): Path<String>) -> Res<Json<snapshot::GitState>> {
    let dir = find(&e, &id)?;
    snapshot::fetch(&dir).await?;
    Ok(Json(snapshot::state(&dir).await?))
}
