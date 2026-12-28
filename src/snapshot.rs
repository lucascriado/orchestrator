//! Fotografa a pasta de trabalho como uma árvore git, usando um índice
//! temporário. Inclui arquivos novos e não toca no índice nem nos commits da pessoa.
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::process::Command;

async fn git(dir: &Path, index: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut c = Command::new("git");
    // Sem quotepath, nomes com acento saem legíveis.
    c.arg("-C").arg(dir).args(["-c", "core.quotepath=false"]).args(args).stdin(std::process::Stdio::null());
    // Mensagens em inglês, para reconhecer "not a git repository".
    c.env("LC_ALL", "C").env("GIT_TERMINAL_PROMPT", "0").kill_on_drop(true);
    if let Some(i) = index {
        c.env("GIT_INDEX_FILE", i);
    }
    let out = c.output().await.context("não consegui executar o git")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = if err.trim().is_empty() { String::from_utf8_lossy(&out.stdout) } else { err };
        bail!("git {}: {}", args[0], msg.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub async fn root(dir: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(dir, None, &["rev-parse", "--show-toplevel"]).await?.trim_end_matches(['\r', '\n'])))
}

pub async fn init(dir: &Path) -> Result<()> {
    git(dir, None, &["init", "-q"]).await?;
    // Sem .gitignore, cada foto da pasta leria todas as dependências. Este arquivo
    // fica dentro do .git e não aparece no projeto.
    let info = dir.join(".git/info");
    std::fs::create_dir_all(&info)?;
    std::fs::write(info.join("exclude"), "node_modules/\nvendor/\ntarget/\n.venv/\nvenv/\n__pycache__/\n")?;
    Ok(())
}

