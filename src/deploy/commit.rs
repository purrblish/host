use std::{
    collections::{BTreeSet, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use rand::RngExt;
use tracing::warn;

use crate::{
    error::RequestError,
    meta::{PURRMETA_EXTENSION, STATE_FILE, is_reserved},
    redirects,
    settings::LIVE_DIR,
};

use super::deployment::DeployState;

/// Name prefix of the directory the changes of a deploy are staged in.
const STAGING_PREFIX: &str = "next-";

/// Name prefix a staging directory gets once its deploy is complete and on
/// its way into `live`. From then on, the deploy can only go forward.
const COMMIT_PREFIX: &str = "commit-";

/// To keep track of the ongoing deployments. The whole deployment workflow
/// is relatively safe overall, but if more than one deployment to the same
/// site happens at the same time... well... let's just make sure that doesn't
/// happen. :)
///
/// A site is locked for as long as its `DeployLock` lives. Drop it when you're
/// done deploying.
pub(super) struct DeployLock {
    host_root: PathBuf,
}

/// The directories of the sites that are being deployed to right now. It is
/// the directory that must not be shared, so the list is one for the whole
/// process, whatever is deploying to it.
/// This is global state, and I'm sure some super-smart GenAI reviewer will
/// shame me for it - but the filesystem is global state, too. We could use
/// a lockfile in the directory itself, but that's fragile in case we ever
/// crash. No process outside of us should be touching the directories, so we
/// can keep this state internal.
static DEPLOYING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

impl DeployLock {
    pub(super) fn acquire(host_root: &Path) -> Result<Self, RequestError> {
        if !DEPLOYING.lock().unwrap().insert(host_root.to_owned()) {
            return Err(RequestError::Conflict(
                "another deploy for this site is in progress",
            ));
        }
        Ok(Self {
            host_root: host_root.to_owned(),
        })
    }
}

impl Drop for DeployLock {
    fn drop(&mut self) {
        DEPLOYING.lock().unwrap().remove(&self.host_root);
    }
}

/// The directory to stage the deploy with the given revision in. As a
/// sibling of `live`, its files can be renamed into it.
pub(super) fn staging_dir(host_root: &Path, revision: &str) -> PathBuf {
    host_root.join(format!("{STAGING_PREFIX}{revision}"))
}

/// Deals with what aborted or crashed deploys left in a site's directory:
/// an unfinished commit is finished, anything else is removed. Must only run
/// while holding the site's [`DeployLock`], which is what makes every
/// directory of a deploy in there a leftover.
pub(super) fn recover(host_root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(host_root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(STAGING_PREFIX) {
            fs::remove_dir_all(entry.path())?;
        } else if name.starts_with(COMMIT_PREFIX) {
            warn!("finishing the commit of {}", entry.path().display());
            apply(&entry.path(), &host_root.join(LIVE_DIR))?;
        }
    }
    Ok(())
}

/// Makes the deploy staged for `revision` live.
pub(super) fn commit(host_root: &Path, revision: &str) -> io::Result<()> {
    let committing = host_root.join(format!("{COMMIT_PREFIX}{revision}"));
    fs::rename(staging_dir(host_root, revision), &committing)?;
    apply(&committing, &host_root.join(LIVE_DIR))
}

/// Moves what is `staged` into `live`, file by file, and deletes what the
/// staged state no longer lists. Everything in here can be done again
/// after a crash, at any point: what was moved is not staged anymore, and
/// the state in `live` is the old one until the very end.
fn apply(staged: &Path, live: &Path) -> io::Result<()> {
    let Some(new) = DeployState::load(staged)? else {
        // all that was left to do
        return fs::remove_dir_all(staged);
    };
    let Some(old) = DeployState::load(live)? else {
        // not a tree of ours, so there is nothing to merge into.
        if live.exists() {
            fs::remove_dir_all(live)?;
        }
        return fs::rename(staged, live);
    };

    // a file that turns into a directory, or the other way around, has to
    // make room first. the rest stays for as long as the old pages do.
    let (in_the_way, gone): (Vec<_>, Vec<_>) = old
        .files
        .keys()
        .filter(|path| !new.files.contains_key(*path))
        .partition(|path| new.has_file_above(path) || new.has_files_below(path));
    for path in in_the_way {
        remove(live, path)?;
    }

    let mut files = Vec::new();
    list_files(staged, Path::new(""), &mut files)?;
    files.retain(|path| path != Path::new(STATE_FILE));
    // - a new file never gets served without its headers, so its sidecar
    //   goes first.
    // - the sidecar of a file that changes goes after it, variants
    //   included. new contents with the old `ETag` sort themselves out with
    //   the next revalidation, old contents with the new one would stick.
    files.sort_by_cached_key(|path| {
        if !is_reserved(path) {
            return 1;
        }
        let is_sidecar = path
            .extension()
            .is_some_and(|ext| ext == PURRMETA_EXTENSION);
        let is_new = !old.files.contains_key(&path.with_extension(""));
        if is_sidecar && is_new { 0 } else { 2 }
    });

    let mut dirs = HashSet::new();
    for path in &files {
        let target = live.join(path);
        if let Some(dir) = target.parent()
            && dirs.insert(dir.to_owned())
        {
            fs::create_dir_all(dir)?;
        }
        fs::rename(staged.join(path), target)?;
    }

    if new.redirects.is_empty() {
        remove_file_if_there(&live.join(redirects::FILE_NAME))?;
    }
    for path in gone {
        remove(live, path)?;
    }

    fs::rename(staged.join(STATE_FILE), live.join(STATE_FILE))?;
    fs::remove_dir_all(staged)
}

/// Deletes a file from `live`, with its sidecar and the directories that
/// are empty without it.
fn remove(live: &Path, relative: &Path) -> io::Result<()> {
    let path = live.join(relative);
    remove_file_if_there(&path)?;
    remove_file_if_there(&path.with_added_extension(PURRMETA_EXTENSION))?;

    // `remove_dir` refuses to delete directories that are not empty.
    for dir in path.ancestors().skip(1) {
        if dir == live || fs::remove_dir(dir).is_err() {
            break;
        }
    }
    Ok(())
}

/// When a commit is repeated, the file can be gone already, and its path
/// can have become a directory or lead through what is a file now.
fn remove_file_if_there(path: &Path) -> io::Result<()> {
    if path.is_file() {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn list_files(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(root.join(dir))? {
        let entry = entry?;
        let path = dir.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            list_files(root, &path, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}

/// `<unix_millis>-<random_hex>` just for good measure.
pub(super) fn unique_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let random = rand::rng().random::<u32>();
    format!("{millis}-{random:08x}")
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::{super::deployment::Deployment, *};

    #[test]
    fn an_interrupted_commit_is_finished() {
        let site = tempdir().unwrap();
        let live = site.path().join(LIVE_DIR);
        let stage = |revision: &str, base: DeployState, files: &[(&str, &str)], gone: &[&str]| {
            let staging = staging_dir(site.path(), revision);
            let mut deployment = Deployment::stage(&staging, base).unwrap();
            for path in gone {
                assert!(deployment.delete(Path::new(path)).unwrap());
            }
            for (path, contents) in files {
                let mut contents = contents.as_bytes();
                deployment.put_file(path.into(), &mut contents).unwrap();
            }
            deployment.finish(revision.into()).unwrap();
            staging
        };

        let v1 = [
            ("index.html", "v1"),
            ("docs", "file"),
            ("old/gone.txt", "gone"),
        ];
        stage("1", DeployState::default(), &v1, &[]);
        commit(site.path(), "1").unwrap();

        let base = DeployState::load(&live).unwrap().unwrap();
        let v2 = [("index.html", "v2"), ("docs/index.html", "dir")];
        let staging = stage("2", base, &v2, &["docs", "old/gone.txt"]);

        // the server died after making room for `docs/` and moving the
        // first file.
        let committing = site.path().join("commit-2");
        fs::rename(staging, &committing).unwrap();
        remove(&live, Path::new("docs")).unwrap();
        fs::rename(committing.join("index.html"), live.join("index.html")).unwrap();

        recover(site.path()).unwrap();

        assert_eq!(fs::read(live.join("index.html")).unwrap(), b"v2");
        let sidecar = fs::read_to_string(live.join("index.html.purrmeta")).unwrap();
        assert!(sidecar.contains(&blake3::hash(b"v2").to_hex().to_string()));
        assert_eq!(fs::read(live.join("docs/index.html")).unwrap(), b"dir");
        assert!(!live.join("old").exists());
        assert_eq!(DeployState::load(&live).unwrap().unwrap().revision, "2");
        assert_eq!(fs::read_dir(site.path()).unwrap().count(), 1);
    }

    #[test]
    fn only_one_deploy_per_host_at_a_time() {
        let a = Path::new("/srv/lock-test/a.example.com");
        let b = Path::new("/srv/lock-test/b.example.com");

        let lock = DeployLock::acquire(a).unwrap();
        assert!(DeployLock::acquire(a).is_err());
        assert!(DeployLock::acquire(b).is_ok());

        drop(lock);
        assert!(DeployLock::acquire(a).is_ok());
    }
}
