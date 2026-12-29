use std::{
    cell::RefCell,
    io::{PipeWriter, Write},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use crate::cook::fs;
use pkg::{
    PackageName, RepoManager, Repository,
    callback::{Callback, PlainCallback, SilentCallback},
    net_backend::{CurlBackend, DownloadBackend, DownloadBackendWriter},
};

// TODO: This is a workaround, but as long as whole
// fetch operation is in single thread, this is ok
thread_local! {
static BINARY_REPO: RefCell<Option<(BinarySource, Repository)>> = const { RefCell::new(None) };
}

fn load_cached_repo(path: &Path, offline: bool) -> Option<Repository> {
    let metadata = std::fs::metadata(path).ok()?;

    if !offline {
        let stale_time = std::time::SystemTime::now().checked_sub(Duration::from_secs(8 * 3600))?;
        if metadata.modified().ok()? < stale_time {
            // Keep the old copy usable offline if refresh fails.
            return None;
        }
    }

    let toml_str = std::fs::read_to_string(path).ok()?;
    Repository::from_toml(&toml_str).ok()
}

/// A directory uses the same public key, target index and packages as
/// the server. Missing files must never fall back to a different server.
#[derive(Clone)]
pub enum BinarySource {
    Server(RepoManager),
    Local(PathBuf),
}

impl BinarySource {
    fn public_key(&self) -> PathBuf {
        match self {
            Self::Local(dir) => dir.join("id_ed25519.pub.toml"),
            Self::Server(repo) => {
                PathBuf::from("build/remotes").join(format!("pub_key_{}.toml", repo.remotes[0]))
            }
        }
    }

    pub fn fetch(&self, name: &str, len: Option<u64>, dest: &Path) -> crate::Result<()> {
        match self {
            Self::Local(dir) => {
                let source = dir.join(redoxer::target()).join(name);
                std::fs::copy(&source, dest).map_err(crate::wrap_io_err!(
                    source,
                    dest,
                    "Copying package"
                ))?;
            }
            Self::Server(repo) => {
                let file = std::fs::File::create(dest)
                    .map_err(crate::wrap_io_err!(dest, "Creating file"))?;
                let mut writer = DownloadBackendWriter::ToFile(file);
                repo.download(name, len, None, &mut writer)?;
            }
        }
        Ok(())
    }

    /// Check the signed package header against the selected index before
    /// committing a new download to the recipe cache. Extraction checks
    /// the contents of the archive as usual.
    pub fn verify(&self, path: &Path, expected: &str) -> crate::Result<()> {
        use pkgar_core::PackageSrc;
        let key = pkgar_keys::PublicKeyFile::open(self.public_key())?.pkey;
        let file = pkgar::PackageFile::new(path, &key)?;
        let actual = blake3::Hash::from_bytes(file.header().blake3);
        if actual.to_hex().as_str() != expected {
            crate::bail_other_err!("Package {path:?} does not match the binary repository");
        }
        Ok(())
    }
}

fn init_binary_repo() -> crate::Result<(BinarySource, Repository)> {
    let target = redoxer::target();
    if let Some(dir) = std::env::var_os("COOKBOOK_BINARY_REPO").filter(|d| !d.is_empty()) {
        let dir = PathBuf::from(dir);
        let index = Repository::from_file(dir.join(target).join("repo.toml"))?;
        let source = BinarySource::Local(dir);
        pkgar_keys::PublicKeyFile::open(source.public_key())?;
        return Ok((source, index));
    }

    let callback = Rc::new(RefCell::new(SilentCallback::new()));
    let download_backend = CurlBackend::new().expect("Curl not found");
    let mut repo = RepoManager::new(callback, Box::new(download_backend));
    let remote_source = crate::config::translate_mirror(crate::REMOTE_PKG_SOURCE);
    repo.add_remote(&remote_source, target)
        .expect("Unable to add remote");

    let repo_path = PathBuf::from("build/remotes");
    repo.set_download_path(repo_path.clone());
    let offline = crate::config::get_config().cook.offline;
    if offline
        && !repo_path
            .join(format!("pub_key_{}.toml", repo.remotes[0]))
            .is_file()
    {
        eprintln!(
            "Missing cached repository public key for {}",
            repo.remotes[0]
        );
        return Ok((BinarySource::Server(repo), Repository::default()));
    }
    repo.sync_keys().expect("Unable to sync keys");

    let cache = repo_path.join(format!("repo_{}_{target}.toml", repo.remotes[0]));
    let repo_toml = load_cached_repo(&cache, offline).unwrap_or_else(|| {
        if offline {
            eprintln!("Missing or invalid cached repository {}", cache.display());
            return Repository::default();
        }
        download_repo(&repo, &cache)
            .map_err(|e| {
                eprintln!(
                    "Unable to load server repo.toml, all recipes will build from source: {e}"
                );
                e
            })
            .unwrap_or_default()
    });
    // reset here to not clobber pty
    repo.callback = Rc::new(RefCell::new(PlainCallback::new()));
    Ok((BinarySource::Server(repo), repo_toml))
}

fn download_repo(repo: &RepoManager, cache: &Path) -> crate::Result<Repository> {
    let (toml_str, _) = repo.get_package_toml(&PackageName::new("repo").unwrap())?;
    let repo = Repository::from_toml(&toml_str)?;
    save_cached_repo(cache, &repo)?;
    Ok(repo)
}

fn save_cached_repo(cache: &Path, repo: &Repository) -> crate::Result<()> {
    let tmp = cache.with_added_extension(format!(
        "{}-{:?}.tmp",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::serialize_and_write(&tmp, repo)?;
    fs::rename(&tmp, cache)
}

#[cfg(test)]
#[test]
fn cache_round_trip_and_offline_expiry() {
    let path = std::env::temp_dir().join(format!("repo-test-{}.toml", std::process::id()));
    let index = Repository {
        build_id: "cached".to_string(),
        ..Repository::default()
    };
    save_cached_repo(&path, &index).unwrap();
    assert_eq!(load_cached_repo(&path, false).as_ref(), Some(&index));
    let file = std::fs::File::open(&path).unwrap();
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(9 * 3600))
        .unwrap();
    assert_eq!(load_cached_repo(&path, false), None);
    assert_eq!(load_cached_repo(&path, true), Some(index));
    std::fs::write(&path, "bad = [").unwrap();
    assert_eq!(load_cached_repo(&path, true), None);
    std::fs::remove_file(path).unwrap();
}

fn with_binary_repo<T>(f: impl FnOnce(&BinarySource, &Repository) -> T) -> crate::Result<T> {
    BINARY_REPO.with(|cell| {
        let mut opt = cell.borrow_mut();
        if opt.is_none() {
            *opt = Some(init_binary_repo()?);
        }
        let (source, index) = opt.as_ref().unwrap();
        Ok(f(source, index))
    })
}

pub fn get_binary_repo() -> crate::Result<(BinarySource, Repository)> {
    with_binary_repo(|source, index| (source.clone(), index.clone()))
}

pub fn get_binary_pubkey() -> crate::Result<PathBuf> {
    with_binary_repo(|source, _| source.public_key())
}

pub struct PlainPtyCallback {
    size: u64,
    unknown_size: bool,
    pos: u64,
    fetch_processed: usize,
    fetch_total: usize,
    interactive: bool,
    download_file: Option<String>,
    pty: PipeWriter,
}

impl PlainPtyCallback {
    pub fn new(pty: PipeWriter) -> Self {
        Self {
            size: 0,
            unknown_size: false,
            pos: 0,
            fetch_processed: 0,
            fetch_total: 0,
            interactive: false,
            download_file: None,
            pty,
        }
    }

    /// Set if user require to agree on terminal
    pub fn set_interactive(&mut self, enabled: bool) {
        self.interactive = enabled;
    }

    fn flush(&self) {
        let _ = std::io::stderr().flush();
    }

    pub fn format_size(bytes: u64) -> String {
        if bytes == 0 {
            return "0 B".to_string();
        }
        const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
        let i = (bytes as f64).log(1024.0).floor() as usize;
        let size = bytes as f64 / 1024.0_f64.powi(i as i32);
        format!("{:.2} {}", size, UNITS[i])
    }

    fn downloading_str(&self) -> &'static str {
        "Downloading"
    }
}

const RESET_LINE: &str = "\r\x1b[2K";

impl Callback for PlainPtyCallback {
    fn fetch_start(&mut self, initial_count: usize) {
        self.fetch_total = 0;
        self.fetch_processed = 0;
        self.fetch_package_increment(0, initial_count);
    }

    fn fetch_package_name(&mut self, pkg_name: &PackageName) {
        // resuming after fetch_package_increment
        let _ = write!(&self.pty, " {}", pkg_name.as_str());
        self.flush();
    }

    fn fetch_package_increment(&mut self, added_processed: usize, added_count: usize) {
        self.fetch_processed += added_processed;
        self.fetch_total += added_count;

        let _ = write!(
            &self.pty,
            "{RESET_LINE}Fetching: [{}/{}]",
            self.fetch_processed, self.fetch_total
        );
        self.flush();
    }

    fn fetch_end(&mut self) {
        if self.fetch_processed == self.fetch_total {
            let _ = writeln!(&self.pty, "{RESET_LINE}Fetch complete.");
        } else {
            let _ = writeln!(&self.pty, "{RESET_LINE}Fetch incomplete.");
        }
    }

    fn download_start(&mut self, length: u64, file: &str) {
        self.size = length;
        self.unknown_size = length == 0;
        self.pos = 0;
        if !self.unknown_size {
            let _ = write!(&self.pty, "{RESET_LINE}{} {file}", self.downloading_str());
            self.download_file = Some(file.to_string());
            self.flush();
        }
    }

    fn download_increment(&mut self, downloaded: u64) {
        self.pos += downloaded;
        if self.unknown_size {
            self.size += downloaded;
        }
        if self.unknown_size {
            return;
        }

        // keep using MB for consistency
        let pos_mb = self.pos as f64 / 1_048_576.0;
        let size_mb = self.size as f64 / 1_048_576.0;
        let file_name = self.download_file.as_deref().unwrap_or("");
        let _ = write!(
            &self.pty,
            "{RESET_LINE}{} {} [{:.2} MB / {:.2} MB]",
            self.downloading_str(),
            file_name,
            pos_mb,
            size_mb
        );
        self.flush();
    }

    fn download_end(&mut self) {
        if !self.unknown_size {
            let _ = writeln!(&self.pty);
            self.download_file = None;
        }
    }
}
