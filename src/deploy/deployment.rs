use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    ops::Bound,
    path::{Path, PathBuf},
};

use chrono::{DateTime, SubsecRound, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    content_type::content_type_for_extension,
    meta::{ENCODINGS, PURRMETA_EXTENSION, PurrMeta, STATE_FILE},
    redirects::{self, Redirect},
};

use super::headers_manifest::HeadersManifest;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct DeployState {
    pub revision: String,
    pub headers: HeadersManifest,
    #[serde(default)]
    pub redirects: Vec<Redirect>,
    pub files: BTreeMap<PathBuf, FileState>,
}

impl DeployState {
    /// The state of the tree in `dir`, if it has one.
    pub(super) fn load(dir: &Path) -> io::Result<Option<Self>> {
        match fs::read(dir.join(STATE_FILE)) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Whether `dir` has files in it, which makes it a directory.
    pub(super) fn has_files_below(&self, dir: &Path) -> bool {
        // paths are ordered by their components, so what is inside of a
        // directory comes right after its own path.
        self.files
            .range::<Path, _>((Bound::Excluded(dir), Bound::Unbounded))
            .next()
            .is_some_and(|(path, _)| path.starts_with(dir))
    }

    /// Whether one of the directories `path` is in is a file.
    pub(super) fn has_file_above(&self, path: &Path) -> bool {
        path.ancestors()
            .skip(1)
            .any(|dir| self.files.contains_key(dir))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct FileState {
    pub hash: String,
    pub size: u64,
    pub modified: DateTime<Utc>,
}

/// The changes of one deploy, staged in a directory of their own: the files
/// it uploads, the sidecars it changes and the state the site will have.
pub(super) struct Deployment {
    dir: PathBuf,
    state: DeployState,
    stale_sidecars: BTreeSet<PathBuf>,
    copy_buf: Vec<u8>,
}

impl Deployment {
    /// Starts a deploy on top of the `base` state in the new directory `dir`.
    pub(super) fn stage(dir: &Path, base: DeployState) -> io::Result<Self> {
        fs::create_dir(dir)?;
        Ok(Self {
            dir: dir.to_owned(),
            state: base,
            stale_sidecars: BTreeSet::new(),
            copy_buf: vec![0; 64 * 1024],
        })
    }

    pub(super) fn put_file(
        &mut self,
        relative: PathBuf,
        contents: &mut impl Read,
    ) -> io::Result<()> {
        // the staging directory only has what was uploaded, so it can't
        // tell if the rest of the site is in the way.
        if self.state.has_file_above(&relative) || self.state.has_files_below(&relative) {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                "a file and a directory can't share a name",
            ));
        }

        // hash contents during write, so the file never has to be read again.
        // is this smart? not sure yet. :)
        let mut file = self.create(&relative)?;
        let mut hasher = blake3::Hasher::new();
        loop {
            let n = contents.read(&mut self.copy_buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&self.copy_buf[..n])?;
            hasher.update(&self.copy_buf[..n]);
        }

        let meta = file.metadata()?;
        self.mark_sidecar_stale(&relative);
        let file = FileState {
            hash: hasher.finalize().to_hex().to_string(),
            size: meta.len(),
            modified: DateTime::<Utc>::from(meta.modified()?).trunc_subsecs(0),
        };
        self.state.files.insert(relative, file);
        Ok(())
    }

    pub(super) fn delete(&mut self, relative: &Path) -> io::Result<bool> {
        if self.state.files.remove(relative).is_none() {
            return Ok(false);
        }

        // only staged if this very deploy uploaded it before. what is live
        // gets deleted by the commit.
        let staged = self.dir.join(relative);
        match fs::remove_file(&staged) {
            Err(err) if err.kind() != ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        // `remove_dir` refuses to delete directories that are not empty.
        for dir in staged.ancestors().skip(1) {
            if dir == self.dir || fs::remove_dir(dir).is_err() {
                break;
            }
        }

        self.mark_sidecar_stale(relative);
        Ok(true)
    }

    pub(super) fn set_headers(&mut self, headers: HeadersManifest) {
        self.state.headers = headers;
        self.stale_sidecars.extend(self.state.files.keys().cloned());
    }

    pub(super) fn set_redirects(&mut self, redirects: Vec<Redirect>) {
        self.state.redirects = redirects;
    }

    /// Stages the sidecars, the redirects and the state file.
    pub(super) fn finish(mut self, revision: String) -> io::Result<()> {
        for relative in &self.stale_sidecars {
            if let Some(file) = self.state.files.get(relative) {
                self.write_sidecar(relative, file)?;
            }
        }

        // the serving portion reads redirects from their own file instead of
        // the generic state file to save a bit of processing. however, this
        // file obviously shouldn't exist for deployments without redirects
        if !self.state.redirects.is_empty() {
            let json = serde_json::to_vec(&self.state.redirects)?;
            self.create(Path::new(redirects::FILE_NAME))?
                .write_all(&json)?;
        }

        self.state.revision = revision;
        let state = serde_json::to_vec(&self.state)?;
        self.create(Path::new(STATE_FILE))?.write_all(&state)
    }

    fn create(&self, relative: &Path) -> io::Result<File> {
        let path = self.dir.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        File::create(path)
    }

    fn mark_sidecar_stale(&mut self, relative: &Path) {
        // a precompressed variant is advertised in the sidecar of the file
        // it belongs to (`main.css.zst` in the one of `main.css`).
        let is_variant = relative
            .extension()
            .is_some_and(|ext| ENCODINGS.iter().any(|(_, variant)| ext == *variant));
        if is_variant {
            self.stale_sidecars.insert(relative.with_extension(""));
        }
        self.stale_sidecars.insert(relative.to_owned());
    }

    fn write_sidecar(&self, relative: &Path, file: &FileState) -> io::Result<()> {
        let mut headers = self.state.headers.headers_for(relative);

        // if the user did not specify a content type header, we need to try to
        // look up a matching one. however, the user-provided header should
        // always have precedence
        if !headers.contains_key("content-type") {
            if let Some(content_type) = relative
                .extension()
                .and_then(|ext| content_type_for_extension(ext.to_str()?))
            {
                headers.insert("content-type".to_owned(), content_type.to_owned());
            } else {
                // if we don't have a known content type for the file and the user doesn't
                // have one set in their headers manifest, let's force-set
                //   content-type: application/octet-stream
                //   x-content-type-options: nosniff
                //
                // this totally is non-standard behavior from a webserver. content-type is
                // technically a SHOULD, not a MUST. also, `nosniff` might be a bit rude to
                // some, but this might encourage users to set a proper content type if
                // they want. :)
                headers.insert(
                    "content-type".to_owned(),
                    "application/octet-stream".to_owned(),
                );
                headers.insert("x-content-type-options".to_owned(), "nosniff".to_owned());
            }
        }

        // without a `cache-control`, browsers guess how long a file stays
        // fresh from its age, and keep showing the old one after a deploy.
        // checking back with us every time is cheap, thanks to the etag. this
        // is also a non-standard behavior from my server, but I think users
        // will appreciate it.
        headers
            .entry("cache-control".to_owned())
            .or_insert_with(|| "public, max-age=0, must-revalidate".to_owned());

        // the cache validators are defaults as well: a rule of the user wins.
        headers
            .entry("etag".to_owned())
            .or_insert_with(|| format!("\"{}\"", file.hash));
        headers
            .entry("last-modified".to_owned())
            .or_insert_with(|| httpdate::fmt_http_date(file.modified.into()));

        let has_variant = |extension| {
            let variant = relative.with_added_extension(extension);
            self.state.files.contains_key(&variant)
        };

        let alternate_encodings: Vec<String> = ENCODINGS
            .iter()
            .filter(|(_, extension)| has_variant(extension))
            .map(|(coding, _)| coding.to_string())
            .collect();

        // which file gets sent depends on what the client accepts, and caches
        // need to know that. this one joins what the user has set, instead of
        // giving way to it.
        if !alternate_encodings.is_empty() {
            let vary = headers.entry("vary".to_owned()).or_default();
            let covered = vary.split(',').any(|field| {
                let field = field.trim();
                field == "*" || field.eq_ignore_ascii_case("accept-encoding")
            });
            if !covered {
                if !vary.is_empty() {
                    vary.push_str(", ");
                }
                vary.push_str("Accept-Encoding");
            }
        }

        let meta = PurrMeta {
            headers,
            alternate_encodings,
        };

        self.create(&relative.with_added_extension(PURRMETA_EXTENSION))?
            .write_all(&serde_json::to_vec(&meta)?)
    }
}

#[cfg(test)]
mod tests {
    use tempfile::{TempDir, tempdir};

    use super::*;

    fn read_meta(dir: &Path, file: &str) -> PurrMeta {
        let bytes = fs::read(dir.join(format!("{file}.purrmeta"))).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// A finished deployment of the given files in `<tempdir>/v1`.
    fn deployed(files: &[(&str, &[u8])]) -> (TempDir, PathBuf) {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("v1");
        let mut deployment = Deployment::stage(&dir, DeployState::default()).unwrap();
        for (path, mut contents) in files.iter().copied() {
            deployment.put_file(path.into(), &mut contents).unwrap();
        }
        deployment.finish("v1".into()).unwrap();
        (tmp, dir)
    }

    /// A deployment on top of `<tempdir>/v1`, staged in `<tempdir>/v2`.
    fn stage_v2(tmp: &TempDir) -> (Deployment, PathBuf) {
        let base = DeployState::load(&tmp.path().join("v1")).unwrap().unwrap();
        let v2 = tmp.path().join("v2");
        (Deployment::stage(&v2, base).unwrap(), v2)
    }

    #[test]
    fn a_file_and_a_directory_cannot_share_a_name() {
        let (tmp, _v1) = deployed(&[("docs/index.html", b"hi")]);
        let (mut next, _v2) = stage_v2(&tmp);
        let put = |next: &mut Deployment, path: &str| next.put_file(path.into(), &mut &b"x"[..]);

        assert!(put(&mut next, "docs").is_err());
        assert!(put(&mut next, "docs/index.html/deeper.txt").is_err());

        assert!(next.delete(Path::new("docs/index.html")).unwrap());
        put(&mut next, "docs").unwrap();
    }

    #[test]
    fn variants_update_the_sidecar_of_their_base_file() {
        let (tmp, v1) = deployed(&[("index.html", b"hi"), ("index.html.gz", b"gz")]);
        assert_eq!(read_meta(&v1, "index.html").alternate_encodings, ["gzip"]);

        let (mut next, v2) = stage_v2(&tmp);
        next.put_file("index.html.br".into(), &mut &b"br"[..])
            .unwrap();
        assert!(next.delete(Path::new("index.html.gz")).unwrap());
        next.finish("v2".into()).unwrap();

        let meta = read_meta(&v2, "index.html");
        assert_eq!(meta.alternate_encodings, ["br"]);
        assert_eq!(meta.headers["vary"], "Accept-Encoding");
        let old_meta = read_meta(&v1, "index.html");
        for validator in ["etag", "last-modified"] {
            assert_eq!(meta.headers[validator], old_meta.headers[validator]);
        }
    }

    #[test]
    fn sidecars_hold_the_cache_headers() {
        let (tmp, v1) = deployed(&[("index.html", b"hi"), ("index.html.gz", b"gz")]);
        let state = DeployState::load(&v1).unwrap().unwrap();
        let file = &state.files[Path::new("index.html")];

        let meta = read_meta(&v1, "index.html");
        assert_eq!(meta.headers["etag"], format!("\"{}\"", file.hash));
        assert_eq!(
            meta.headers["last-modified"],
            httpdate::fmt_http_date(file.modified.into())
        );
        assert_eq!(meta.headers["vary"], "Accept-Encoding");
        assert_eq!(
            meta.headers["cache-control"],
            "public, max-age=0, must-revalidate"
        );
        assert!(!read_meta(&v1, "index.html.gz").headers.contains_key("vary"));

        // rules win over the validators, and are joined by `Accept-Encoding`
        let (mut next, v2) = stage_v2(&tmp);
        let rules = r#"{ "index.html": {
            "ETag": "\"mine\"", "Vary": "Origin", "Cache-Control": "no-store"
        } }"#;
        next.set_headers(serde_json::from_str(rules).unwrap());
        next.finish("v2".into()).unwrap();

        let meta = read_meta(&v2, "index.html");
        assert_eq!(meta.headers["etag"], "\"mine\"");
        assert_eq!(meta.headers["vary"], "Origin, Accept-Encoding");
        assert_eq!(meta.headers["cache-control"], "no-store");
    }
}
