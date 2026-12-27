use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{cmp::Reverse, collections::HashMap, fs, io::ErrorKind, path::Path};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    gpu_arch: Vec<String>,
    cpu_arch: Vec<Vec<String>>,
    gpu: HashMap<String, Gpu>,
    cpu: HashMap<String, Cpu>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Gpu {
    arch: String,
    sm: u32,
    vram_gb: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cpu {
    arch: String,
    cores: u32,
    base_mhz: u32,
}

type Rank = (usize, Reverse<u64>, Reverse<u32>);

#[derive(Default)]
pub struct Ordering {
    gpu: HashMap<String, Model>,
    cpu: HashMap<String, Model>,
}

struct Model {
    arch: String,
    rank: Rank,
}

impl Ordering {
    pub fn load(config: &Path) -> Result<Self> {
        let path = config.with_extension("order.toml");
        let input = match fs::read_to_string(&path) {
            Ok(input) => input,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| path.display().to_string()),
        };
        Self::parse(&input).with_context(|| path.display().to_string())
    }

    fn parse(input: &str) -> Result<Self> {
        let cfg: Config = toml::from_str(input)?;
        let mut ranks = Self::default();
        for (name, g) in cfg.gpu {
            let tier = cfg
                .gpu_arch
                .iter()
                .position(|a| a == &g.arch)
                .with_context(|| format!("unknown GPU architecture for {name}"))?;
            ensure!(
                ranks
                    .gpu
                    .insert(
                        name.to_lowercase(),
                        Model {
                            arch: g.arch,
                            rank: (tier, Reverse(g.sm.into()), Reverse(g.vram_gb))
                        }
                    )
                    .is_none(),
                "duplicate GPU {name}"
            );
        }
        for (name, c) in cfg.cpu {
            let tier = cfg
                .cpu_arch
                .iter()
                .position(|a| a.contains(&c.arch))
                .with_context(|| format!("unknown CPU architecture for {name}"))?;
            ensure!(
                ranks
                    .cpu
                    .insert(
                        name.to_lowercase(),
                        Model {
                            arch: c.arch,
                            rank: (tier, Reverse(c.cores.into()), Reverse(c.base_mhz))
                        }
                    )
                    .is_none(),
                "duplicate CPU {name}"
            );
        }
        Ok(ranks)
    }

    fn models(&self, resource: &str) -> &HashMap<String, Model> {
        if resource == "GPU" {
            &self.gpu
        } else {
            &self.cpu
        }
    }

    pub fn architecture(&self, resource: &str, normalized_name: &str) -> Option<String> {
        self.models(resource)
            .get(normalized_name)
            .map(|m| m.arch.clone())
    }

    pub fn key(&self, resource: &str, model: &str, free: u64) -> (Rank, String) {
        let ranks = self.models(resource);
        if ranks.is_empty() {
            return ((0, Reverse(free), Reverse(0)), model.to_owned());
        }
        let name = model.to_lowercase();
        let unknown = name.starts_with('?') || name.starts_with("gpu (");
        let rank = ranks.get(&name).map(|m| m.rank).unwrap_or((
            if unknown { usize::MAX } else { usize::MAX - 1 },
            Reverse(0),
            Reverse(0),
        ));
        (rank, name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hardware_order_ignores_availability() {
        let order = Ordering::parse(
            r#"
gpu_arch = ["new", "old"]
cpu_arch = [["one", "two"]]
[gpu]
a = { arch="new", sm=3, vram_gb=4 }
b = { arch="new", sm=3, vram_gb=8 }
c = { arch="new", sm=4, vram_gb=2 }
d = { arch="old", sm=9, vram_gb=16 }
[cpu]
x = { arch="one", cores=4, base_mhz=2000 }
y = { arch="two", cores=4, base_mhz=3000 }
z = { arch="one", cores=8, base_mhz=1000 }
"#,
        )
        .unwrap();
        assert_eq!(order.architecture("GPU", "a").as_deref(), Some("new"));
        assert_eq!(order.architecture("CPU", "y").as_deref(), Some("two"));
        assert_eq!(order.architecture("CPU", "unknown"), None);
        let mut gpu = ["? unknown", "extra", "A", "d", "c", "b"];
        gpu.sort_by_key(|m| order.key("GPU", m, if *m == "c" { 0 } else { 9 }));
        assert_eq!(gpu, ["c", "b", "A", "d", "extra", "? unknown"]);
        let mut cpu = ["x", "y", "z"];
        cpu.sort_by_key(|m| order.key("CPU", m, 0));
        assert_eq!(cpu, ["z", "y", "x"]);
        assert!(Ordering::default().key("GPU", "z", 3) < Ordering::default().key("GPU", "a", 1));
    }
}
