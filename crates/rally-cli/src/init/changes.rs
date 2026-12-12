// SPDX-License-Identifier: Apache-2.0
//! Plan before writing. Undo records never contain executable instructions.
use super::{IGNORE_FILENAME, MANIFEST_FILENAME, POINTER_DOC_TARGETS, atomic_write};
use crate::error::{RallyError, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

#[derive(Default, Serialize, Deserialize)]
struct Edit {
    target: PathBuf,
    before: Option<String>,
    after: String,
}
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Edits(Vec<Edit>);

fn targets(repo: &Path, tree: &Path) -> Vec<PathBuf> {
    let dir = repo.join(".rally");
    let mut paths = vec![dir.join(MANIFEST_FILENAME), dir.join(IGNORE_FILENAME)];
    paths.extend(POINTER_DOC_TARGETS.iter().map(|p| tree.join(p)));
    paths
}
pub(super) fn validate_targets(repo: &Path, tree: &Path) -> Result<()> {
    if repo.join(".rally").is_symlink() {
        return Err(RallyError::Message(
            "Cannot initialize a symlinked .rally directory".into(),
        ));
    }
    for path in targets(repo, tree) {
        if path.is_symlink() || (path.exists() && !path.is_file()) {
            return Err(RallyError::Message(format!(
                "Expected a regular file at {}",
                path.display()
            )));
        }
    }
    Ok(())
}
pub(super) fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(RallyError::io(format!("read {}", path.display()))(e)),
    }
}
fn external(path: &Path, repo: &Path, tree: &Path) -> Result<()> {
    let dir = path
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .ok_or_else(|| RallyError::Message("Use an existing backup directory".into()))?;
    if !path.is_absolute() || path.is_symlink() || dir.starts_with(repo) || dir.starts_with(tree) {
        return Err(RallyError::Message(
            "Choose an absolute undo file outside the repository and checkout".into(),
        ));
    }
    Ok(())
}
impl Edits {
    pub(super) fn add(&mut self, target: &Path, before: Option<String>, after: &str) {
        self.0.push(Edit {
            target: target.into(),
            before,
            after: after.into(),
        });
    }
    pub(super) fn apply(&self, repo: &Path, tree: &Path, backup: Option<&Path>) -> Result<()> {
        if let Some(file) = backup {
            external(file, repo, tree)?;
            let bytes = serde_json::to_vec(&(
                "rally.undo.v1",
                repo,
                tree,
                !repo.join(".rally").exists(),
                self,
            ))
            .map_err(RallyError::json("encode undo record"))?;
            let mut opts = fs::OpenOptions::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut out = opts
                .create_new(true)
                .write(true)
                .open(file)
                .map_err(RallyError::io("create a new undo file"))?;
            out.write_all(&bytes)
                .and_then(|()| out.sync_all())
                .map_err(RallyError::io("save undo file"))?;
        }
        for edit in &self.0 {
            if read_optional(&edit.target)? != edit.before {
                return Err(changed(&edit.target));
            }
            atomic_write(&edit.target, &edit.after)?;
        }
        Ok(())
    }
}
fn changed(path: &Path) -> RallyError {
    RallyError::Message(format!(
        "{} changed since setup. Preserve your edits and review the undo file.",
        path.display()
    ))
}
pub(crate) fn restore(repo: &Path, tree: &Path, file: &Path, preview: bool) -> Result<usize> {
    external(file, repo, tree)?;
    validate_targets(repo, tree)?;
    let raw = fs::read(file).map_err(RallyError::io("read undo file"))?;
    let (version, root, checkout, created_room, edits): (String, PathBuf, PathBuf, bool, Edits) =
        serde_json::from_slice(&raw).map_err(RallyError::json("decode undo file"))?;
    if version != "rally.undo.v1" || root != repo || checkout != tree {
        return Err(RallyError::Message(
            "Undo file belongs to another repository, checkout or version".into(),
        ));
    }
    let mut allowed = targets(repo, tree);
    let mut pending = Vec::new();
    for edit in edits.0 {
        let Some(i) = allowed
            .iter()
            .position(|p| p.as_os_str() == edit.target.as_os_str())
        else {
            return Err(RallyError::Message(
                "Invalid or duplicate undo target".into(),
            ));
        };
        allowed.swap_remove(i);
        let current = read_optional(&edit.target)?;
        if current == edit.before {
            continue;
        }
        if current.as_ref() != Some(&edit.after) {
            return Err(changed(&edit.target));
        }
        pending.push(edit);
    }
    if !preview {
        for edit in &pending {
            if read_optional(&edit.target)?.as_ref() != Some(&edit.after) {
                return Err(changed(&edit.target));
            }
            if let Some(body) = &edit.before {
                atomic_write(&edit.target, body)?;
            } else {
                fs::remove_file(&edit.target)
                    .map_err(RallyError::io("remove generated setup file"))?;
            }
        }
    }
    if !preview && created_room && !pending.is_empty() {
        // Never remove a room that acquired history, settings or concurrent work.
        if let Err(e) = fs::remove_dir(repo.join(".rally"))
            && !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty)
        {
            return Err(RallyError::io("remove empty setup directory")(e));
        }
    }
    Ok(pending.len())
}
