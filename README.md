# orchestrator

Orquestra agentes de código no seu computador, via localhost. Você cria uma tarefa e ela já começa:
um agente executa, outro revisa, e eles se chamam por `@menção`. Tudo roda pelas CLIs do
[Claude Code](https://code.claude.com/docs), do [OpenCode](https://opencode.ai/docs/) e do
[Codex](https://developers.openai.com/codex/cli) (ChatGPT), com as suas assinaturas.

## Usar

Precisa de Rust, git e das CLIs que você for usar:

```sh
npm install -g @anthropic-ai/claude-code opencode-ai @openai/codex
cargo install --path .
cd ~/projetos/meu-app && orchestrator
```

Abre em http://localhost:4700. Cada pasta é um projeto. Entre em **Contas**, conecte as suas e crie a primeira tarefa.
`orchestrator --help` mostra as opções.

## Projetos

A barra lateral separa tudo por projeto. Em cada um dá para renomear, criar tarefas, ver as **Alterações** ainda não
commitadas, fazer commit e trocar, criar ou buscar branches. O nome só muda aqui, a pasta continua igual.

- A troca de branch leva junto as alterações abertas. Se alguma fosse se perder, ela é recusada.
- Com uma tarefa rodando, branch e commit ficam bloqueados naquele repositório.
- O commit é local. O push continua com você.

## Uso

A aba **Uso** mostra quanto das assinaturas já foi gasto e quando renova, e o topo da página traz a janela mais apertada
de cada uma: 5 horas e semana no Claude; 5 horas, semana e mês no OpenCode Go;
os que o seu plano tiver no ChatGPT. Embaixo, os tokens que o orchestrator
gastou hoje, em 7 e em 30 dias, por modelo.

- Consultar não gasta tokens. No Claude e no ChatGPT, quem responde é a própria CLI.
- No OpenCode Go, a chave é lida do arquivo de login da CLI e enviada só para `opencode.ai`.

## Agentes padrão

| Agente        | Papel   | CLI         | Modelo                            |
| ------------- | ------- | ----------- | --------------------------------- |
| `@gestor`     | coordena | OpenCode   | `opencode-go/deepseek-v4.1-flash` |
| `@planejador` | planeja | OpenCode    | `opencode-go/deepseek-v4.1-flash` |
| `@backend`    | executa | Claude Code | `claude-opus-5-6`                 |
| `@frontend`   | executa | Claude Code | `claude-opus-5-6`                 |
| `@revisor`    | revisa  | OpenCode    | `opencode-go/deepseek-v4.1-flash` |

Dá para mudar tudo em **Agentes**, inclusive pôr um agente no Codex, com a conta do ChatGPT. No Go, os modelos DeepSeek só funcionam depois de liberar a região
**Global** em *Settings › Privacy* no console do OpenCode. Sem assinatura Go, use
`opencode/deepseek-v4.1-flash-free`.

## Como uma tarefa anda

| Fluxo    | Passos                       |
| -------- | ---------------------------- |
| rápido   | executa                      |
| padrão   | executa → revisa             |
| completo | planeja → executa → revisa   |
| gestor   | o gestor escolhe quem participa e desempata |

- `@backend crie a rota e @frontend a tela`: os dois trabalham, nessa ordem.
- `@revisor confere se a tela atualiza ao mudar a data`: o revisor lê o código, responde e não corrige nada. Responda
  `pode corrigir` e o executor recebe os pontos. O que ainda não foi commitado também entra na revisão.
- `@gestor …`: o gestor distribui a tarefa. Se revisor e executor travarem, ele decide, uma vez por rodada.
- `@gestor revise a tela com o @frontend e o @revisor`: o revisor olha, e o `@frontend` corrige só se houver problema.
- `@planejador …`: planeja e segue para a execução.
- Sem `@`, o executor é escolhido pelas palavras-chave de cada agente.
- Solte, cole ou escolha imagens (PNG, JPG, GIF ou WebP, até 10 MB). Elas entram no texto como `<@anexo1>`, `<@anexo2>`.
  Só ajudam os agentes cujo modelo enxerga imagens; os outros seguem pelo texto.
- Um agente chama outro terminando a resposta com uma linha que começa com `@agente:`.
- Quando uma tarefa termina e você não está olhando, o ícone e o título da aba mostram quantas respostas novas há:
  verde se deu certo, amarelo se alguma falhou ou precisa de você.
- Com a tarefa parada, responda no campo de baixo para continuar na mesma sessão.

## Por que não fica em looping

As regras são código (`src/flow.rs`, `src/engine.rs`). O gestor só entra quando você o escolhe, e não passa dos limites.

- O revisor recebe o diff pronto e só pode barrar por bug, segurança, perda de dados ou requisito não atendido.
- Há uma rodada de correção. A segunda revisão vê só o que mudou desde a primeira.
- Nada mudou, nada é revisado. Se o executor discorda e não muda nada, a tarefa para e chama você.
- Um executor chama outro no máximo uma vez por rodada, e há um teto de execuções.
- Correções e respostas retomam a sessão da CLI, sem reler o projeto.
- Quem passa do tempo ou fica mudo é encerrado, junto com os processos que abriu. Falha não repete sozinha.

Os limites ficam em **Ajustes**.

## Custo

Chaves de API da Anthropic e da OpenAI são retiradas do ambiente dos agentes, para valer a assinatura. Se o Codex
estiver logado com chave de API, que cobra por uso, o agente nem começa. A tela de agentes avisa quando um modelo do OpenCode pode ser cobrado por uso. No console do OpenCode,
deixe **Use balance** desligado para o Go não gastar saldo ao passar do limite.

## Segurança

- O servidor só escuta em `127.0.0.1` e recusa requisições vindas de outros sites.
- Gestor, planejador e revisor só leem arquivos. Executores editam e rodam comandos comuns de desenvolvimento; o resto é
  negado. No Codex, quem limita é a sandbox dele: só escreve na pasta do projeto. Isso evita acidentes, mas não é uma sandbox: `npm` ou `python` podem executar qualquer coisa.
- Os agentes são instruídos a não fazer commit nem push. As mudanças ficam na pasta para você conferir.
- Tarefas e terminais ficam em `~/.orchestrator`.

Para atualizar: `git pull` e `cargo install --path .` na pasta do orchestrator, com ele fechado.

Tarefas do mesmo repositório rodam uma de cada vez; de projetos diferentes, em paralelo. O que você editar na pasta
durante uma tarefa entra no diff dela.

## Desenvolver

```sh
cargo test                     # inclui o fluxo inteiro contra CLIs falsas
cargo run -- --data /tmp/orch  # em debug, a pasta web/ é lida do disco
```

`ORCHESTRATOR_CLAUDE` e `ORCHESTRATOR_OPENCODE` apontam para outros executáveis. A interface não tem etapa de build;
xterm.js (MIT) e a fonte OpenMono (OFL) estão em `web/`.
