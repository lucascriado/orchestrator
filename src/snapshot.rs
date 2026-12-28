//! Fotografa a pasta de trabalho como uma árvore git, usando um índice
//! temporário. Inclui arquivos novos e não toca no índice nem nos commits da pessoa.
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::process::Command;

async fn git(dir: &Path, index: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(args).stdin(std::process::Stdio::null());
    // Mensagens em inglês, para reconhecer "not a git repository".
    c.env("LC_ALL", "C");
    if let Some(i) = index {
        c.env("GIT_INDEX_FILE", i);
    }
    let out = c.output().await.context("não consegui executar o git")?;
    if !out.status.success() {
        bail!("git {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim());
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
    git(dir, None, &["diff", "--no-ext-diff", "--no-color", "--find-renames", from, to]).await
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
        let t2 = take(d.path()).await.unwrap();
        let df = diff(d.path(), &t1, &t2).await.unwrap();
        assert!(df.contains("-um") && df.contains("+dois"));
        assert_eq!(git(d.path(), None, &["ls-files"]).await.unwrap(), "");
    }
}
