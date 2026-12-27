use crate::{
    Cli,
    config::{Host, Kind},
    row::{Allocation, Row},
};
use crate::{storage, transport};
use anyhow::{Context, Result, ensure};
use indexmap::IndexMap;

const SLURM: &str = "out=$(sinfo -Nh -O NodeList:64,Partition:64,Available:16,StateLong:32,CPUsState:32,Gres:512,GresUsed:1024) || exit $?; printf '%s\\n' \"$out\" | tr -s ' '";
const USERS: &str = r#"out=$(scontrol show job -o) || exit $?
printf '%s\n' "$out" | awk '/ JobState=RUNNING / {
  for(i=1;i<=NF;i++) if($i~/^(UserId|JobState|NumCPUs|AllocTRES|TRES)=/) printf "%s ",$i
  print ""
}'"#;
const JOBS: &str = r#"squeue -h -u "$(id -un)" -o '%i|%P|%t|%M|%R|%j'"#;
pub const GPU: &str = "set -e
nvidia-smi --query-gpu=index,uuid,name,memory.used,memory.total,utilization.gpu --format=csv,noheader,nounits
echo ---apps---
nvidia-smi --query-compute-apps=gpu_uuid,pid --format=csv,noheader";

pub type Rows = Vec<Row>;
pub async fn query(name: &str, h: &Host, args: &Cli) -> Result<(Rows, &'static str)> {
    if let Kind::Slurm {
        fallback_nodes,
        fallback_via: Some(via),
        fallback_timeout,
        ..
    } = &h.kind
        && !fallback_nodes.is_empty()
        && !args.jobs
        && !args.users
    {
        let history = storage::cache(h.host.as_deref().unwrap_or(name), "last-sinfo-v1").ok();
        if args.last_known {
            let path = history.context("no snapshot directory")?;
            let file = std::fs::File::open(path).context("no previous Slurm observation")?;
            let age = file.metadata()?.modified()?.elapsed()?.as_secs();
            let mut rows = parse(&std::io::read_to_string(file)?, h, args)?;
            for row in &mut rows {
                if let Row::Slurm { flags, .. } = row {
                    flags.push(format!("STALE({age}s)"))
                }
            }
            return Ok((rows, "offline"));
        }
        let reason = if args.direct {
            None
        } else {
            match primary(name, h, args, history.as_deref()).await {
                Ok(result) => return Ok(result),
                Err(e) => {
                    eprintln!(
                        "{name}: Slurm unavailable ({e:#}), querying GPU telemetry via {via}"
                    );
                    Some(format!("{e:#}"))
                }
            }
        };
        let age = history
            .and_then(|p| p.metadata().ok()?.modified().ok()?.elapsed().ok())
            .map(|d| d.as_secs());
        let timeout = args.timeout.or(*fallback_timeout).map_or(45, |n| n.get());
        return crate::fallback::observe(via, fallback_nodes, h, args, timeout, age, reason).await;
    }
    ensure!(
        !args.direct && !args.last_known,
        "no direct monitoring route for {name}"
    );
    primary(name, h, args, None).await
}

