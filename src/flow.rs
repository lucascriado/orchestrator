//! Regras do fluxo: roteamento por menção, leitura do que o agente respondeu e
//! os prompts. É tudo determinístico; nenhum modelo decide quem roda.
use crate::model::*;
use std::collections::VecDeque;

pub const YOU: &str = "você";

fn is_handle_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_'
}

pub fn valid_handle(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.chars().all(is_handle_char)
}

/// Agentes mencionados em qualquer lugar do texto, em ordem, sem repetição.
/// `lucas@backend.com` não é menção: o `@` precisa começar uma palavra.
pub fn mentions<'a>(text: &str, agents: &'a [Agent]) -> Vec<&'a Agent> {
    let mut found: Vec<&Agent> = vec![];
    let mut prev = ' ';
    for (i, c) in text.char_indices() {
        if c == '@' && !is_handle_char(prev) {
            let rest = &text[i + 1..];
            let end = rest.find(|c| !is_handle_char(c)).unwrap_or(rest.len());
            if let Some(a) = agents.iter().find(|a| a.id.eq_ignore_ascii_case(&rest[..end])) {
                if !found.iter().any(|f| f.id == a.id) {
                    found.push(a);
                }
            }
        }
        prev = c;
    }
    found
}

/// Delegações na resposta de um agente: só valem linhas que *começam* com
/// `@agente`. A mensagem vai até a próxima delegação. Citar um agente no meio
/// de uma frase não dispara nada.
pub fn delegations(text: &str, agents: &[Agent]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    let mut in_code = false;
    for line in text.lines() {
        let fence = line.trim_start().starts_with("```");
        if fence {
            in_code = !in_code;
        }
        let head = line.trim_start_matches(|c: char| c.is_whitespace() || "*-_>".contains(c));
        let target = (!in_code && head.starts_with('@')).then(|| {
            let rest = &head[1..];
            let end = rest.find(|c| !is_handle_char(c)).unwrap_or(rest.len());
            let agent = agents.iter().find(|a| a.id.eq_ignore_ascii_case(&rest[..end]))?;
            let msg = rest[end..].trim_start_matches(|c: char| c.is_whitespace() || "*_:,-–—".contains(c));
            Some((agent.id.clone(), msg.to_string()))
        });
        match target.flatten() {
            Some((id, msg)) => match out.iter_mut().find(|(i, _)| *i == id) {
                // Mesmo agente citado duas vezes vira uma única chamada. Ele vai para o
                // fim da lista para que as linhas seguintes continuem sendo dele.
                Some(pos) => {
                    let mut merged = std::mem::take(&mut pos.1);
                    merged.push('\n');
                    merged.push_str(&msg);
                    out.retain(|(i, _)| *i != id);
                    out.push((id, merged));
                }
                None => out.push((id, msg)),
            },
            None => {
                if let Some(last) = out.last_mut() {
                    last.1.push('\n');
                    last.1.push_str(line);
                }
            }
        }
    }
    for (_, m) in &mut out {
        *m = m.trim().to_string();
    }
    out
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Approved,
    Fix(Vec<(String, String)>),
    /// O revisor não respondeu no formato combinado.
    Unclear,
}

pub fn verdict(text: &str, agents: &[Agent], last_executor: Option<&str>) -> Verdict {
    let mut word = None;
    for line in text.lines() {
        let l = line.trim_matches(|c: char| !c.is_alphanumeric()).to_uppercase();
        if l.starts_with("APROVADO") {
            word = Some(true);
            break;
        }
        if l.starts_with("CORRIGIR") {
            word = Some(false);
            break;
        }
    }
    let targets: Vec<_> = delegations(text, agents)
        .into_iter()
        .filter(|(id, _)| agents.iter().any(|a| a.id == *id && a.role == Role::Execute))
        .collect();
    match word {
        Some(true) => Verdict::Approved,
        _ if !targets.is_empty() => Verdict::Fix(targets),
        Some(false) => match last_executor {
            Some(id) => Verdict::Fix(vec![(id.to_string(), text.trim().to_string())]),
            None => Verdict::Unclear,
        },
        None => Verdict::Unclear,
    }
}

