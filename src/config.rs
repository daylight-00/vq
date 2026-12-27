use anyhow::{Context, Result, ensure};
use indexmap::IndexMap;
use serde::Deserialize;
use std::{
    env, fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub type Hosts = IndexMap<String, Host>;
#[derive(Deserialize)]
pub struct Host {
    pub host: Option<String>,
    #[serde(default)]
    pub cpu_models: IndexMap<String, String>,
    #[serde(default)]
    pub gpu_models: IndexMap<String, String>,
    pub timeout: Option<std::num::NonZeroU32>,
    pub ssh_multiplex: Option<bool>,
    pub ssh_persist: Option<u32>,
    pub cache_ttl: Option<u64>,
    pub nvml: Option<bool>,
    pub storage_path: Option<String>,
    #[serde(flatten)]
    pub kind: Kind,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Kind {
    Slurm {
        #[serde(default)]
        exclude: Vec<String>,
        #[serde(default)]
        users: Vec<String>,
        #[serde(default)]
        fallback_nodes: IndexMap<String, String>,
        fallback_via: Option<String>,
        fallback_timeout: Option<std::num::NonZeroU32>,
    },
    Workstation {
        idle_memory_mib: Option<u64>,
        idle_util_pct: Option<u64>,
    },
}

pub fn path(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = explicit.or_else(|| {
        env::var_os("VQ_CONFIG")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }) {
        return Ok(p);
    }
    let dir = env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|d| d.join(".config")))
        .context("set --config PATH")?
        .join("vq");
    let legacy = dir.join("hosts.ini");
    let current = dir.join("config.toml");
    Ok(if legacy.exists() && !current.exists() {
        legacy
    } else {
        current
    })
}

pub fn init(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let sample = if is_ini(path) {
        "[desktop]\nkind = workstation\nhost = local\n"
    } else {
        include_str!("../example.toml")
    };
    file.write_all(sample.as_bytes())?;
    Ok(())
}

fn is_ini(path: &Path) -> bool {
    path.extension().is_some_and(|s| s == "ini")
}

fn legacy(input: &str) -> Result<Hosts> {
    let mut hosts = toml::Table::new();
    for (name, options) in &ini::Ini::load_from_str(input)? {
        let Some(name) = name else {
            ensure!(options.is_empty(), "missing section");
            continue;
        };
        let mut table = toml::Table::new();
        for (key, value) in options {
            let key = key.to_ascii_lowercase();
            let v = match key.as_str() {
                "cpu_models" | "gpu_models" => {
                    let mut map = toml::Table::new();
                    for pair in value.split('|') {
                        let (id, label) = pair.split_once(':').context("expected key:model")?;
                        ensure!(
                            map.insert(id.trim().to_string(), label.trim().into())
                                .is_none(),
                            "duplicate model mapping"
                        );
                    }
                    toml::Value::Table(map)
                }
                "fallback_nodes" => {
                    let mut nodes = toml::Table::new();
                    for pair in value.split_whitespace() {
                        let (name, target) =
                            pair.split_once('=').context("expected name=destination")?;
                        ensure!(
                            nodes.insert(name.to_owned(), target.into()).is_none(),
                            "duplicate node"
                        );
                    }
                    toml::Value::Table(nodes)
                }
                "fallback_timeout" => toml::Value::Integer(value.parse()?),
                "users" | "exclude" => {
                    toml::Value::Array(value.split_whitespace().map(toml::Value::from).collect())
                }
                "ssh_multiplex" | "nvml" => toml::Value::Boolean(value.parse()?),
                "timeout" | "ssh_persist" | "cache_ttl" | "idle_memory_mib" | "idle_util_pct" => {
                    toml::Value::Integer(value.parse()?)
                }
                _ => toml::Value::from(value),
            };
            ensure!(table.insert(key, v).is_none(), "duplicate key in {name}");
        }
        ensure!(
            hosts
                .insert(name.to_owned(), toml::Value::Table(table))
                .is_none(),
            "duplicate host {name}"
        );
    }
    parse(hosts)
}

fn parse(mut table: toml::Table) -> Result<Hosts> {
    if let Some(defaults) = table.remove("defaults") {
        let defaults = defaults.as_table().context("expected [defaults]")?;
        for (key, value) in defaults {
            ensure!(
                matches!(
                    key.as_str(),
                    "timeout" | "ssh_multiplex" | "ssh_persist" | "cache_ttl" | "nvml"
                ),
                "unknown default {key}"
            );
            for (_, host) in table.iter_mut() {
                host.as_table_mut()
                    .context("invalid host")?
                    .entry(key.clone())
                    .or_insert_with(|| value.clone());
            }
        }
    }
    Ok(toml::Value::Table(table).try_into()?)
}

pub fn read(path: &Path) -> Result<Hosts> {
    let input =
        fs::read_to_string(path).context("cannot read configuration, use --init to create one")?;
    let hosts = if is_ini(path) {
        legacy(&input)?
    } else {
        parse(toml::from_str(&input)?)?
    };
    ensure!(!hosts.is_empty(), "empty config");
    for (name, h) in &hosts {
        ensure!(
            !name.trim().is_empty() && !h.host.as_deref().unwrap_or(name).trim().is_empty(),
            "empty host"
        );
        if let Some(path) = &h.storage_path {
            ensure!(
                path.starts_with('/'),
                "storage_path for {name} must be absolute"
            );
        }
        if let Kind::Slurm { users, .. } = &h.kind {
            for user in users {
                ensure!(
                    !user.is_empty()
                        && user
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"_-.@".contains(&c)),
                    "invalid username for {name}"
                );
            }
        }
        if let Kind::Slurm {
            fallback_nodes,
            fallback_via,
            ..
        } = &h.kind
        {
            ensure!(
                fallback_nodes.is_empty()
                    || fallback_via
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()),
                "fallback_via required for {name}"
            );
            for (label, target) in fallback_nodes {
                ensure!(
                    !label.is_empty()
                        && !target.is_empty()
                        && !target.starts_with('-')
                        && !target.contains(char::is_whitespace),
                    "invalid fallback node in {name}"
                );
            }
        }
        if let Kind::Workstation {
            idle_util_pct: Some(n),
            ..
        } = h.kind
        {
            ensure!(n <= 100, "invalid idle_util_pct for {name}")
        }
    }
    Ok(hosts)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn toml_and_ini() {
        let legacy = legacy("[cluster]\nkind=slurm\nexclude=a b").unwrap();
        let current: Hosts = toml::from_str("[cluster]\nkind='slurm'\nexclude=['a','b']").unwrap();
        for cfg in [legacy, current] {
            let Kind::Slurm { exclude, .. } = &cfg["cluster"].kind else {
                panic!()
            };
            assert_eq!(exclude, &["a", "b"]);
        }
    }
    #[test]
    fn invalid_settings() {
        assert!(legacy("[desk]\nkind=workstation\nhots=typo").is_err());
        assert!(toml::from_str::<Hosts>("[desk]\nkind='unknown'").is_err());
    }
    #[test]
    fn init_is_exclusive() {
        use std::os::unix::fs::PermissionsExt;
        let path = env::temp_dir().join(format!("vq-test-{}.toml", std::process::id()));
        init(&path).unwrap();
        assert!(init(&path).is_err());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            read(&path).unwrap()["desktop"].host.as_deref(),
            Some("local")
        );
        fs::remove_file(path).unwrap();
    }
}