async fn primary(
    name: &str,
    h: &Host,
    args: &Cli,
    history: Option<&std::path::Path>,
) -> Result<(Rows, &'static str)> {
    let host = h.host.as_deref().unwrap_or(name);
    let command = match h.kind {
        Kind::Slurm { .. } if args.users => USERS,
        Kind::Slurm { .. } if args.jobs => JOBS,
        Kind::Slurm { .. } => SLURM,
        Kind::Workstation { .. } => GPU,
    };
    let ttl = args.cache_ttl.or(h.cache_ttl).unwrap_or(0);
    let cache = if ttl > 0 {
        storage::cache(host, command)
            .map_err(|e| eprintln!("{name}: cache unavailable: {e}"))
            .ok()
    } else {
        None
    };
    if let Some(path) = &cache
        && !args.refresh
        && let Some(data) = storage::load(path, ttl)
        && let Ok(rows) = parse(&data, h, args)
    {
        return Ok((rows, "cache"));
    }
    let timeout = args.timeout.or(h.timeout).map_or(15, |t| t.get());
    let local_probe;
    let probe = if host == "local" && command == GPU && h.nvml.unwrap_or(true) {
        let exe = std::env::current_exe()?;
        local_probe = format!(
            "exec {} --nvml-probe",
            shell_words::quote(exe.to_str().context("invalid executable path")?)
        );
        &local_probe
    } else {
        command
    };
    let data = transport::run(host, h, probe, timeout, !args.no_mux).await?;
    let (source, data) = if let Some(raw) = data.strip_prefix("NVML\n") {
        ("nvml", raw)
    } else if host == "local" {
        ("local", data.as_str())
    } else {
        ("ssh", data.as_str())
    };
    let rows = parse(data, h, args)?;
    if let Some(path) = history
        && let Err(e) = storage::store(path, data)
    {
        eprintln!("{name}: cannot save last Slurm snapshot: {e}");
    }
    if let Some(path) = cache
        && let Err(e) = storage::store(&path, data)
    {
        eprintln!("{name}: cache write failed: {e}")
    }
    Ok((rows, source))
}

fn fields<'a, const N: usize>(mut values: impl Iterator<Item = &'a str>) -> Result<[&'a str; N]> {
    let mut items = [""; N];
    for slot in &mut items {
        *slot = values.next().context("missing field")?
    }
    ensure!(values.next().is_none(), "extra field");
    Ok(items)
}

fn parse(data: &str, h: &Host, args: &Cli) -> Result<Rows> {
    match &h.kind {
        Kind::Slurm { .. } if args.users => users(data),
        Kind::Slurm { .. } if args.jobs => data
            .lines()
            .map(|line| {
                let [id, partition, state, elapsed, node_or_reason, name] =
                    fields(line.splitn(6, '|')).context("unexpected squeue output")?;
                Ok(Row::Job {
                    id: id.into(),
                    partition: partition.into(),
                    state: state.into(),
                    elapsed: elapsed.into(),
                    node_or_reason: node_or_reason.into(),
                    name: name.into(),
                })
            })
            .collect(),
        Kind::Slurm { exclude, .. } => slurm(data, exclude, args),
        Kind::Workstation {
            idle_memory_mib,
            idle_util_pct,
        } => workstation(
            data,
            idle_memory_mib.unwrap_or(1024),
            idle_util_pct.unwrap_or(10),
            args,
        ),
    }
}

fn users(data: &str) -> Result<Rows> {
    let mut totals = IndexMap::new();
    for line in data.lines() {
        let field = |key: &str| line.split_whitespace().find_map(|s| s.strip_prefix(key));
        if field("JobState=") != Some("RUNNING") {
            continue;
        }
        let user = field("UserId=")
            .context("missing user")?
            .split('(')
            .next()
            .unwrap();
        let tres = field("AllocTRES=")
            .or_else(|| field("TRES="))
            .context("missing allocation")?;
        let gpu = tres
            .split(',')
            .find_map(|s| s.strip_prefix("gres/gpu="))
            .unwrap_or("0")
            .parse::<u64>()?;
        let cpu = field("NumCPUs=")
            .context("missing CPU count")?
            .parse::<u64>()?;
        let (jobs, cpus, gpus) = totals.entry(user).or_insert((0, 0, 0));
        *jobs += 1;
        *cpus += cpu;
        *gpus += gpu;
    }
    totals.sort_by(|a, x, b, y| y.2.cmp(&x.2).then(y.1.cmp(&x.1)).then(a.cmp(b)));
    Ok(totals
        .into_iter()
        .map(|(user, (jobs, cpus, gpus))| Row::User {
            user: user.into(),
            jobs,
            cpus,
            gpus,
        })
        .collect())
}