/// Executor para uma tarefa sem menção: o que tiver mais palavras-chave no
/// texto; empate ou nenhuma fica com o primeiro da lista.
pub fn pick_executor<'a>(text: &str, agents: &'a [Agent]) -> Option<&'a Agent> {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).collect();
    let score = |a: &Agent| {
        a.keywords
            .iter()
            .filter(|k| {
                let k = k.to_lowercase();
                words.iter().any(|w| *w == k || w.strip_suffix('s') == Some(&k))
            })
            .count()
    };
    let mut best: Option<(&Agent, usize)> = None;
    for a in agents.iter().filter(|a| a.role == Role::Execute) {
        let s = score(a);
        if best.is_none_or(|(_, b)| s > b) {
            best = Some((a, s));
        }
    }
    best.map(|(a, _)| a)
}

/// Monta a rodada a partir do que a pessoa escreveu.
/// `resume` é o último executor da tarefa, usado numa continuação sem menção.
pub fn start(text: &str, mode: Mode, agents: &[Agent], resume: Option<&str>) -> Result<Flow, String> {
    let named = mentions(text, agents);
    let by = |r: Role| named.iter().filter(move |a| a.role == r).map(|a| a.id.clone());
    let first = |r: Role| agents.iter().find(|a| a.role == r).map(|a| a.id.clone());

    let mut executors: Vec<String> = by(Role::Execute).collect();
    let planner = by(Role::Plan).next();
    let named_manager = by(Role::Manage).next();
    let reviewer = by(Role::Review).next();
    let mut flow = Flow { request: text.to_string(), ..Default::default() };

    if executors.is_empty() && planner.is_none() && named_manager.is_none() && reviewer.is_some() {
        flow.reviewer = reviewer;
        flow.review_only = true;
        flow.audit = true;
        return Ok(flow);
    }
    if executors.is_empty() {
        let id = resume
            .filter(|r| agents.iter().any(|a| a.id == *r && a.role == Role::Execute))
            .map(str::to_string)
            .or_else(|| pick_executor(text, agents).map(|a| a.id.clone()))
            .ok_or("nenhum agente executor configurado")?;
        executors.push(id);
    }
    // Numa continuação não se replaneja, a menos que a pessoa peça.
    let planner = planner.or_else(|| (mode == Mode::Completo && resume.is_none()).then(|| first(Role::Plan)).flatten());
    let manager = named_manager.clone().or_else(|| (mode == Mode::Gestor).then(|| first(Role::Manage)).flatten());
    if mode == Mode::Gestor && manager.is_none() {
        return Err("nenhum agente gestor configurado".into());
    }
    // O gestor abre uma tarefa nova; numa continuação, só se for chamado. Se a pessoa
    // já escolheu os executores, não há o que distribuir e ele fica só para o desempate.
    let opens = named_manager.is_some() || (resume.is_none() && !by(Role::Execute).any(|_| true));
    let opening = manager.clone().filter(|_| opens);
    flow.manager = manager;
    let ids = opening.into_iter().chain(planner).chain(executors);
    flow.queue = ids
        .map(|agent| Pending { agent, from: YOU.into(), message: String::new() })
        .collect();
    flow.reviewer = reviewer.or_else(|| (mode != Mode::Rapido).then(|| first(Role::Review)).flatten());
    Ok(flow)
}

