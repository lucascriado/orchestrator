//! O fluxo inteiro contra CLIs falsas que falam o mesmo JSON das verdadeiras.
use crate::engine::Engine;
use crate::model::*;
use crate::runner::Bins;
use crate::{snapshot, store::Store};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// `claude` roda `on_claude` (shell) e responde com $OUT; idem `opencode`.
/// $N é o número da chamada e o prompt recebido fica em `<cli>.<n>.in`.
struct World {
    dir: tempfile::TempDir,
    engine: Arc<Engine>,
    project: String,
}

fn script(dir: &Path, name: &str, body: &str, reply: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(name);
    let d = dir.display();
    let text = format!(
        "#!/bin/sh\nN=$(($(cat {d}/{name}.n 2>/dev/null || echo 0)+1)); echo $N > {d}/{name}.n\n\
         cat > {d}/{name}.$N.in; echo \"$*\" > {d}/{name}.$N.args\nOUT=ok\n{body}\n{reply}\n"
    );
    std::fs::write(&p, text).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

impl World {
    async fn new(claude: &str, opencode: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        snapshot::init(&repo).await.unwrap();
        let bins = Bins {
            claude: script(dir.path(), "claude", claude,
                r#"printf '{"type":"result","subtype":"success","is_error":false,"session_id":"c1","result":"%s"}\n' "$OUT""#),
            opencode: script(dir.path(), "opencode", opencode,
                r#"printf '{"type":"text","sessionID":"o1","part":{"text":"%s"}}\n{"type":"step_finish","part":{"reason":"stop"}}\n' "$OUT""#),
            // O login não conta como chamada: sai antes do contador.
            codex: script(dir.path(), "codex", "OUT=ok",
                r#"T=$((N*100)); printf '{"type":"thread.started","thread_id":"x1"}\n{"type":"item.completed","item":{"type":"agent_message","text":"%s"}}\n{"type":"turn.completed","usage":{"input_tokens":%s,"cached_input_tokens":0,"output_tokens":%s}}\n' "$OUT" $T $N"#),
        };
        let codex = std::fs::read_to_string(&bins.codex).unwrap();
        let login = "#!/bin/sh\n[ \"$1\" = login ] && { cat \"$0.login\" >&2; exit 0; }\n";
        std::fs::write(&bins.codex, codex.replacen("#!/bin/sh\n", login, 1)).unwrap();
        std::fs::write(dir.path().join("codex.login"), "Logged in using ChatGPT\n").unwrap();
        let engine = Engine::new(Store::open(dir.path().join("data")).unwrap(), bins);
        let project = crate::api::register_project(&engine, repo.to_str().unwrap(), false).await.ok().unwrap().id;
        Self { dir, engine, project }
    }
    async fn wait(&self, id: &str) -> Task {
        let t0 = Instant::now();
        loop {
            let t = self.engine.store.task(id).unwrap();
            if !t.status.active() {
                return t;
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "não terminou: {t:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn go(&self, text: &str, mode: Mode) -> Task {
        let t = self.engine.create(text, &self.project, mode, &[]).unwrap();
        self.wait(&t.id).await
    }
    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap()
    }
}

fn who(t: &Task) -> Vec<&str> {
    t.steps.iter().map(|s| s.agent.as_str()).collect()
}

#[tokio::test]
async fn approved_first_time_takes_two_calls() {
    let w = World::new("echo linha$N >> a.txt; OUT='fiz'", "OUT=APROVADO").await;
    let t = w.go("crie a api", Mode::Padrao).await;
    assert_eq!((t.status, who(&t)), (Status::Done, vec!["backend", "revisor"]), "{}", t.reason);
    assert!(w.file("opencode.1.in").contains("+linha1"));
    assert!(w.engine.store.diff(&t.id).contains("+linha1"));
}

#[tokio::test]
async fn no_change_means_no_review() {
    let w = World::new("OUT='já estava certo'", "OUT=APROVADO").await;
    let t = w.go("explique a api", Mode::Padrao).await;
    assert_eq!((t.status, who(&t)), (Status::Done, vec!["backend"]));
}

#[tokio::test]
async fn fix_resumes_session_and_second_review_sees_only_the_fix() {
    let w = World::new(
        "echo linha$N >> a.txt",
        r"if [ $N = 1 ]; then OUT='CORRIGIR\n@backend: a.txt:1, faltou o caso X'; else OUT=APROVADO; fi",
    )
    .await;
    let t = w.go("crie a api", Mode::Padrao).await;
    assert_eq!((t.status, who(&t)), (Status::Done, vec!["backend", "revisor", "backend", "revisor"]), "{}", t.reason);
    assert!(w.file("claude.2.args").contains("--resume c1"));
    assert!(w.file("claude.2.in").contains("faltou o caso X"));
    let second = w.file("opencode.2.in");
    assert!(second.contains("+linha2") && !second.contains("+linha1"));
}

#[tokio::test]
async fn stubborn_reviewer_cannot_loop() {
    let w = World::new("echo linha$N >> a.txt", r"OUT='CORRIGIR\n@backend: ainda não gostei'").await;
    let t = w.go("crie a api", Mode::Padrao).await;
    assert_eq!((t.status, t.steps.len()), (Status::Attention, 4), "{}", t.reason);
    // A pessoa responde sem menção: volta para o último executor.
    w.engine.message(&t.id, "ignore o revisor e termine", &[]).unwrap();
    let t = w.wait(&t.id).await;
    assert_eq!(t.steps[4].agent, "backend");
}

#[tokio::test]
async fn disagreement_without_changes_stops() {
    let w = World::new("[ $N = 1 ] && echo x > a.txt; OUT='o revisor errou'", r"OUT='CORRIGIR\n@backend: errado'").await;
    let t = w.go("crie a api", Mode::Padrao).await;
    assert_eq!((t.status, t.steps.len()), (Status::Attention, 3), "{}", t.reason);
}

#[tokio::test]
async fn plan_delegates_in_order_and_executors_hand_over() {
    let w = World::new(
        r"echo linha$N >> a.txt; [ $N = 1 ] && OUT='rota pronta\n@frontend: use GET /x'",
        r"if [ $N = 1 ]; then OUT='plano\n@backend: crie GET /x'; else OUT=APROVADO; fi",
    )
    .await;
    let t = w.go("nova página de x", Mode::Completo).await;
    assert_eq!(who(&t), ["planejador", "backend", "frontend", "revisor"], "{}", t.reason);
    assert!(w.file("claude.2.in").contains("use GET /x"));
}

#[tokio::test]
async fn failure_keeps_the_step_for_retry() {
    let w = World::new("if [ $N = 1 ]; then echo 'limite atingido' >&2; exit 1; fi; echo x > a.txt", "OUT=APROVADO").await;
    let t = w.go("crie a api", Mode::Padrao).await;
    assert_eq!((t.status, t.reason.as_str()), (Status::Failed, "@backend: limite atingido"));
    w.engine.retry(&t.id).unwrap();
    let t = w.wait(&t.id).await;
    assert_eq!((t.status, who(&t)), (Status::Done, vec!["backend", "backend", "revisor"]), "{}", t.reason);
}

#[tokio::test]
async fn cancel_kills_the_whole_process_tree() {
    let w = World::new("(sleep 2; touch ../vivo) & sleep 60", "").await;
    let t = w.engine.create("crie a api", &w.project, Mode::Rapido, &[]).unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    w.engine.cancel(&t.id);
    assert_eq!(w.wait(&t.id).await.status, Status::Cancelled);
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert!(!w.dir.path().join("vivo").exists());
}

#[tokio::test]
async fn silent_agent_is_stopped() {
    let w = World::new("sleep 60", "").await;
    w.engine.store.write(|db| db.settings.idle_timeout_secs = 1);
    let t = w.go("crie a api", Mode::Rapido).await;
    assert_eq!(t.status, Status::Failed);
    assert!(t.reason.contains("sem responder"), "{}", t.reason);
}

#[tokio::test]
async fn background_process_holding_stdout_does_not_hang() {
    let w = World::new("echo x > a.txt; sleep 60 &", "OUT=APROVADO").await;
    let t0 = Instant::now();
    let t = w.go("crie a api", Mode::Rapido).await;
    assert_eq!(t.status, Status::Done, "{}", t.reason);
    assert!(t0.elapsed() < Duration::from_secs(8));
}

#[tokio::test]
async fn reviewer_alone_reports_without_fixing() {
    let w = World::new("", r"OUT='CORRIGIR\n@backend: bug'").await;
    std::fs::write(w.dir.path().join("repo/meu.txt"), "meu código\n").unwrap();
    let t = w.go("@revisor olha isso", Mode::Padrao).await;
    assert_eq!((t.status, who(&t)), (Status::Done, vec!["revisor"]), "{}", t.reason);
    assert!(w.file("opencode.1.in").contains("+meu código"));
}

#[tokio::test]
async fn manager_distributes_then_flow_goes_on() {
    let w = World::new("echo linha$N >> a.txt", r"if [ $N = 1 ]; then OUT='@frontend: faça a tela'; else OUT=APROVADO; fi").await;
    let t = w.go("algo novo", Mode::Gestor).await;
    assert_eq!((t.status, who(&t)), (Status::Done, vec!["gestor", "frontend", "revisor"]), "{}", t.reason);
    assert!(w.file("claude.1.in").contains("passada por @gestor"));
}

#[tokio::test]
async fn manager_settles_a_deadlock_once() {
    // 1 distribui, 2 e 3 revisam e reprovam, 4 desempata com uma última correção.
    let w = World::new(
        "echo linha$N >> a.txt",
        r"case $N in 1) OUT='@backend: faça';; 4) OUT='@backend: só isto';; *) OUT='CORRIGIR\n@backend: não gostei';; esac",
    )
    .await;
    let t = w.go("algo novo", Mode::Gestor).await;
    let order = ["gestor", "backend", "revisor", "backend", "revisor", "gestor", "backend"];
    assert_eq!((t.status, who(&t)), (Status::Done, order.to_vec()), "{}", t.reason);
    assert!(w.file("opencode.4.in").contains("não gostei"));
    assert!(w.file("claude.3.in").contains("só isto"));
}

#[tokio::test]
async fn manager_can_close_a_disagreement() {
    let w = World::new(
        "[ $N = 1 ] && echo x > a.txt; OUT='o revisor errou'",
        r"case $N in 1) OUT='@backend: faça';; 2) OUT='CORRIGIR\n@backend: errado';; *) OUT='ENCERRAR: executor tem razão';; esac",
    )
    .await;
    let t = w.go("algo novo", Mode::Gestor).await;
    assert_eq!((t.status, t.reason.as_str()), (Status::Done, "@gestor encerrou: executor tem razão"));
    assert_eq!(who(&t), ["gestor", "backend", "revisor", "backend", "gestor"]);
}

#[tokio::test]
async fn projects_respect_the_chosen_folder() {
    let w = World::new("echo x > novo.txt", "OUT=APROVADO").await;
    let sub = w.dir.path().join("repo/sub");
    std::fs::create_dir(&sub).unwrap();
    let add = |p: std::path::PathBuf, init| {
        let e = w.engine.clone();
        async move { crate::api::register_project(&e, p.to_str().unwrap(), init).await }
    };
    let p = add(sub.join(""), false).await.ok().unwrap();
    assert_eq!(p.path, sub.to_str().unwrap());
    let t = w.engine.create("crie a api", &p.id, Mode::Padrao, &[]).unwrap();
    assert_eq!(w.wait(&t.id).await.status, Status::Done);
    assert!(sub.join("novo.txt").exists() && w.engine.store.diff(&t.id).contains("sub/novo.txt"));
    // Uma pasta que só reúne projetos não vira repositório.
    assert!(add(w.dir.path().into(), true).await.is_err());
    let plain = tempfile::tempdir().unwrap();
    assert!(add(plain.path().into(), false).await.is_err());
    assert!(add(plain.path().into(), true).await.is_ok());
}

#[tokio::test]
async fn repository_is_locked_while_an_agent_works() {
    use axum::extract::{Path as P, State};
    let w = World::new("sleep 1; echo x > a.txt", "OUT=APROVADO").await;
    let t = w.engine.create("crie a api", &w.project, Mode::Rapido, &[]).unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let switch = || {
        let b = serde_json::from_str(r#"{"name":"outra","kind":"new"}"#).unwrap();
        crate::projects::switch(State(w.engine.clone()), P(w.project.clone()), axum::Json(b))
    };
    assert!(switch().await.is_err());
    let first = w.wait(&t.id).await.branch;
    assert!(!first.is_empty());
    assert_eq!(switch().await.ok().unwrap().0.branch, "outra");
    assert_eq!(w.go("mais", Mode::Rapido).await.branch, "outra");
    // Remover o projeto leva o histórico, mas não os arquivos.
    assert!(crate::projects::remove(State(w.engine.clone()), P(w.project.clone())).await.is_ok());
    assert!(w.engine.store.task(&t.id).is_none() && w.dir.path().join("repo/a.txt").exists());
}

#[tokio::test]
async fn images_reach_both_clis_once_per_session() {
    let w = World::new("echo linha$N >> a.txt", r"if [ $N = 1 ]; then OUT='CORRIGIR\n@backend: falta algo'; else OUT=APROVADO; fi").await;
    let send = |n: &str| crate::attachments::upload(&w.engine.store.uploads(), n, b"\x89PNG").unwrap();
    let new = |token: &str, id: String| crate::attachments::NewAttachment { token: token.into(), id };
    let t = w.engine.create("crie a api <@anexo1>", &w.project, Mode::Padrao, &[new("anexo1", send("u1"))]).unwrap();
    let t = w.wait(&t.id).await;
    assert_eq!((t.status, t.steps.len()), (Status::Done, 4), "{}", t.reason);
    let file = w.engine.store.attachments_dir(&t.id).join("anexo1.png");
    let file = file.to_str().unwrap();
    assert!(w.file("claude.1.in").contains(file) && w.file("claude.1.args").contains("--add-dir"));
    assert!(w.file("opencode.1.args").contains(&format!("-f {file}")));
    // A correção e a segunda revisão continuam a mesma sessão: sem reenviar.
    assert!(!w.file("claude.2.in").contains(file) && !w.file("opencode.2.args").contains(file));

    assert!(w.engine.message(&t.id, "e <@anexo1>", &[new("anexo1", send("u2"))]).is_err());
    w.engine.message(&t.id, "agora <@anexo2>", &[new("anexo2", send("u3"))]).unwrap();
    let t = w.wait(&t.id).await;
    assert!(w.file("claude.3.in").contains("anexo2.png") && !w.file("claude.3.in").contains("anexo1.png"));
    assert_eq!(t.attachments.len(), 2);
}

#[tokio::test]
async fn spent_survives_deleting_the_task() {
    let w = World::new("echo x >> a.txt", "OUT=APROVADO").await;
    let t = w.go("crie a api", Mode::Padrao).await;
    w.engine.store.delete_task(&t.id);
    let runs = w.engine.store.read(|db| db.spent.iter().map(|s| (s.provider, s.runs)).collect::<Vec<_>>());
    assert_eq!(runs, [(Provider::Claude, 1), (Provider::Opencode, 1)]);
}

#[tokio::test]
async fn codex_resumes_counts_only_new_tokens_and_refuses_api_key() {
    let w = World::new("OUT=ok", "OUT=APROVADO").await;
    w.engine.store.write(|db| {
        let a = db.agents.iter_mut().find(|a| a.id == "backend").unwrap();
        (a.provider, a.model) = (Provider::Codex, "gpt-6.3-astra".into());
    });
    let t = w.go("crie a api", Mode::Rapido).await;
    assert_eq!(t.status, Status::Done, "{}", t.reason);
    assert!(w.file("codex.1.args").starts_with("exec -s workspace-write --json --ignore-user-config"));
    w.engine.message(&t.id, "@backend continue", &[]).unwrap();
    let t = w.wait(&t.id).await;
    let args = w.file("codex.2.args");
    assert!(args.starts_with("exec -s workspace-write resume --json") && args.trim_end().ends_with("x1 -"), "{args}");
    // A CLI disse 100 e depois 200, somados: cada execução gastou 100.
    assert_eq!(t.steps.iter().map(|s| (s.tokens.input, s.tokens.output)).collect::<Vec<_>>(), [(100, 1), (100, 1)]);

    std::fs::write(w.dir.path().join("codex.login"), "API key configured - sk-***\n").unwrap();
    let t = w.go("mais uma api", Mode::Rapido).await;
    assert_eq!(t.status, Status::Failed);
    assert!(t.steps[0].output.contains("cobra por uso") && !w.dir.path().join("codex.3.args").exists(), "{t:?}");
}

#[tokio::test]
async fn reviewer_reads_the_code_when_nothing_changed_and_findings_reach_the_executor() {
    let w = World::new("echo x >> a.txt", r"[ $N = 1 ] && OUT='CORRIGIR\n@frontend: a.tsx:3, não recarrega' || OUT=APROVADO").await;
    let t = w.go("@revisor a tela atualiza ao mudar a data?", Mode::Padrao).await;
    assert_eq!((t.status, who(&t)), (Status::Done, vec!["revisor"]), "{}", t.reason);
    assert!(t.reason.contains("responda para mandar corrigir"));
    let first = w.file("opencode.1.in");
    assert!(first.contains("lendo o código") && !first.contains("<diff>"), "{first}");
    w.engine.message(&t.id, "@frontend pode corrigir", &[]).unwrap();
    let t = w.wait(&t.id).await;
    assert_eq!((t.status, who(&t)), (Status::Done, vec!["revisor", "frontend", "revisor"]), "{}", t.reason);
    assert!(w.file("claude.1.in").contains("a.tsx:3, não recarrega"));
}

#[tokio::test]
async fn manager_sends_to_review_and_the_named_executor_fixes() {
    let request = "@gestor revise se algo na tela não atualiza, vai precisar do @frontend e do @revisor";
    let w = World::new(
        "echo x >> a.txt",
        r"case $N in 1) OUT='@revisor: olhe os filtros';; 2) OUT='CORRIGIR\na.tsx:3 não recarrega';; *) OUT=APROVADO;; esac",
    )
    .await;
    let t = w.go(request, Mode::Padrao).await;
    assert_eq!((t.status, who(&t)), (Status::Done, vec!["gestor", "revisor", "frontend", "revisor"]), "{}", t.reason);
    assert!(w.file("opencode.2.in").contains("olhe os filtros"));
    assert!(w.file("opencode.3.in").contains("+x"));

    // Se está tudo certo, ninguém mexe em nada.
    let w = World::new("echo x >> a.txt", r"[ $N = 1 ] && OUT='@revisor: olhe' || OUT='APROVADO\ntudo recarrega'").await;
    let t = w.go(request, Mode::Padrao).await;
    assert_eq!((t.status, who(&t)), (Status::Done, vec!["gestor", "revisor"]), "{}", t.reason);
}
