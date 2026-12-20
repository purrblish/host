use std::{
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, ensure};

use crate::{
    meta::is_reserved,
    paths::append_safe_path,
    redirects::{self, Redirect},
};

use super::{
    deployment::Deployment,
    headers_manifest::{HeadersManifest, MANIFEST_FILE},
};

/// This is the filename for the optional "what needs to be deleted" file
/// which is an **optional** part of the upload archive
const DELETE_FILE: &str = "purrblish.delete.json";

pub(super) fn apply_tar(reader: impl Read, deployment: &mut Deployment) -> anyhow::Result<()> {
    for entry in tar::Archive::new(reader)
        .entries()
        .context("read tar entries")?
    {
        let mut entry = entry.context("read tar entry")?;

        let kind = entry.header().entry_type();
        ensure!(
            kind.is_file() || kind.is_dir(),
            "unsupported tar entry type {kind:?} (only regular files and directories allowed)"
        );

        let entry_path = entry.path().context("decode tar entry path")?.into_owned();
        let relative = append_safe_path(Path::new(""), &entry_path)
            .with_context(|| format!("unsafe tar path: {entry_path:?}"))?;

        // directories get auto-managed based on the file writes, so we only
        // need to unpack files.
        if kind.is_file() {
            // deliberately not using .unpack() here so that any additional
            // metadata like flags are just ignored. plus, we have to hash the
            // contents anyway, so manually writing stuff makes sense.
            apply_file(deployment, relative, &mut entry)?;
        }
    }
    Ok(())
}

/// Applies one uploaded file to the deployment. Most are content, but the
/// control files change the deployment instead of becoming part of it.
pub(super) fn apply_file(
    deployment: &mut Deployment,
    relative: PathBuf,
    contents: &mut impl Read,
) -> anyhow::Result<()> {
    let name = relative.file_name().unwrap_or_default();
    let control_file = [MANIFEST_FILE, DELETE_FILE, redirects::FILE_NAME]
        .into_iter()
        .find(|control_file| name == *control_file);

    if let Some(control_file) = control_file {
        ensure!(
            relative == Path::new(control_file),
            "{control_file} is only allowed at the root"
        );
        let mut json = Vec::new();
        contents.read_to_end(&mut json)?;
        return apply_control_file(deployment, control_file, &json)
            .with_context(|| format!("invalid {control_file}"));
    }

    ensure!(
        !is_reserved(&relative),
        "{} is a reserved file name",
        relative.display()
    );
    deployment
        .put_file(relative.clone(), contents)
        .with_context(|| format!("write {}", relative.display()))
}

fn apply_control_file(deployment: &mut Deployment, name: &str, json: &[u8]) -> anyhow::Result<()> {
    match name {
        MANIFEST_FILE => {
            let rules: HeadersManifest = serde_json::from_slice(json)?;
            rules.validate()?;
            deployment.set_headers(rules);
        }
        DELETE_FILE => {
            for path in serde_json::from_slice::<Vec<String>>(json)? {
                let relative = append_safe_path(Path::new(""), path.trim_start_matches('/'))
                    .with_context(|| format!("unsafe path {path:?}"))?;
                deployment
                    .delete(&relative)
                    .with_context(|| format!("delete {path}"))?;
            }
        }
        _ => {
            let rules: Vec<Redirect> = serde_json::from_slice(json)?;
            for rule in &rules {
                rule.validate()?;
            }
            deployment.set_redirects(rules);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::{TempDir, tempdir};

    use super::{super::deployment::DeployState, *};

    /// Deploys a tar archive of `(path, contents)` pairs into
    /// `<tempdir>/next`. Paths that end with `/` become directory entries.
    /// The paths are written into the headers raw, because the `tar` builder
    /// would refuse the unsafe ones that we want to test against.
    fn extract(entries: &[(&str, &[u8])]) -> (TempDir, anyhow::Result<()>) {
        let mut tar = tar::Builder::new(Vec::new());
        for (path, contents) in entries {
            let mut header = tar::Header::new_ustar();
            header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
            header.set_mode(0o644);
            header.set_size(contents.len() as u64);
            if path.ends_with('/') {
                header.set_entry_type(tar::EntryType::Directory);
            }
            header.set_cksum();
            tar.append(&header, *contents).unwrap();
        }
        let archive = tar.into_inner().unwrap();

        let dir = tempdir().unwrap();
        let mut deployment =
            Deployment::stage(&dir.path().join("next"), DeployState::default()).unwrap();
        let result = apply_tar(archive.as_slice(), &mut deployment);
        deployment.finish("test".into()).unwrap();
        (dir, result)
    }

    fn extract_err(entries: &[(&str, &[u8])]) -> String {
        format!("{:#}", extract(entries).1.unwrap_err())
    }

    #[test]
    fn extract_applies_delete_list() {
        let (dir, result) = extract(&[
            ("a.txt", b"a"),
            ("sub/", b""),
            ("sub/b.txt", b"b"),
            ("c.txt", b"c"),
            (
                "purrblish.delete.json",
                br#"["a.txt", "/sub/b.txt", "never-existed.txt"]"#,
            ),
        ]);
        result.unwrap();
        let dest = dir.path().join("next");

        assert!(!dest.join("a.txt").exists());
        assert!(!dest.join("sub").exists());
        assert!(dest.join("c.txt").exists());
        assert!(!dest.join("purrblish.delete.json").exists());
    }

    #[test]
    fn extract_rejects_unsafe_paths() {
        for path in ["../escape.txt", "/etc/passwd"] {
            let (dir, result) = extract(&[(path, b"pwn")]);
            let err = result.unwrap_err().to_string();
            assert!(err.contains("unsafe tar path"), "{err}");
            assert!(!dir.path().join("escape.txt").exists());
        }

        let err = extract_err(&[("purrblish.delete.json", br#"["../../etc/passwd"]"#)]);
        assert!(err.contains("unsafe path"), "{err}");
    }

    #[test]
    fn extract_rejects_control_files_outside_the_root() {
        let err = extract_err(&[("nested/purrblish.headers.json", b"{}")]);
        assert!(err.contains("only allowed at the root"), "{err}");
    }
}