/// O gestor distribuiu: quem ele citou substitui a fila. Sem citar ninguém, vale
/// a fila que já existia.
pub fn after_manage(flow: &mut Flow, manager: &str, text: &str, agents: &[Agent]) {
    let role = |id: &str| agents.iter().find(|a| a.id == id).map(|a| a.role);
    let all = delegations(text, agents);
    let mut queue: Vec<Pending> = all
        .iter()
        .filter(|(id, _)| matches!(role(id), Some(Role::Plan | Role::Execute)))
        .map(|(agent, message)| Pending { agent: agent.clone(), from: manager.into(), message: message.clone() })
        .collect();
    let (reviewer, note) = all.iter().find(|(id, _)| role(id) == Some(Role::Review)).cloned().unzip();
    flow.review_note = note.filter(|n| !n.is_empty()).map(|n| format!("Orientação de @{manager}: {n}"));
    let named = mentions(&flow.request, agents);
    if queue.is_empty() && reviewer.is_some() {
        // Só revisão: o ponto de partida passa a ser o último commit. Se a pessoa
        // também citou um executor, ele corrige o que o revisor achar.
        flow.queue.clear();
        flow.audit = true;
        flow.review_only = !named.iter().any(|a| a.role == Role::Execute);
        flow.base_tree = None;
    } else if !queue.is_empty() {
        // O plano vem antes, em qualquer ordem que ele tenha escrito.
        queue.sort_by_key(|p| role(&p.agent) != Some(Role::Plan));
        // Planejador sozinho: mantém um executor de reserva para o plano que não delegar.
        if queue.iter().all(|p| role(&p.agent) == Some(Role::Plan)) {
            queue.extend(flow.queue.drain(..).filter(|p| role(&p.agent) == Some(Role::Execute)));
        }
        flow.queue = queue.into();
    }
    let asked = named.iter().any(|a| a.role == Role::Review);
    let skip = text.lines().any(|l| keyword(l).starts_with("SEM REVIS"));
    if reviewer.is_some() {
        flow.reviewer = reviewer;
    } else if skip && !asked {
        flow.reviewer = None;
    }
}

fn keyword(line: &str) -> String {
    line.trim_matches(|c: char| !c.is_alphanumeric()).to_uppercase()
}

#[derive(Debug, PartialEq)]
pub enum Ruling {
    /// O trabalho está bom como está.
    Close(String),
    /// Uma última correção.
    Fix(Vec<(String, String)>),
    /// Precisa da pessoa.
    Ask(String),
}

pub fn ruling(text: &str, agents: &[Agent]) -> Ruling {
    let mut rest = text.lines();
    while let Some(l) = rest.next() {
        let k = keyword(l);
        let close = k.starts_with("ENCERRAR");
        if close || k.starts_with("PERGUNTAR") {
            let first = l.split_once(':').map_or("", |(_, r)| r).to_string();
            let msg = std::iter::once(first.as_str()).chain(rest).collect::<Vec<_>>().join("\n").trim().to_string();
            return if close { Ruling::Close(msg) } else { Ruling::Ask(msg) };
        }
    }
    let fixes: Vec<_> = delegations(text, agents)
        .into_iter()
        .filter(|(id, _)| agents.iter().any(|a| a.id == *id && a.role == Role::Execute))
        .collect();
    if fixes.is_empty() {
        Ruling::Ask(text.trim().to_string())
    } else {
        Ruling::Fix(fixes)
    }
}

/// O plano saiu: se ele delega, quem ele citou substitui a fila.
pub fn after_plan(flow: &mut Flow, planner: &str, text: &str, agents: &[Agent]) {
    let targets: VecDeque<Pending> = delegations(text, agents)
        .into_iter()
        .filter(|(id, _)| agents.iter().any(|a| a.id == *id && a.role == Role::Execute))
        .map(|(agent, message)| Pending { agent, from: planner.into(), message })
        .collect();
    if !targets.is_empty() {
        flow.queue = targets;
    } else {
        // Sem delegação, o plano inteiro acompanha a fila que já existia.
        flow.plan = Some(text.trim().to_string());
    }
}

/// Um executor terminou: enfileira quem ele chamou, uma vez por par.
pub fn after_execute(flow: &mut Flow, from: &str, text: &str, agents: &[Agent]) {
    let mut new = vec![];
    for (to, message) in delegations(text, agents) {
        let Some(target) = agents.iter().find(|a| a.id == to) else { continue };
        if to == from {
            continue;
        }
        match target.role {
            Role::Review => {
                flow.reviewer.get_or_insert(to);
            }
            Role::Plan | Role::Manage => {}
            Role::Execute => {
                if let Some(p) = flow.queue.iter_mut().find(|p| p.agent == to) {
                    p.message = format!("{}\n\nDe @{from}: {message}", p.message).trim().to_string();
                    continue;
                }
                let edge = (from.to_string(), to.clone());
                if flow.edges.contains(&edge) {
                    continue;
                }
                flow.edges.push(edge);
                new.push(Pending { agent: to, from: from.into(), message });
            }
        }
    }
    for p in new.into_iter().rev() {
        flow.queue.push_front(p);
    }
}

