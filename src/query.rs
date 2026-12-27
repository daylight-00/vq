use crate::{
    Cli,
    config::{Host, Kind},
};
use anyhow::{Context, Result, bail, ensure};
use indexmap::IndexMap;
use std::process::{Command, Stdio};

const SLURM: &str = "sinfo -Nh -O NodeList:64,Partition:64,Available:16,StateLong:32,CPUsState:32,Gres:512,GresUsed:1024";
const JOBS: &str = r#"squeue -h -u "$(id -un)" -o '%i|%P|%t|%M|%R|%j'"#;
const GPU:&str="set -e
nvidia-smi --query-gpu=index,uuid,name,memory.used,memory.total,utilization.gpu --format=csv,noheader,nounits
echo ---apps---
nvidia-smi --query-compute-apps=gpu_uuid,pid --format=csv,noheader";

pub type Rows = Vec<Vec<String>>;
pub fn run(host: &str, command: &str, timeout: u32) -> Result<String> {
    let mut cmd = Command::new("timeout");
    cmd.args(["-k", "2", &timeout.to_string()]);
    if host == "local" {
        cmd.args(["sh", "-c", command]);
    } else {
        cmd.args([
            "ssh",
            "-T",
            "-oBatchMode=yes",
            "-oConnectTimeout=6",
            "--",
            host,
            command,
        ]);
    }
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .context("could not run timeout")?;
    if out.status.code() == Some(124) {
        bail!("timed out after {timeout}s")
    }
    ensure!(
        out.status.success(),
        "{} {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8(out.stdout)?)
}

pub fn query(name: &str, h: &Host, args: &Cli) -> Result<Rows> {
    let host = h.host.as_deref().unwrap_or(name);
    let mut rows = match &h.kind {
        Kind::Slurm { .. } if args.jobs => run(host, JOBS, 15)?
            .lines()
            .map(|line| {
                let fields: Vec<_> = line.splitn(6, '|').map(String::from).collect();
                ensure!(fields.len() == 6, "unexpected squeue output");
                Ok(fields)
            })
            .collect::<Result<Rows>>()?,
        Kind::Slurm { exclude } => slurm(&run(host, SLURM, 15)?, exclude, args.nodes, args.free)?,
        Kind::Workstation {
            idle_memory_mib,
            idle_util_pct,
        } => workstation(
            &run(host, GPU, 15)?,
            idle_memory_mib.unwrap_or(1024),
            idle_util_pct.unwrap_or(10),
            args.free,
        )?,
    };
    for row in &mut rows {
        row.insert(0, name.into())
    }
    Ok(rows)
}

fn workstation(data: &str, mem: u64, percent: u64, free: bool) -> Result<Rows> {
    let (devices, apps) = data
        .split_once("---apps---")
        .context("missing GPU process list")?;
    ensure!(!devices.trim().is_empty(), "no GPUs");
    let mut rows = vec![];
    for line in devices.lines() {
        let cols: Vec<_> = line.split(',').map(str::trim).collect();
        let [id, uuid, name, used, total, util] = cols[..] else {
            bail!("unexpected nvidia-smi output")
        };
        let state = if apps
            .lines()
            .any(|app| app.split(',').next().map(str::trim) == Some(uuid))
        {
            "compute"
        } else if used.parse::<u64>()? < mem && util.parse::<u64>()? < percent {
            "idle?"
        } else {
            "active"
        };
        if !free || state == "idle?" {
            rows.push(vec![
                id.into(),
                name.trim_start_matches("NVIDIA ").into(),
                state.into(),
                format!("{used}/{total}"),
                format!("{util}%"),
            ]);
        }
    }
    Ok(rows)
}

fn counts(field: &str) -> Result<IndexMap<&str, u64>> {
    let mut counts = IndexMap::new();
    // Commas in socket/index lists separate indices, not resources.
    for part in field.split(',').filter_map(|p| p.strip_prefix("gpu:")) {
        let resource = part.split('(').next().unwrap();
        let (model, count) = resource.split_once(':').unwrap_or(("gpu", resource));
        *counts.entry(model).or_default() += count.parse::<u64>()?;
    }
    Ok(counts)
}

struct Node<'a> {
    parts: Vec<&'a str>,
    up: Vec<&'a str>,
    state: &'a str,
    cpus: &'a str,
    gres: &'a str,
    used: &'a str,
}
#[derive(Default)]
struct Group<'a> {
    allocated: u64,
    total: u64,
    models: IndexMap<&'a str, (u64, u64)>,
    locations: Vec<String>,
    flags: Vec<String>,
}