pub fn workstation(data: &str, mem: u64, percent: u64, args: &Cli) -> Result<Rows> {
    let (devices, apps) = data
        .split_once("---apps---")
        .context("missing GPU process list")?;
    ensure!(!devices.trim().is_empty(), "no GPUs");
    let mut rows = vec![];
    for line in devices.lines() {
        let [id, uuid, name, used, total, util] =
            fields(line.split(',').map(str::trim)).context("unexpected nvidia-smi output")?;
        if !args.matches_model(name) {
            continue;
        }
        let used = used.parse::<u64>()?;
        let util = util.parse::<u64>()?;
        let state = if apps
            .lines()
            .any(|app| app.split(',').next().map(str::trim) == Some(uuid))
        {
            "compute"
        } else if used < mem && util < percent {
            "idle?"
        } else {
            "active"
        };
        if !(args.free || args.count.is_some()) || state == "idle?" {
            rows.push(Row::Workstation {
                id: id.into(),
                model: name.trim_start_matches("NVIDIA ").into(),
                state: state.into(),
                used_mib: used,
                total_mib: total.parse()?,
                util_pct: util,
            });
        }
    }
    if args.count.is_some_and(|n| rows.len() < n.get()) {
        rows.clear()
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
struct Group {
    allocated: u64,
    total: u64,
    models: IndexMap<String, Allocation>,
    flags: Vec<String>,
}

fn slurm(data: &str, exclude: &[String], args: &Cli) -> Result<Rows> {
    let mut nodes = IndexMap::new();
    for line in data.lines() {
        let [name, part, avail, state, cpus, gres, used] =
            fields(line.split_whitespace()).context("unexpected sinfo output")?;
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
        let [alloc, idle, _, total] = fields(node.cpus.split('/')).context("invalid CPU stats")?;
        let (alloc, idle, total) = (
            alloc.parse::<u64>()?,
            idle.parse::<u64>()?,
            total.parse::<u64>()?,
        );
        let up = !node.up.is_empty();
        let ok = up && idle > 0 && matches!(node.state.trim_end_matches('-'), "mixed" | "idle");
        let parts = if up { node.up } else { node.parts };
        let capacity = counts(node.gres)?;
        let busy = counts(node.used)?;
        if !capacity.is_empty() {
            ensure!(
                !busy.is_empty() && busy.keys().all(|k| capacity.contains_key(k)),
                "ambiguous GresUsed for {name}"
            );
        }
        let mut matching = vec![];
        for (model, size) in capacity {
            if !args.matches_model(model) {
                continue;
            }
            let free = size
                .checked_sub(*busy.get(model).unwrap_or(&0))
                .context("invalid GPU count")?;
            matching.push((model, size, if ok { free } else { 0 }));
        }
        if args.gpu.is_some() && matching.is_empty() {
            continue;
        }
        let available = matching.iter().map(|m| m.2).sum::<u64>();
        if args.count.is_some_and(|n| available < n.get() as u64) {
            continue;
        }
        let key = (parts.join(","), args.nodes.then(|| name.to_owned()));
        let group = groups.entry(key).or_insert_with(Group::default);
        group.allocated += alloc;
        group.total += total;
        for (model, size, free) in matching {
            let entry = group.models.entry(model.to_owned()).or_default();
            entry.total += size;
            entry.free += free;
            if free > 0 {
                entry.by_node.insert(name.to_owned(), free);
            }
        }
        let state = if up { node.state } else { "partition down" };
        if args.nodes {
            group.flags.push(state.to_owned())
        } else if !ok && state != "allocated" {
            group.flags.push(format!("{name}({state})"))
        }
    }
    let mut rows = vec![];
    for ((partition, node), g) in groups {
        if args.free && g.models.values().all(|a| a.free == 0) {
            continue;
        }
        rows.push(Row::Slurm {
            partition,
            node,
            gpus: g.models,
            cpu_allocated: g.allocated,
            cpu_total: g.total,
            flags: g.flags,
        });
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
        let rows = slurm(&input, &[], &Cli::default()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].cells(),
            ["batch,shared", "a 1/3, b 2/2", "4/8", "n1/a=1 n1/b=2"]
        );
        assert_eq!(
            slurm(
                &input,
                &["shared".into()],
                &Cli {
                    nodes: true,
                    ..Default::default()
                }
            )
            .unwrap()[0]
                .cells()[0],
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
            assert!(
                slurm(
                    &s,
                    &[],
                    &Cli {
                        free: true,
                        ..Default::default()
                    }
                )
                .unwrap()
                .is_empty()
            );
        }
    }
    #[test]
    fn invalid_counts_are_errors() {
        for line in [
            NODE.replace("gpu:a:2", "gpu:a:5"),
            "n1 p up mixed 1/1/0/2 gpu:2 (null)".into(),
        ] {
            assert!(slurm(&line, &[], &Cli::default()).is_err());
        }
    }
    #[test]
    fn untyped_gpu() {
        let rows = slurm(
            "n1 p* up idle 0/8/0/8 gpu:2 gpu:0",
            &[],
            &Cli {
                nodes: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rows[0].cells(), ["p", "gpu 2/2", "0/8", "n1 idle"]);
    }
    #[test]
    fn idle_thresholds_and_processes() {
        let data = "0, A, RTX, 1, 24000, 0\n1, B, RTX, 100, 24000, 3\n---apps---\nA, 345";
        assert_eq!(
            workstation(data, 100, 10, &Cli::default()).unwrap()[0].cells()[2],
            "compute"
        );
        assert!(
            workstation(
                data,
                100,
                10,
                &Cli {
                    free: true,
                    ..Default::default()
                }
            )
            .unwrap()
            .is_empty()
        );
        assert!(
            workstation(
                data,
                101,
                3,
                &Cli {
                    free: true,
                    ..Default::default()
                }
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(
            workstation(
                data,
                101,
                4,
                &Cli {
                    free: true,
                    ..Default::default()
                }
            )
            .unwrap()[0]
                .cells()[0],
            "1"
        );
    }

    #[test]
    fn counts_matching_gpus_on_one_node() {
        let data = format!("{NODE}\n{}", NODE.replace("n1", "n2"));
        let mut args = Cli {
            gpu: Some("A".into()),
            count: std::num::NonZeroUsize::new(2),
            ..Default::default()
        };
        assert!(slurm(&data, &[], &args).unwrap().is_empty());
        args.gpu = Some("B".into());
        let rows = slurm(&data, &[], &args).unwrap();
        let json = serde_json::to_value(&rows[0]).unwrap();
        assert_eq!(json["gpus"]["b"]["free"], 4);
        assert_eq!(json["gpus"]["b"]["by_node"]["n1"], 2);
        assert!(json["gpus"].get("a").is_none());
    }
    #[test]
    fn user_totals_ignore_pending_and_typed_duplicates() {
        let input =
            "JobState=RUNNING UserId=demo(1) NumCPUs=4 AllocTRES=cpu=4,gres/gpu=2,gres/gpu:a=2
JobState=PENDING UserId=demo(1) NumCPUs=8
JobState=RUNNING UserId=demo(1) NumCPUs=2 TRES=cpu=2";
        assert_eq!(users(input).unwrap()[0].cells(), ["demo", "2", "6", "2"]);
    }
    #[test]
    fn workstation_requires_enough_idle_cards() {
        let input = "0, A, RTX, 1, 24000, 0\n1, B, RTX, 1, 24000, 0\n---apps---\nA, 345";
        let args = Cli {
            count: std::num::NonZeroUsize::new(2),
            ..Default::default()
        };
        assert!(workstation(input, 1024, 10, &args).unwrap().is_empty());
    }
}