pub fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[… cortado]", &s[..end])
}

fn handles(agents: &[Agent], role: Role, except: &str) -> String {
    let v: Vec<_> = agents
        .iter()
        .filter(|a| a.role == role && a.id != except)
        .map(|a| format!("@{} ({})", a.id, if a.instructions.is_empty() { "sem descrição" } else { a.instructions.trim() }))
        .collect();
    v.join("; ")
}

/// Diz ao agente onde estão as imagens que o texto cita.
pub fn images_note(provider: Provider, images: &[(String, std::path::PathBuf)]) -> String {
    if images.is_empty() {
        return String::new();
    }
    let list: Vec<_> = images.iter().map(|(t, p)| format!("- <@{t}>: {}", p.display())).collect();
    let how = match provider {
        Provider::Claude => "Abra com a ferramenta Read antes de começar",
        Provider::Opencode | Provider::Codex => "Já vão anexadas nesta mensagem, nesta ordem",
    };
    format!(
        "\n\nImagens citadas no texto. {how}:\n{}\n\
         Se você não consegue ver imagens, siga pelo texto e não trate isso como problema da tarefa; \
         ao delegar, repasse os <@anexo> citados, porque os outros agentes podem conseguir.\n",
        list.join("\n")
    )
}

pub struct PromptCtx<'a> {
    pub agent: &'a Agent,
    pub agents: &'a [Agent],
    pub flow: &'a Flow,
    /// A sessão da CLI já existe: o agente já conhece a tarefa e o projeto.
    pub resumed: bool,
    /// Resumo do que outros executores já fizeram nesta rodada.
    pub done: &'a str,
}

fn head(c: &PromptCtx) -> String {
    let extra = c.agent.instructions.trim();
    format!("Você é @{}.{}{}\n", c.agent.id, if extra.is_empty() { "" } else { " " }, extra)
}

pub fn manage_prompt(c: &PromptCtx) -> String {
    let list = |r| handles(c.agents, r, "");
    format!(
        "{}Você é o gestor: decide quem trabalha na tarefa abaixo, com o menor número de agentes possível. \
         Não resolva a tarefa. Só abra arquivos se não der para decidir pelo texto.\n\n\
         <tarefa>\n{}\n</tarefa>\n\n\
         Executores: {}\nPlanejadores: {}\nRevisores: {}\n\n\
         Responda só com uma linha por agente, na ordem de trabalho:\n@agente: o que fazer\n\n\
         - Tarefa clara: um executor. Dois só se houver trabalho separado para cada um.\n\
         - Chame um planejador apenas se a tarefa for grande ou ambígua.\n\
         - A revisão acontece sozinha depois da execução. Para mudança trivial, sem lógica (texto, cor, \
         espaçamento), acrescente a linha SEM REVISÃO.\n\
         - Se pediram para verificar, validar ou revisar algo que já existe, chame apenas o revisor: ele lê o \
         código e responde. O que ele achar errado vai para o executor citado na tarefa, se houver.\n\
         - Agentes citados na tarefa têm preferência.",
        head(c),
        c.flow.request,
        list(Role::Execute),
        list(Role::Plan),
        list(Role::Review),
    )
}

pub fn arbitrate_prompt(c: &PromptCtx, situation: &str) -> String {
    format!(
        "{}A tarefa abaixo travou entre a execução e a revisão. Você decide como termina. Confira no código \
         quem tem razão, lendo só o necessário.\n\n\
         <tarefa>\n{}\n</tarefa>\n\n{}\n\n\
         Só importam bug real, falha de segurança, perda de dados ou requisito não atendido. Responda com uma destas opções:\n\
         - ENCERRAR: motivo em uma linha (o trabalho está bom como está)\n\
         - @agente: a correção exata que falta (será a última). Agentes: {}\n\
         - PERGUNTAR: a pergunta (só se depender de uma escolha da pessoa)",
        head(c),
        c.flow.request,
        situation,
        handles(c.agents, Role::Execute, ""),
    )
}