pub async fn take(dir: &Path) -> Result<String> {
    static N: AtomicU64 = AtomicU64::new(0);
    let root = root(dir).await?;
    let tmp = std::env::temp_dir().join(format!(
        "orchestrator-index-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    // Partir do índice real evita recalcular o hash de todos os arquivos.
    let real = git(&root, None, &["rev-parse", "--git-path", "index"]).await?;
    let _ = std::fs::copy(root.join(real.trim()), &tmp);
    let res = async {
        git(&root, Some(&tmp), &["add", "-A"]).await?;
        git(&root, Some(&tmp), &["write-tree"]).await
    }
    .await;
    let _ = std::fs::remove_file(&tmp);
    Ok(res?.trim().to_string())
}

/// Árvore do último commit, ou a árvore vazia num repositório sem commits.
pub async fn head(dir: &Path) -> Result<String> {
    match git(dir, None, &["rev-parse", "--verify", "-q", "HEAD^{tree}"]).await {
        Ok(t) => Ok(t.trim().to_string()),
        Err(_) => Ok(git(dir, None, &["hash-object", "-w", "-t", "tree", "--stdin"]).await?.trim().to_string()),
    }
}

pub async fn diff(dir: &Path, from: &str, to: &str) -> Result<String> {
    git(dir, None, &["diff", "--no-ext-diff", "--no-color", "--find-renames", "--src-prefix=a/", "--dst-prefix=b/", from, to]).await
}

#[derive(Serialize, Debug)]
pub struct GitState {
    pub branch: String,
    /// HEAD solto: `branch` traz o commit.
    pub detached: bool,
    pub local: Vec<String>,
    /// Branches remotas (`origin/x`) que ainda não têm versão local.
    pub remote: Vec<String>,
    pub has_remote: bool,
    pub changed: usize,
}

pub async fn branch(dir: &Path) -> Result<(String, bool)> {
    // symbolic-ref também responde num repositório sem commits.
    match git(dir, None, &["symbolic-ref", "--short", "-q", "HEAD"]).await {
        Ok(b) => Ok((b.trim().into(), false)),
        Err(_) => Ok((git(dir, None, &["rev-parse", "--short", "HEAD"]).await?.trim().into(), true)),
    }
}

pub async fn state(dir: &Path) -> Result<GitState> {
    let refs = |pattern: &'static str| async move {
        let out = git(dir, None, &["for-each-ref", "--sort=-committerdate", "--format=%(refname)", pattern]).await?;
        Ok::<_, anyhow::Error>(out.lines().filter_map(|l| l.strip_prefix(pattern)).map(str::to_string).collect::<Vec<_>>())
    };
    let (current, local, remote, remotes, status) = tokio::try_join!(
        branch(dir),
        refs("refs/heads/"),
        refs("refs/remotes/"),
        git(dir, None, &["remote"]),
        // Sem travar o índice: um agente pode estar usando o git agora.
        git(dir, None, &["--no-optional-locks", "status", "--porcelain"]),
    )?;
    let (branch, detached) = current;
    let mut local = local;
    if !detached && !local.contains(&branch) {
        local.insert(0, branch.clone());
    }
    let remote = remote
        .into_iter()
        .filter(|r| r.split_once('/').is_some_and(|(_, n)| n != "HEAD" && !local.iter().any(|l| l == n)))
        .collect();
    Ok(GitState { branch, detached, local, remote, has_remote: !remotes.trim().is_empty(), changed: status.lines().count() })
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Local,
    Remote,
    New,
}

/// Troca de branch. O git leva junto as alterações abertas e recusa se alguma
/// fosse sobrescrita; nada é descartado.
pub async fn switch(dir: &Path, name: &str, kind: Target) -> Result<()> {
    if name.starts_with('-') || git(dir, None, &["check-ref-format", "--branch", name]).await.is_err() {
        bail!("\"{name}\" não serve como nome de branch");
    }
    let args: &[&str] = match kind {
        Target::Local => &["switch", "--no-guess", name],
        Target::Remote => &["switch", "--track", name],
        Target::New => &["switch", "-c", name],
    };
    git(dir, None, args).await.map(|_| ()).map_err(|e| {
        let msg = e.to_string();
        if msg.contains("would be overwritten") {
            let files: Vec<_> = msg.lines().filter_map(|l| l.strip_prefix('\t')).take(5).collect();
            anyhow!("há alterações que se perderiam na troca; faça commit antes ({})", files.join(", "))
        } else if msg.contains("already exists") {
            anyhow!("já existe uma branch chamada {name}")
        } else {
            e
        }
    })
}

/// Commit de tudo que está alterado no repositório.
pub async fn commit(dir: &Path, message: &str) -> Result<()> {
    let root = root(dir).await?;
    git(&root, None, &["add", "-A"]).await?;
    git(&root, None, &["commit", "-q", "-m", message]).await.map(|_| ()).map_err(|e| {
        let msg = e.to_string();
        if msg.contains("nothing to commit") {
            anyhow!("não há alterações para commitar")
        } else if msg.contains("Please tell me who you are") {
            anyhow!("o git ainda não sabe seu nome e e-mail; rode git config --global user.name e user.email")
        } else {
            e
        }
    })
}

pub async fn fetch(dir: &Path) -> Result<()> {
    match tokio::time::timeout(Duration::from_secs(60), git(dir, None, &["fetch", "--all", "--prune", "-q"])).await {
        Ok(r) => r.map(|_| ()),
        Err(_) => bail!("o remoto não respondeu em 60 s; se ele pede senha, rode git fetch no terminal"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sees_new_files_without_touching_the_index() {
        let d = tempfile::tempdir().unwrap();
        init(d.path()).await.unwrap();
        let empty = head(d.path()).await.unwrap();
        std::fs::write(d.path().join("a.txt"), "um\n").unwrap();
        let t1 = take(d.path()).await.unwrap();
        assert!(diff(d.path(), &empty, &t1).await.unwrap().contains("+um"));
        std::fs::write(d.path().join("a.txt"), "dois\n").unwrap();
        std::fs::write(d.path().join("página.txt"), "x\n").unwrap();
        let t2 = take(d.path()).await.unwrap();
        let df = diff(d.path(), &t1, &t2).await.unwrap();
        assert!(df.contains("-um") && df.contains("+dois") && df.contains("+++ b/página.txt"));
        assert_eq!(git(d.path(), None, &["ls-files"]).await.unwrap(), "");
    }

    #[tokio::test]
    async fn branches_changes_and_commit() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        init(&a).await.unwrap();
        let ident = |d: PathBuf| async move {
            git(&d, None, &["config", "user.name", "t"]).await.unwrap();
            git(&d, None, &["config", "user.email", "t@t"]).await.unwrap();
        };
        ident(a.clone()).await;
        let s = state(&a).await.unwrap();
        assert_eq!((s.local, s.changed, s.detached), (vec![s.branch], 0, false));

        std::fs::write(a.join("x"), "1\n").unwrap();
        assert_eq!(state(&a).await.unwrap().changed, 1);
        commit(&a, "-um").await.unwrap();
        assert!(commit(&a, "nada").await.unwrap_err().to_string().contains("não há alterações"));
        let main = branch(&a).await.unwrap().0;

        switch(&a, "nova", Target::New).await.unwrap();
        assert!(switch(&a, &main, Target::New).await.unwrap_err().to_string().contains("já existe"));
        std::fs::write(a.join("x"), "2\n").unwrap();
        commit(&a, "dois").await.unwrap();
        // Uma alteração em conflito impede a troca e continua no disco.
        std::fs::write(a.join("x"), "3\n").unwrap();
        assert!(switch(&a, &main, Target::Local).await.unwrap_err().to_string().contains("(x)"));
        assert_eq!(std::fs::read_to_string(a.join("x")).unwrap(), "3\n");

        for bad in ["-f", "a b", "", "a..b"] {
            assert!(switch(&a, bad, Target::New).await.is_err(), "{bad}");
        }

        git(t.path(), None, &["clone", "-q", a.to_str().unwrap(), "b"]).await.unwrap();
        fetch(&b).await.unwrap();
        let s = state(&b).await.unwrap();
        assert_eq!((s.branch.as_str(), s.remote), ("nova", vec![format!("origin/{main}")]));
        switch(&b, &format!("origin/{main}"), Target::Remote).await.unwrap();
        let s = state(&b).await.unwrap();
        assert_eq!((s.branch, s.remote.len(), s.has_remote), (main, 0, true));
    }
}
