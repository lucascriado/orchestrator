//! Leva uma tarefa do começo ao fim, um agente por vez, sempre com fim garantido.
use crate::attachments::{self, NewAttachment};
use crate::flow::{self, PromptCtx, Ruling, Verdict};
use crate::model::*;
use crate::runner::{self, Bins, Failure, Limits};
use crate::snapshot;
use crate::store::Store;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub struct Engine {
    pub store: Store,
    pub bins: Bins,
    /// Uma tarefa por repositório de cada vez: duas editando a mesma pasta se atropelam.
    locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    running: Mutex<HashMap<String, CancellationToken>>,
    pub limits: crate::usage::Cache,
}

/// Como a rodada parou.
struct End(Status, String);

impl Engine {
    pub fn new(store: Store, bins: Bins) -> Arc<Self> {
        Arc::new(Self { store, bins, locks: Default::default(), running: Default::default(), limits: Default::default() })
    }

    pub fn create(self: &Arc<Self>, text: &str, project_id: &str, mode: Mode, images: &[NewAttachment]) -> Result<Task, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("escreva o que precisa ser feito".into());
        }
        let agents = self.store.read(|db| {
            db.projects.iter().any(|p| p.id == project_id).then(|| db.agents.clone()).ok_or("projeto não encontrado")
        })?;
        let flow = flow::start(text, mode, &agents, None)?;
        let id = self.store.new_id("t");
        let attachments = attachments::claim(&self.store.uploads(), &self.store.attachments_dir(&id), &[], images)?;
        let task = Task {
            id,
            text: text.into(),
            project_id: project_id.into(),
            mode,
            branch: String::new(),
            status: Status::Queued,
            reason: String::new(),
            created: now(),
            updated: now(),
            steps: vec![],
            sessions: Default::default(),
            totals: Default::default(),
            flow,
            attachments,
        };
        self.store.write(|db| db.tasks.push(task.clone()));
        self.store.update(&task.id, |_| ());
        self.spawn(task.id.clone());
        Ok(task)
    }

    /// Continua uma tarefa parada com uma nova mensagem da pessoa.
    pub fn message(self: &Arc<Self>, id: &str, text: &str, images: &[NewAttachment]) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("escreva a mensagem".into());
        }
        let agents = self.store.read(|db| db.agents.clone());
        self.restart(id, |t| {
            let last = t.steps.iter().rev().find(|s| s.role == Role::Execute).map(|s| s.agent.clone());
            let mut flow = flow::start(text, t.mode, &agents, last.as_deref())?;
            if flow.review_only {
                flow.base_tree = t.flow.base_tree.clone();
            } else if let Some(s) = t.steps.last().filter(|s| s.role == Role::Review && s.status == Status::Done) {
                // Quem continua precisa saber o que o revisor apontou.
                let open = flow::verdict(&s.output, &agents, None) != Verdict::Approved;
                flow.findings = open.then(|| s.output.clone());
            }
            let dir = self.store.attachments_dir(&t.id);
            t.attachments.extend(attachments::claim(&self.store.uploads(), &dir, &t.attachments, images)?);
            t.flow = flow;
            Ok(())
        })
    }

    /// Repete do ponto em que falhou.
    pub fn retry(self: &Arc<Self>, id: &str) -> Result<(), String> {
        self.restart(id, |t| {
            if !matches!(t.status, Status::Failed | Status::Cancelled) {
                return Err("só dá para repetir uma tarefa que falhou ou foi parada".into());
            }
            t.flow.steps_used = 0;
            // A sessão pode ser a causa da falha (expirada, corrompida): começa outra.
            if let Some(s) = t.steps.last().filter(|s| s.status == Status::Failed) {
                t.sessions.remove(&s.agent);
            }
            Ok(())
        })
    }

    fn restart(self: &Arc<Self>, id: &str, f: impl FnOnce(&mut Task) -> Result<(), String>) -> Result<(), String> {
        // `running` segura o id até a rodada anterior terminar de verdade.
        if self.running.lock().unwrap().contains_key(id) {
            return Err("a tarefa ainda está rodando".into());
        }
        self.store
            .update(id, |t| {
                if t.status.active() {
                    return Err("a tarefa ainda está rodando".to_string());
                }
                f(t)?;
                t.status = Status::Queued;
                t.reason.clear();
                Ok(())
            })
            .ok_or("tarefa não encontrada")??;
        self.spawn(id.to_string());
        Ok(())
    }

    /// A trava do repositório que contém esta pasta.
    pub async fn lock_for(&self, dir: &std::path::Path) -> Result<Arc<tokio::sync::Mutex<()>>> {
        let root = snapshot::root(dir).await?;
        Ok(self.locks.lock().unwrap().entry(root).or_default().clone())
    }

    pub fn cancel(&self, id: &str) {
        if let Some(c) = self.running.lock().unwrap().get(id) {
            c.cancel();
        }
    }

    pub fn cancel_all(&self) {
        self.running.lock().unwrap().values().for_each(CancellationToken::cancel);
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.running.lock().unwrap().contains_key(id)
    }

    fn spawn(self: &Arc<Self>, id: String) {
        let cancel = CancellationToken::new();
        self.running.lock().unwrap().insert(id.clone(), cancel.clone());
        let me = self.clone();
        tokio::spawn(async move {
            let end = me.drive(&id, &cancel).await.unwrap_or_else(|e| End(Status::Failed, format!("{e:#}")));
            me.running.lock().unwrap().remove(&id);
            me.store.update(&id, |t| {
                t.status = end.0;
                t.reason = end.1;
            });
        });
    }

    async fn drive(&self, id: &str, cancel: &CancellationToken) -> Result<End> {
        let task = self.store.task(id).context("a tarefa sumiu")?;
        let dir = self
            .store
            .read(|db| db.projects.iter().find(|p| p.id == task.project_id).map(|p| PathBuf::from(&p.path)))
            .context("o projeto desta tarefa foi removido")?;
        let lock = self.lock_for(&dir).await?;
        let _guard = tokio::select! {
            g = lock.lock() => g,
            _ = cancel.cancelled() => return Ok(End(Status::Cancelled, String::new())),
        };
        let branch = snapshot::branch(&dir).await.map(|b| b.0).unwrap_or_default();
        self.store.update(id, |t| {
            t.status = Status::Running;
            t.branch = branch;
        });
        let end = self.steps(id, &dir, cancel).await;
        // O diff fica guardado: outras tarefas vão mudar a mesma pasta depois.
        if let Some(base) = self.store.task(id).and_then(|t| t.flow.base_tree) {
            if let Ok(tree) = snapshot::take(&dir).await {
                self.store.save_diff(id, &snapshot::diff(&dir, &base, &tree).await.unwrap_or_default());
            }
        }
        end
    }

    async fn steps(&self, id: &str, dir: &std::path::Path, cancel: &CancellationToken) -> Result<End> {
        let first_step = self.store.task(id).context("a tarefa sumiu")?.steps.len();
        loop {
            if cancel.is_cancelled() {
                return Ok(End(Status::Cancelled, String::new()));
            }
            // Relido a cada passo para respeitar ajustes feitos durante a execução.
            let (agents, settings) = self.store.read(|db| (db.agents.clone(), db.settings.clone()));
            let mut task = self.store.task(id).context("a tarefa sumiu")?;
            if task.flow.base_tree.is_none() {
                let base = if task.flow.audit { snapshot::head(dir).await? } else { snapshot::take(dir).await? };
                task.flow.base_tree = Some(base.clone());
                self.store.update(id, |t| t.flow.base_tree = Some(base));
            }
            let mut flow = task.flow.clone();
            let done = summaries(&task, first_step);

            let (pending, prompt_diff, tree) = match flow.queue.front().cloned() {
                Some(p) => (p, None, None),
                None => {
                    let tree = snapshot::take(dir).await?;
                    let base = flow.base_tree.clone().unwrap_or_default();
                    let seen = flow.reviewed_tree.clone().unwrap_or(base);
                    let Some(reviewer) = flow.reviewer.clone() else { return Ok(End(Status::Done, String::new())) };
                    // Quem começa pela revisão responde ao pedido mesmo sem nada mudado.
                    let audit = flow.audit && flow.reviewed_tree.is_none();
                    if tree == seen && !audit {
                        if flow.open_findings && call_manager(&mut flow, &task, None) {
                            self.store.update(id, |t| t.flow = flow);
                            continue;
                        }
                        return Ok(if flow.open_findings {
                            End(Status::Attention, "o revisor pediu correção, mas nenhum arquivo mudou depois disso; veja quem tem razão".into())
                        } else if flow.reviewed_tree.is_none() {
                            End(Status::Done, "nenhum arquivo mudou, revisão dispensada".into())
                        } else {
                            End(Status::Done, String::new())
                        });
                    }
                    let diff = snapshot::diff(dir, &seen, &tree).await?;
                    (Pending { agent: reviewer, from: "fluxo".into(), message: String::new() }, Some(diff), Some(tree))
                }
            };
            if flow.steps_used >= settings.max_steps {
                return Ok(End(Status::Attention, format!("parou no limite de {} execuções por rodada", settings.max_steps)));
            }
            let agent = agents
                .iter()
                .find(|a| a.id == pending.agent)
                .with_context(|| format!("o agente @{} não existe mais", pending.agent))?;
            let session = task.sessions.get(&agent.id).map(String::as_str);
            let ctx = PromptCtx { agent, agents: &agents, flow: &flow, resumed: session.is_some(), done: &done };
            let prompt = match &prompt_diff {
                Some(d) => flow::review_prompt(&ctx, d, flow.open_findings),
                None if agent.role == Role::Manage && flow.arbitrated => flow::arbitrate_prompt(&ctx, &pending.message),
                None if agent.role == Role::Manage => flow::manage_prompt(&ctx),
                None if agent.role == Role::Plan => flow::plan_prompt(&ctx, &pending),
                None => flow::execute_prompt(&ctx, &pending),
            };

            // Quem já trabalhou nesta rodada, na mesma sessão, já recebeu as imagens.
            let seen = session.is_some() && task.steps[first_step..].iter().any(|s| s.agent == agent.id);
            let images: Vec<_> = task
                .attachments
                .iter()
                .filter(|a| !seen && flow.request.contains(&format!("<@{}>", a.token)))
                .map(|a| (a.token.clone(), self.store.attachments_dir(id).join(&a.file)))
                .collect();
            let prompt = prompt + &flow::images_note(agent.provider, &images);
            let images: Vec<PathBuf> = images.into_iter().map(|(_, p)| p).collect();

            let started = now();
            let n = self
                .store
                .update(id, |t| {
                    t.flow.steps_used += 1;
                    t.steps.push(Step {
                        agent: agent.id.clone(),
                        from: pending.from.clone(),
                        role: agent.role,
                        status: Status::Running,
                        started,
                        ended: None,
                        tokens: Tokens::default(),
                        output: String::new(),
                    });
                    t.steps.len() - 1
                })
                .context("a tarefa sumiu")?;
            flow.steps_used += 1;
            let ask = if pending.message.is_empty() { &flow.request } else { &pending.message };
            let ask: String = ask.lines().next().unwrap_or("").chars().take(160).collect();
            self.store.term(id, &agent.id, &format!("\x1b[1m{} → @{}\x1b[0m \x1b[2m{} · {ask}\x1b[0m\n", pending.from, agent.id, agent.model));

            let limits = Limits {
                total: Duration::from_secs(settings.step_timeout_secs),
                idle: Duration::from_secs(settings.idle_timeout_secs),
            };
            let out = runner::run(&self.bins, agent, session, dir, prompt, &images, limits, cancel, |s| {
                self.store.term(id, &agent.id, s)
            })
            .await;

            let ended = now();
            let mut tokens = out.tokens.clone();
            if agent.provider == Provider::Codex {
                if let Some((_, before)) = task.totals.get(&agent.id).filter(|(s, _)| Some(s) == out.session.as_ref()) {
                    tokens = tokens.since(before);
                }
            }
            let (status, text) = match &out.result {
                Ok(()) => (Status::Done, out.text.clone()),
                Err(Failure::Cancelled) => (Status::Cancelled, String::new()),
                Err(Failure::Error(e)) => (Status::Failed, e.clone()),
            };
            let word = match status {
                Status::Done => "terminou",
                Status::Cancelled => "parado",
                _ => "falhou",
            };
            self.store.term(id, &agent.id, &format!("\x1b[2m── {word} em {:.1} s\x1b[0m\n\n", (ended - started) as f64 / 1000.0));

            let mut end = None;
            match &out.result {
                // A fila fica como estava, então repetir recomeça deste passo.
                Err(Failure::Cancelled) => end = Some(End(Status::Cancelled, String::new())),
                Err(Failure::Error(e)) => {
                    let e: String = e.lines().next().unwrap_or("").chars().take(300).collect();
                    end = Some(End(Status::Failed, format!("@{}: {e}", agent.id)));
                }
                Ok(()) if prompt_diff.is_some() => {
                    let audit = flow.audit && flow.reviewed_tree.is_none();
                    flow.reviewed_tree = tree;
                    let named = flow::mentions(&flow.request, &agents).into_iter().find(|a| audit && a.role == Role::Execute);
                    let last = task.steps.iter().rev().find(|s| s.role == Role::Execute).map(|s| s.agent.as_str());
                    let last = named.map(|a| a.id.as_str()).or(last);
                    match flow::verdict(&text, &agents, last) {
                        Verdict::Approved => flow.open_findings = false,
                        Verdict::Fix(_) if flow.review_only => end = Some(End(Status::Done, "o revisor encontrou pontos a corrigir; responda para mandar corrigir".into())),
                        Verdict::Fix(items) => {
                            flow.open_findings = true;
                            if flow.fix_rounds < settings.max_fix_rounds {
                                flow.fix_rounds += 1;
                                flow.queue =
                                    items.into_iter().map(|(to, message)| Pending { agent: to, from: agent.id.clone(), message }).collect();
                            } else if !call_manager(&mut flow, &task, Some(&text)) {
                                end = Some(End(
                                    Status::Attention,
                                    format!("ainda há pontos abertos depois de {} correção(ões); responda para continuar", flow.fix_rounds),
                                ));
                            }
                        }
                        Verdict::Unclear if flow.review_only || audit => {}
                        Verdict::Unclear if call_manager(&mut flow, &task, Some(&text)) => {}
                        Verdict::Unclear => {
                            end = Some(End(Status::Attention, format!("@{} não disse se aprova; leia a resposta e decida", agent.id)))
                        }
                    }
                }
                Ok(()) => {
                    flow.queue.pop_front();
                    match agent.role {
                        Role::Manage if flow.arbitrated => match flow::ruling(&text, &agents) {
                            Ruling::Close(why) => end = Some(End(Status::Done, format!("@{} encerrou: {why}", agent.id))),
                            Ruling::Ask(q) => end = Some(End(Status::Attention, format!("@{} pergunta: {q}", agent.id))),
                            Ruling::Fix(items) => {
                                // A palavra final é dele: corrige e termina, sem nova revisão.
                                flow.reviewer = None;
                                flow.open_findings = false;
                                flow.queue =
                                    items.into_iter().map(|(to, message)| Pending { agent: to, from: agent.id.clone(), message }).collect();
                            }
                        },
                        Role::Manage => flow::after_manage(&mut flow, &agent.id, &text, &agents),
                        Role::Plan => flow::after_plan(&mut flow, &agent.id, &text, &agents),
                        _ => flow::after_execute(&mut flow, &agent.id, &text, &agents),
                    }
                }
            }
            self.store.write(|db| crate::usage::record(&mut db.spent, ended, agent.provider, &agent.model, &tokens));
            self.store.update(id, |t| {
                let s = &mut t.steps[n];
                s.status = status;
                s.ended = Some(ended);
                s.tokens = tokens;
                s.output = text;
                if let Some(s) = out.session {
                    if agent.provider == Provider::Codex && out.tokens != Tokens::default() {
                        t.totals.insert(agent.id.clone(), (s.clone(), out.tokens));
                    }
                    t.sessions.insert(agent.id.clone(), s);
                }
                t.flow = flow;
            });
            if let Some(e) = end {
                return Ok(e);
            }
        }
    }
}