pub fn plan_prompt(c: &PromptCtx, p: &Pending) -> String {
    let note = if p.message.is_empty() { String::new() } else { format!("Orientação de @{}: {}\n\n", p.from, p.message) };
    format!(
        "{}Planeje a tarefa abaixo. Não edite nada. Leia só os arquivos necessários para decidir.\n\n\
         <tarefa>\n{}\n</tarefa>\n\n{note}\
         Responda curto: no máximo 15 linhas, sem código. Termine delegando, uma linha por executor, \
         na ordem em que devem trabalhar:\n@agente: o que fazer, com os caminhos dos arquivos\n\n\
         Chame um único executor sempre que ele der conta. Executores: {}",
        head(c),
        c.flow.request,
        handles(c.agents, Role::Execute, "")
    )
}

pub fn execute_prompt(c: &PromptCtx, p: &Pending) -> String {
    let mut s = String::new();
    if !c.resumed {
        s += &head(c);
    }
    let from_reviewer = c.agents.iter().any(|a| a.id == p.from && a.role == Role::Review);
    if from_reviewer {
        s += &format!(
            "@{} revisou e pediu correção. Corrija só os pontos abaixo. Se um ponto estiver errado, \
             não mude o código por causa dele: explique em uma linha.\n\n{}\n",
            p.from, p.message
        );
        if !c.resumed {
            s += &format!("\nTarefa original:\n<tarefa>\n{}\n</tarefa>\n", c.flow.request);
        }
    } else {
        s += &format!("<tarefa>\n{}\n</tarefa>\n", c.flow.request);
        if let Some(plan) = &c.flow.plan {
            s += &format!("\n<plano>\n{}\n</plano>\n", clip(plan, 6000));
        }
        if let Some(f) = &c.flow.findings {
            s += &format!("\nO revisor deixou estes pontos na tarefa:\n<revisao>\n{}\n</revisao>\n", clip(f, 6000));
        }
        if !p.message.is_empty() {
            s += &format!("\nSua parte, passada por @{}:\n{}\n", p.from, p.message);
        } else if c.flow.queue.iter().any(|q| q.agent != c.agent.id) || !c.done.is_empty() {
            s += "\nFaça só a parte que cabe a você; os outros agentes citados cuidam do resto.\n";
        }
        if !c.done.is_empty() {
            s += &format!("\nJá feito nesta rodada:\n{}\n", c.done);
        }
    }
    if !c.resumed {
        s += "\nRegras:\n\
              - Vá direto ao ponto: a menor mudança que resolve, sem refatorar o que não foi pedido.\n\
              - Valide uma vez com o comando mais rápido que cobre a mudança. Não repita validação que já passou.\n\
              - Não faça commit nem push. Ninguém pode responder perguntas agora: decida e diga o que decidiu.\n\
              - Termine com um resumo de até 5 linhas.\n";
        if c.agent.permission == Permission::Dev {
            s += "- Edite pelas ferramentas de edição, não pelo shell. Rode um comando simples por vez: \
                  scripts compostos e comandos fora do comum são negados.\n";
        }
        let others = handles(c.agents, Role::Execute, &c.agent.id);
        if !others.is_empty() {
            s += &format!(
                "- Só se faltar algo que não é da sua área, termine com uma linha `@agente: o que fazer`. \
                 Disponíveis: {others}. A revisão é chamada automaticamente.\n"
            );
        }
    }
    s
}

