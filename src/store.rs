//! Estado em um arquivo JSON e um log de terminal por agente de cada tarefa.
use crate::model::*;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use tokio::sync::broadcast;

#[derive(Clone, Serialize, Deserialize)]
pub struct Db {
    pub agents: Vec<Agent>,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub next_id: u64,
}

pub struct Store {
    dir: PathBuf,
    db: Mutex<Db>,
    logs: Mutex<()>,
    pub events: broadcast::Sender<String>,
}

impl Store {
    pub fn open(dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(dir.join("logs")).with_context(|| format!("criando {}", dir.display()))?;
        let file = dir.join("state.json");
        let mut db = match std::fs::read(&file) {
            Ok(b) => serde_json::from_slice(&b).with_context(|| format!("{} está corrompido", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Db { agents: default_agents(), settings: Settings::default(), projects: vec![], tasks: vec![], next_id: 1 }
            }
            Err(e) => return Err(e).context(format!("lendo {}", file.display())),
        };
        // O que estava rodando morreu junto com o processo anterior. Não reinicia
        // sozinho: a pessoa decide se quer gastar de novo.
        for t in db.tasks.iter_mut().filter(|t| t.status.active()) {
            t.status = Status::Failed;
            t.reason = "interrompida quando o orchestrator fechou".into();
            for s in t.steps.iter_mut().filter(|s| s.status.active()) {
                s.status = Status::Failed;
                s.ended = Some(now());
            }
        }
        Ok(Self { dir, db: Mutex::new(db), logs: Mutex::new(()), events: broadcast::channel(4096).0 })
    }

    pub fn read<T>(&self, f: impl FnOnce(&Db) -> T) -> T {
        f(&self.db.lock().unwrap())
    }

    pub fn write<T>(&self, f: impl FnOnce(&mut Db) -> T) -> T {
        let mut db = self.db.lock().unwrap();
        let out = f(&mut db);
        if let Err(e) = self.save(&db) {
            eprintln!("não consegui salvar o estado: {e:#}");
        }
        out
    }

    fn save(&self, db: &Db) -> Result<()> {
        let tmp = self.dir.join("state.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(db)?)?;
        std::fs::rename(&tmp, self.dir.join("state.json"))?;
        Ok(())
    }

    pub fn new_id(&self, prefix: &str) -> String {
        self.write(|db| {
            db.next_id += 1;
            format!("{prefix}{}", db.next_id)
        })
    }

    pub fn task(&self, id: &str) -> Option<Task> {
        self.read(|db| db.tasks.iter().find(|t| t.id == id).cloned())
    }

    /// Altera a tarefa, salva e avisa a interface.
    pub fn update<T>(&self, id: &str, f: impl FnOnce(&mut Task) -> T) -> Option<T> {
        let (out, task) = self.write(|db| {
            let t = db.tasks.iter_mut().find(|t| t.id == id)?;
            let out = f(t);
            t.updated = now();
            Some((out, t.clone()))
        })?;
        self.send(json!({"type": "task", "task": task}));
        Some(out)
    }

    pub fn send(&self, v: serde_json::Value) {
        let _ = self.events.send(v.to_string());
    }

    fn task_dir(&self, task: &str) -> PathBuf {
        self.dir.join("logs").join(task)
    }

    /// Acrescenta ao terminal do agente. O evento leva o tamanho do log depois
    /// da escrita, para a interface não repetir o que já carregou.
    pub fn term(&self, task: &str, agent: &str, data: &str) {
        let _g = self.logs.lock().unwrap();
        let dir = self.task_dir(task);
        let res = std::fs::create_dir_all(&dir).and_then(|_| {
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(format!("{agent}.log")))?;
            f.write_all(data.as_bytes())?;
            f.metadata().map(|m| m.len())
        });
        match res {
            Ok(end) => self.send(json!({"type": "term", "task": task, "agent": agent, "data": data, "end": end})),
            Err(e) => eprintln!("não consegui gravar o log: {e}"),
        }
    }

    pub fn log(&self, task: &str, agent: &str) -> Vec<u8> {
        let _g = self.logs.lock().unwrap();
        std::fs::read(self.task_dir(task).join(format!("{agent}.log"))).unwrap_or_default()
    }

    pub fn save_diff(&self, task: &str, diff: &str) {
        let dir = self.task_dir(task);
        let _ = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join("diff.patch"), diff));
    }

    pub fn diff(&self, task: &str) -> String {
        std::fs::read(self.task_dir(task).join("diff.patch")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
    }

    pub fn delete_task(&self, id: &str) {
        self.write(|db| db.tasks.retain(|t| t.id != id));
        let _ = std::fs::remove_dir_all(self.task_dir(id));
        self.send(json!({"type": "deleted", "id": id}));
    }
}