/// Num impasse, passa a decisão ao gestor da rodada, se houver um e ele ainda
/// não tiver desempatado. `review` é a revisão que acabou de sair; sem ela, vale a última.
fn call_manager(flow: &mut Flow, task: &Task, review: Option<&str>) -> bool {
    let Some(manager) = flow.manager.clone().filter(|_| !flow.arbitrated && !flow.review_only) else { return false };
    let last = |r: Role| task.steps.iter().rev().find(|s| s.role == r).map_or("", |s| s.output.trim());
    let message = format!(
        "Última revisão:\n{}\n\nÚltima resposta do executor:\n{}",
        flow::clip(review.unwrap_or(last(Role::Review)).trim(), 4000),
        flow::clip(last(Role::Execute), 4000),
    );
    flow.arbitrated = true;
    flow.queue = [Pending { agent: manager, from: "fluxo".into(), message }].into();
    true
}

/// O que os executores já entregaram nesta rodada, para quem vem depois.
fn summaries(task: &Task, first: usize) -> String {
    task.steps[first..]
        .iter()
        .filter(|s| s.role == Role::Execute && s.status == Status::Done)
        .map(|s| format!("@{}: {}", s.agent, flow::clip(s.output.trim(), 1500)))
        .collect::<Vec<_>>()
        .join("\n")
}
