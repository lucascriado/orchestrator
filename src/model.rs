//! Tipos persistidos e trocados com a interface.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Distribui a tarefa e desempata impasses.
    Manage,
    Plan,
    Execute,
    Review,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Opencode,
    /// Codex CLI, com a conta do ChatGPT.
    Codex,
}

/// O que um agente executor pode fazer sem perguntar. Gestor, planejador e revisor
/// são sempre somente leitura, independentemente deste campo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    /// Edita arquivos e roda comandos comuns de desenvolvimento.
    #[default]
    Dev,
    /// Sem nenhuma restrição.
    Total,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Agent {
    /// O nome usado na menção, sem o `@`.
    pub id: String,
    pub role: Role,
    pub provider: Provider,
    pub model: String,
    /// `--effort` no Claude Code e no Codex, `--variant` no OpenCode. Vazio = padrão da CLI.
    #[serde(default)]
    pub effort: String,
    #[serde(default)]
    pub permission: Permission,
    #[serde(default)]
    pub instructions: String,
    /// Palavras que roteiam para este executor uma tarefa sem menção.
    #[serde(default)]
    pub keywords: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Quantas vezes o revisor pode devolver o trabalho para correção.
    pub max_fix_rounds: u32,
    /// Teto absoluto de execuções de agentes por rodada de uma tarefa.
    pub max_steps: u32,
    pub step_timeout_secs: u64,
    /// Encerra um agente que ficou esse tempo sem emitir nada.
    pub idle_timeout_secs: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self { max_fix_rounds: 1, max_steps: 10, step_timeout_secs: 1200, idle_timeout_secs: 300 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Só execução.
    Rapido,
    /// Execução e revisão.
    Padrao,
    /// Plano, execução e revisão.
    Completo,
    /// O gestor escolhe quem participa.
    Gestor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Running,
    Done,
    /// O fluxo parou de propósito e espera uma decisão da pessoa.
    Attention,
    Failed,
    Cancelled,
}

impl Status {
    pub fn active(self) -> bool {
        matches!(self, Status::Queued | Status::Running)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache: u64,
}

impl Tokens {
    /// O que foi gasto desde `before`.
    pub fn since(&self, before: &Tokens) -> Tokens {
        Tokens {
            input: self.input.saturating_sub(before.input),
            output: self.output.saturating_sub(before.output),
            cache: self.cache.saturating_sub(before.cache),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    pub agent: String,
    /// Quem chamou: `você` ou o id de outro agente.
    pub from: String,
    pub role: Role,
    pub status: Status,
    pub started: u64,
    pub ended: Option<u64>,
    #[serde(default)]
    pub tokens: Tokens,
    /// Mensagem final do agente (ou o erro).
    #[serde(default)]
    pub output: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub agent: String,
    pub from: String,
    pub message: String,
}

/// Estado do fluxo de uma rodada (da mensagem da pessoa até parar).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Flow {
    /// O pedido desta rodada.
    pub request: String,
    pub queue: VecDeque<Pending>,
    pub reviewer: Option<String>,
    /// A pessoa chamou só o revisor: relatar, sem mandar corrigir.
    pub review_only: bool,
    /// A rodada começa pelo revisor, que responde ao pedido lendo o código: pode não
    /// haver nenhuma mudança para olhar.
    #[serde(default)]
    pub audit: bool,
    /// Orientação de quem chamou o revisor.
    #[serde(default)]
    pub review_note: Option<String>,
    /// Pontos que a última revisão deixou abertos, para quem continuar a tarefa.
    #[serde(default)]
    pub findings: Option<String>,
    pub fix_rounds: u32,
    pub steps_used: u32,
    /// Delegações entre executores já feitas (cada par só uma vez).
    pub edges: Vec<(String, String)>,
    /// Árvore git antes da rodada; o diff da tarefa parte daqui.
    pub base_tree: Option<String>,
    pub reviewed_tree: Option<String>,
    pub open_findings: bool,
    pub plan: Option<String>,
    /// Gestor desta rodada, chamado também para desempatar.
    #[serde(default)]
    pub manager: Option<String>,
    /// O desempate já foi usado; só existe um por rodada.
    #[serde(default)]
    pub arbitrated: bool,
}

/// Uma imagem da tarefa, citada no texto como `<@token>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub token: String,
    pub file: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub text: String,
    pub project_id: String,
    pub mode: Mode,
    /// Branch em que os agentes trabalharam por último.
    #[serde(default)]
    pub branch: String,
    pub status: Status,
    /// Por que parou, quando não foi um término normal.
    #[serde(default)]
    pub reason: String,
    pub created: u64,
    pub updated: u64,
    pub steps: Vec<Step>,
    /// Sessão da CLI por agente, para retomar sem reler o projeto.
    #[serde(default)]
    pub sessions: BTreeMap<String, String>,
    /// O Codex informa os tokens somados desde o começo da sessão. Guarda, por agente,
    /// a sessão e o último total, para cada execução contar só o que gastou.
    #[serde(default)]
    pub totals: BTreeMap<String, (String, Tokens)>,
    pub flow: Flow,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn manager(provider: Provider, model: &str, effort: &str) -> Agent {
    Agent {
        id: "gestor".into(),
        role: Role::Manage,
        provider,
        model: model.into(),
        effort: effort.into(),
        permission: Permission::Dev,
        instructions: String::new(),
        keywords: vec![],
    }
}

pub fn default_agents() -> Vec<Agent> {
    let words = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
    let deepseek = "opencode-go/deepseek-v4.1-flash";
    vec![
        manager(Provider::Opencode, deepseek, ""),
        Agent {
            id: "planejador".into(),
            role: Role::Plan,
            provider: Provider::Opencode,
            model: deepseek.into(),
            effort: String::new(),
            permission: Permission::Dev,
            instructions: String::new(),
            keywords: vec![],
        },
        Agent {
            id: "backend".into(),
            role: Role::Execute,
            provider: Provider::Claude,
            model: "claude-opus-5-6".into(),
            effort: "medium".into(),
            permission: Permission::Dev,
            instructions: "Você cuida de servidor, API, banco de dados, CLI e infraestrutura.".into(),
            keywords: words("api backend servidor rota endpoint banco sql migration query auth cli rust worker"),
        },
        Agent {
            id: "frontend".into(),
            role: Role::Execute,
            provider: Provider::Claude,
            model: "claude-opus-5-6".into(),
            effort: "medium".into(),
            permission: Permission::Dev,
            instructions: "Você cuida de interface: telas, componentes, estilos e acessibilidade.".into(),
            keywords: words("frontend tela página pagina botão botao css layout componente modal formulário formulario interface ui react vue html menu cor"),
        },
        Agent {
            id: "revisor".into(),
            role: Role::Review,
            provider: Provider::Opencode,
            model: deepseek.into(),
            effort: String::new(),
            permission: Permission::Dev,
            instructions: String::new(),
            keywords: vec![],
        },
    ]
}
