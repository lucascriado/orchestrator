//! Imagens anexadas. A pessoa envia o arquivo, recebe um id e o cita no texto como
//! `<@anexo1>`; ao criar a tarefa, o arquivo passa para a pasta dela.
use crate::model::Attachment;
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const MAX_BYTES: usize = 10 * 1024 * 1024;

#[derive(Deserialize)]
pub struct NewAttachment {
    /// `anexo1`, como aparece no texto.
    pub token: String,
    /// O id devolvido no envio.
    pub id: String,
}

/// Nomes `anexo1`, `anexo2`… são reservados para as imagens.
pub fn is_token(s: &str) -> bool {
    s.strip_prefix("anexo").is_some_and(|n| n.parse::<u16>().is_ok_and(|v| v > 0 && v.to_string() == n))
}

/// O tipo vem do conteúdo, nunca do nome do arquivo.
fn kind(b: &[u8]) -> Option<&'static str> {
    match b {
        [0x89, b'P', b'N', b'G', ..] => Some("png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("jpg"),
        [b'G', b'I', b'F', b'8', ..] => Some("gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("webp"),
        _ => None,
    }
}

pub fn mime(file: &str) -> &'static str {
    match file.rsplit('.').next() {
        Some("png") => "image/png",
        Some("jpg") => "image/jpeg",
        Some("gif") => "image/gif",
        _ => "image/webp",
    }
}

pub fn upload(dir: &Path, id: &str, bytes: &[u8]) -> Result<String, String> {
    let ext = kind(bytes).ok_or("só dá para anexar imagens PNG, JPG, GIF ou WebP")?;
    let name = format!("{id}.{ext}");
    std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::write(dir.join(&name), bytes))
        .map_err(|e| format!("não consegui guardar a imagem: {e}"))?;
    Ok(name)
}

/// Move os envios para a tarefa. Confere tudo antes de mover qualquer um.
pub fn claim(uploads: &Path, dest: &Path, have: &[Attachment], new: &[NewAttachment]) -> Result<Vec<Attachment>, String> {
    let mut plan: Vec<(PathBuf, Attachment)> = vec![];
    for n in new {
        let taken = |a: &Attachment| a.token == n.token;
        if !is_token(&n.token) || have.iter().any(taken) || plan.iter().any(|(_, a)| taken(a)) {
            return Err(format!("anexo inválido ou repetido: {}", n.token));
        }
        // O id vira nome de arquivo.
        let (stem, ext) = n.id.split_once('.').unwrap_or_default();
        let safe = !stem.is_empty() && stem.chars().all(|c| c.is_ascii_alphanumeric()) && ["png", "jpg", "gif", "webp"].contains(&ext);
        let from = uploads.join(&n.id);
        if !safe || !from.is_file() {
            return Err(format!("a imagem <@{}> não está mais aqui; anexe de novo", n.token));
        }
        plan.push((from, Attachment { token: n.token.clone(), file: format!("{}.{ext}", n.token) }));
    }
    if !plan.is_empty() {
        std::fs::create_dir_all(dest).map_err(|e| format!("não consegui guardar as imagens: {e}"))?;
    }
    for (from, a) in &plan {
        std::fs::rename(from, dest.join(&a.file)).map_err(|e| format!("não consegui guardar <@{}>: {e}", a.token))?;
    }
    Ok(plan.into_iter().map(|(_, a)| a).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens() {
        assert!(is_token("anexo1") && is_token("anexo12"));
        for bad in ["anexo", "anexo0", "anexo01", "anexo+1", "anexo1/..", "outro1"] {
            assert!(!is_token(bad), "{bad}");
        }
    }

    #[test]
    fn upload_then_claim() {
        let d = tempfile::tempdir().unwrap();
        let (up, dest) = (d.path().join("up"), d.path().join("t"));
        assert!(upload(&up, "u1", b"<svg onload=x>").is_err());
        let id = upload(&up, "u1", b"\x89PNG....").unwrap();
        let new = |token: &str, id: &str| NewAttachment { token: token.into(), id: id.into() };
        assert!(claim(&up, &dest, &[], &[new("anexo1", "../state.json")]).is_err());
        // Um inválido no meio não consome os outros.
        assert!(claim(&up, &dest, &[], &[new("anexo1", &id), new("anexo2", "u9.png")]).is_err());
        let got = claim(&up, &dest, &[], &[new("anexo1", &id)]).unwrap();
        assert!(dest.join("anexo1.png").exists() && got[0].file == "anexo1.png");
        assert!(claim(&up, &dest, &got, &[new("anexo1", &id)]).is_err());
    }
}