pub fn review_prompt(c: &PromptCtx, diff: &str, second_pass: bool) -> String {
    let executors = c
        .agents
        .iter()
        .filter(|a| a.role == Role::Execute)
        .map(|a| format!("@{}", a.id))
        .collect::<Vec<_>>()
        .join(", ");
    let scope = if second_pass {
        "Os pontos da sua revisão anterior foram trabalhados. Abaixo está só o que mudou desde então. \
         Confira apenas se aqueles pontos foram resolvidos e se a correção não quebrou nada. \
         Não levante pontos novos sobre código que você já tinha visto."
    } else {
        "Revise o diff abaixo. Ele já contém todas as mudanças: abra outro arquivo só se precisar confirmar uma suspeita concreta."
    };
    let note = c.flow.review_note.as_ref().map(|n| format!("\n\n{n}")).unwrap_or_default();
    if c.flow.audit && !second_pass {
        let changes = if diff.trim().is_empty() {
            String::new()
        } else {
            format!(
                "\n\nO que ainda não foi commitado, caso o pedido seja sobre isso:\n<diff>\n{}\n</diff>",
                clip(diff, 80_000)
            )
        };
        return format!(
            "{}Atenda ao pedido de revisão abaixo lendo o código do projeto. Você não edita nada. Vá direto aos \
             arquivos do assunto e siga só o que for preciso para ter certeza.\n\n\
             <tarefa>\n{}\n</tarefa>{note}{changes}\n\n\
             Aponte problemas reais, confirmados no código. Estilo e preferências ficam de fora.\n\n\
             Formato da resposta, obrigatório:\n\
             - Primeira linha: APROVADO (está certo) ou CORRIGIR (há problema).\n\
             - Se APROVADO, até 5 linhas com o que você conferiu e a resposta ao que foi perguntado.\n\
             - Se CORRIGIR, uma linha por problema: `@agente: arquivo:linha, o problema e o que fazer`. Agentes: {executors}.",
            head(c),
            c.flow.request,
        );
    }
    format!(
        "{}{scope}{note}\n\n<tarefa>\n{}\n</tarefa>\n\n<feito>\n{}\n</feito>\n\n<diff>\n{}\n</diff>\n\n\
         Só bloqueie por: bug real, falha de segurança, perda de dados ou requisito da tarefa não atendido. \
         Estilo, nomes, preferências e melhorias opcionais não bloqueiam.\n\n\
         Formato da resposta, obrigatório:\n\
         - Primeira linha: APROVADO ou CORRIGIR.\n\
         - Se APROVADO, no máximo mais uma linha.\n\
         - Se CORRIGIR, uma linha por problema: `@agente: arquivo:linha, o problema e o que fazer`. Agentes: {executors}.",
        head(c),
        c.flow.request,
        if c.done.is_empty() { "(sem resumo)" } else { c.done },
        clip(diff, 80_000),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &VecDeque<Pending>) -> Vec<&str> {
        v.iter().map(|p| p.agent.as_str()).collect()
    }

    #[test]
    fn mention_needs_word_boundary() {
        let a = default_agents();
        assert!(mentions("mande para lucas@backend.com", &a).is_empty());
        let m = mentions("(@Frontend) e depois @backend, @frontend @ninguem", &a);
        assert_eq!(m.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["frontend", "backend"]);
    }

    #[test]
    fn delegation_only_at_line_start_and_outside_code() {
        let a = default_agents();
        let text = "Fiz o que o @frontend pediu.\n```\n@frontend: exemplo\n```\n**@backend**: crie a rota\ncom paginação\n- @frontend: use a rota\n@backend: e o teste";
        assert_eq!(
            delegations(text, &a),
            [
                ("frontend".into(), "use a rota".into()),
                ("backend".into(), "crie a rota\ncom paginação\ne o teste".to_string()),
            ]
        );
    }

    #[test]
    fn verdicts() {
        let a = default_agents();
        assert_eq!(verdict("**APROVADO**\n@backend bom trabalho", &a, None), Verdict::Approved);
        assert_eq!(
            verdict("CORRIGIR\n@backend: a.rs:3, divide por zero", &a, None),
            Verdict::Fix(vec![("backend".into(), "a.rs:3, divide por zero".into())])
        );
        assert!(matches!(verdict("CORRIGIR\nfalta validar", &a, Some("frontend")), Verdict::Fix(v) if v[0].0 == "frontend"));
        assert_eq!(verdict("acho que está ok", &a, Some("backend")), Verdict::Unclear);
    }

    #[test]
    fn routing() {
        let a = default_agents();
        let f = start("mude a cor do botão", Mode::Padrao, &a, None).unwrap();
        assert_eq!(ids(&f.queue), ["frontend"]);
        assert_eq!(f.reviewer.as_deref(), Some("revisor"));

        let f = start("arrume o bug", Mode::Rapido, &a, None).unwrap();
        assert_eq!((ids(&f.queue), f.reviewer), (vec!["backend"], None));

        let f = start("@frontend e @backend, @revisor confere", Mode::Rapido, &a, None).unwrap();
        assert_eq!(ids(&f.queue), ["frontend", "backend"]);
        assert!(f.reviewer.is_some() && !f.review_only);

        let f = start("@revisor olha meu código", Mode::Rapido, &a, None).unwrap();
        assert!(f.review_only && f.queue.is_empty());

        let f = start("nova api", Mode::Completo, &a, None).unwrap();
        assert_eq!(ids(&f.queue), ["planejador", "backend"]);

        let f = start("agora mude a api", Mode::Completo, &a, Some("frontend")).unwrap();
        assert_eq!(ids(&f.queue), ["frontend"]);
    }

    #[test]
    fn executors_cannot_ping_pong() {
        let a = default_agents();
        let mut f = Flow::default();
        after_execute(&mut f, "backend", "@frontend: use a rota\n@backend: eu mesmo", &a);
        assert_eq!(ids(&f.queue), ["frontend"]);
        f.queue.clear();
        after_execute(&mut f, "backend", "@frontend: de novo", &a);
        assert!(f.queue.is_empty());
    }

    #[test]
    fn plan_replaces_queue_only_when_it_delegates() {
        let a = default_agents();
        let mut f = start("@planejador nova tela", Mode::Padrao, &a, None).unwrap();
        f.queue.pop_front();
        let mut g = f.clone();
        after_plan(&mut f, "planejador", "Plano\n@backend: rota\n@frontend: tela", &a);
        assert_eq!(ids(&f.queue), ["backend", "frontend"]);
        after_plan(&mut g, "planejador", "Plano sem delegar", &a);
        assert_eq!(ids(&g.queue), ["frontend"]);
        assert!(g.plan.is_some());
    }

    #[test]
    fn manager_opens_only_when_there_is_something_to_distribute() {
        let a = default_agents();
        let f = start("nova api", Mode::Gestor, &a, None).unwrap();
        assert_eq!(ids(&f.queue), ["gestor", "backend"]);
        let f = start("@frontend mude a cor", Mode::Gestor, &a, None).unwrap();
        assert_eq!((ids(&f.queue), f.manager.as_deref()), (vec!["frontend"], Some("gestor")));
        let f = start("ajuste mais", Mode::Gestor, &a, Some("frontend")).unwrap();
        assert_eq!(ids(&f.queue), ["frontend"]);
        assert!(start("x", Mode::Gestor, &a[1..], None).is_err());
    }

    #[test]
    fn manager_distribution() {
        let a = default_agents();
        let run = |text: &str| {
            let mut f = start("faça algo", Mode::Gestor, &a, None).unwrap();
            f.queue.pop_front();
            after_manage(&mut f, "gestor", text, &a);
            f
        };
        let f = run("@frontend: troque a cor\nSEM REVISÃO");
        assert_eq!((ids(&f.queue), f.reviewer), (vec!["frontend"], None));
        assert_eq!(ids(&run("não sei").queue), ["backend"]);
        assert_eq!(ids(&run("@backend: rota\n@planejador: divida").queue), ["planejador", "backend"]);
        assert_eq!(ids(&run("@planejador: divida").queue), ["planejador", "backend"]);
        let f = run("@revisor: olhe");
        assert!(f.review_only && f.audit && f.queue.is_empty());
        assert_eq!(f.review_note.as_deref(), Some("Orientação de @gestor: olhe"));
        // Citou também um executor: ele corrige o que o revisor achar.
        let mut f = start("@gestor veja a tela, use @frontend e @revisor", Mode::Padrao, &a, None).unwrap();
        after_manage(&mut f, "gestor", "@revisor: olhe", &a);
        assert!(f.audit && !f.review_only && f.queue.is_empty());
    }

    #[test]
    fn rulings() {
        let a = default_agents();
        assert_eq!(ruling("**ENCERRAR**: está certo", &a), Ruling::Close("está certo".into()));
        assert_eq!(ruling("PERGUNTAR: qual banco?", &a), Ruling::Ask("qual banco?".into()));
        assert_eq!(ruling("@backend: trate o zero", &a), Ruling::Fix(vec![("backend".into(), "trate o zero".into())]));
        assert_eq!(ruling("talvez", &a), Ruling::Ask("talvez".into()));
    }
}
