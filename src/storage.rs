use anyhow::{Context, Result, ensure};
use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

fn directory(runtime: bool) -> Result<PathBuf> {
    let base = runtime
        .then(|| env::var_os("XDG_RUNTIME_DIR"))
        .flatten()
        .or_else(|| env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::home_dir().map(|p| p.join(".cache")))
        .context("no cache directory")?;
    let path = base.join("vq");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)?;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "{} must be a private directory",
        path.display()
    );
    Ok(path)
}

fn key(value: impl Hash) -> String {
    let mut hash = DefaultHasher::new();
    value.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

pub fn socket(host: &str) -> Result<PathBuf> {
    let path = directory(true)?.join(format!("{}-%C", key(host)));
    ensure!(
        path.as_os_str().len() + 38 + 18 < 108,
        "SSH control path too long"
    );
    Ok(path)
}

pub fn cache(host: &str, command: &str) -> Result<PathBuf> {
    Ok(directory(false)?.join(format!("{}.snapshot", key((host, command)))))
}

pub fn load(path: &Path, ttl: u64) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let age = file.metadata().ok()?.modified().ok()?.elapsed().ok()?;
    if age >= Duration::from_secs(ttl) {
        return None;
    }
    std::io::read_to_string(file).ok()
}

pub fn store(path: &Path, data: &str) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("missing cache parent")?)?;
    temp.write_all(data.as_bytes())?;
    temp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expiry_and_atomic_replacement() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("entry");
        store(&path, "one").unwrap();
        store(&path, "two").unwrap();
        assert_eq!(load(&path, 10).as_deref(), Some("two"));
        assert_eq!(load(&path, 0), None);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}