fn slurm(data: &str, exclude: &[String], detail: bool, free_only: bool) -> Result<Rows> {
    let mut nodes = IndexMap::new();
    for line in data.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let [name, part, avail, state, cpus, gres, used] = fields[..] else {
            bail!("unexpected sinfo output: {line}")
        };
        let part = part.trim_end_matches('*');
        if exclude.iter().any(|p| p == part) {
            continue;
        }
        let node = nodes.entry(name).or_insert_with(|| Node {
            parts: vec![],
            up: vec![],
            state,
            cpus,
            gres,
            used,
        });
        node.parts.push(part);
        if avail == "up" {
            node.up.push(part)
        }
    }
    ensure!(!nodes.is_empty(), "no visible nodes");
    let mut groups = IndexMap::new();
    for (name, node) in nodes {
        let cpu = node
            .cpus
            .split('/')
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()?;
        let [alloc, idle, _, total] = cpu[..] else {
            bail!("invalid CPU stats for {name}")
        };
        let up = !node.up.is_empty();
        let ok = up && idle > 0 && matches!(node.state.trim_end_matches('-'), "mixed" | "idle");
        let parts = if up { node.up } else { node.parts };
        let key = (parts.join(","), if detail { name } else { "" });
        let group = groups.entry(key).or_insert_with(Group::default);
        group.allocated += alloc;
        group.total += total;
        let capacity = counts(node.gres)?;
        let busy = counts(node.used)?;
        let mixed = capacity.len() > 1;
        if !capacity.is_empty() {
            ensure!(
                !busy.is_empty() && busy.keys().all(|k| capacity.contains_key(k)),
                "ambiguous GresUsed for {name}"
            );
        }
        for (model, size) in capacity {
            let free = size
                .checked_sub(*busy.get(model).unwrap_or(&0))
                .context("invalid GPU count")?;
            let entry = group.models.entry(model).or_default();
            entry.1 += size;
            if ok && free > 0 {
                entry.0 += free;
                group.locations.push(if mixed {
                    format!("{name}/{model}={free}")
                } else {
                    format!("{name}={free}")
                });
            }
        }
        let state = if up { node.state } else { "partition down" };
        if detail {
            group.flags.push(format!("{name} {state}"))
        } else if !ok && state != "allocated" {
            group.flags.push(format!("{name}({state})"))
        }
    }
    let mut rows = vec![];
    for ((part, _), g) in groups {
        if free_only && g.locations.is_empty() {
            continue;
        }
        let models = g
            .models
            .iter()
            .map(|(m, (f, t))| format!("{m} {f}/{t}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut notes = if detail { vec![] } else { g.locations };
        notes.extend(g.flags);
        rows.push(vec![
            part,
            if models.is_empty() {
                "-".into()
            } else {
                models
            },
            format!("{}/{}", g.allocated, g.total),
            if notes.is_empty() {
                "-".into()
            } else {
                notes.join(" ")
            },
        ]);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    const NODE: &str =
        "n1 batch up mixed 4/4/0/8 gpu:a:3(S:0),gpu:b:2(S:1) gpu:a:2(IDX:0,1),gpu:b:0(IDX:N/A)";
    #[test]
    fn shared_nodes_count_once() {
        let input = format!("{NODE}\n{}", NODE.replace("batch", "shared"));
        let rows = slurm(&input, &[], false, false).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0],
            ["batch,shared", "a 1/3, b 2/2", "4/8", "n1/a=1 n1/b=2"]
        );
        assert_eq!(
            slurm(&input, &["shared".into()], true, false).unwrap()[0][0],
            "batch"
        );
    }
    #[test]
    fn blocked_nodes_are_not_free() {
        for s in [
            NODE.replace("mixed", "draining"),
            NODE.replace("up", "down"),
            NODE.replace("4/4", "8/0"),
        ] {
            assert!(slurm(&s, &[], false, true).unwrap().is_empty());
        }
    }
    #[test]
    fn invalid_counts_are_errors() {
        for line in [
            NODE.replace("gpu:a:2", "gpu:a:5"),
            "n1 p up mixed 1/1/0/2 gpu:2 (null)".into(),
        ] {
            assert!(slurm(&line, &[], false, false).is_err());
        }
    }
    #[test]
    fn untyped_gpu() {
        let rows = slurm("n1 p* up idle 0/8/0/8 gpu:2 gpu:0", &[], true, false).unwrap();
        assert_eq!(rows[0], ["p", "gpu 2/2", "0/8", "n1 idle"]);
    }
    #[test]
    fn idle_thresholds_and_processes() {
        let data = "0, A, RTX, 1, 24000, 0\n1, B, RTX, 100, 24000, 3\n---apps---\nA, 345";
        assert_eq!(workstation(data, 100, 10, false).unwrap()[0][2], "compute");
        assert!(workstation(data, 100, 10, true).unwrap().is_empty());
        assert!(workstation(data, 101, 3, true).unwrap().is_empty());
        assert_eq!(workstation(data, 101, 4, true).unwrap()[0][0], "1");
    }
}
