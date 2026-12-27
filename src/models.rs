use crate::{
    Cli,
    config::{Host, Kind},
    display::{Screen, meter},
    query::{self, Rows},
    row::Row,
};
use anyhow::{Context, Result, ensure};
use indexmap::IndexMap;
use serde::Serialize;
use std::io::Write;

// CPUTot can include reserved threads. The controller publishes CPUEfctv
// separately on newer Slurm installations.
const SPECS: &str = r#"echo @SPECS
info=$(scontrol show node -o) || exit $?
printf '%s\n' "$info" | awk '{for(i=1;i<=NF;i++) if($i~/^(NodeName|CPUEfctv|CoresPerSocket|Sockets|ThreadsPerCore|RealMemory|AvailableFeatures)=/)printf "%s ",$i; print ""}'"#;
const CPU: &str = r#"awk -F ': ' '/^model name/{print $2;exit}' /proc/cpuinfo
head -1 /proc/stat
sleep 0.2
head -1 /proc/stat
getconf _NPROCESSORS_ONLN"#;

fn want_cpu(args: &Cli) -> bool {
    !args.gpus && args.gpu.is_none() && args.count.is_none()
}
pub fn want_gpu(args: &Cli) -> bool {
    !args.cpus && args.cpu.is_none()
}

pub fn command(h: &Host, args: &Cli) -> String {
    match h.kind {
        Kind::Slurm { .. } => format!("set -e\n{}\n{SPECS}", query::SLURM),
        Kind::Workstation { .. } => {
            let mut cmd = String::from("set -e\n");
            if want_cpu(args) && args.include_ws_cpus() {
                cmd.push_str(CPU)
            }
            cmd.push_str("\necho @GPU\n");
            if want_gpu(args) {
                cmd.push_str("if command -v nvidia-smi >/dev/null; then\n");
                cmd.push_str(query::GPU);
                cmd.push_str("\nfi");
            }
            cmd
        }
    }
}

#[derive(Serialize)]
pub struct Device {
    resource: &'static str,
    model: String,
    node: String,
    partition: String,
    spec: String,
    free: u64,
    total: u64,
    blocked: u64,
    estimated: bool,
}

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split_whitespace().find_map(|s| s.strip_prefix(key))
}
fn cpu_name(h: &Host, node: &str, part: &str) -> Option<String> {
    h.cpu_models
        .get(node)
        .or_else(|| {
            part.split(',')
                .find_map(|p| h.cpu_models.get(&format!("@{p}")))
        })
        .or_else(|| h.cpu_models.get("*"))
        .cloned()
}

// One GRES type can cover several products within the same cluster.
fn gpu_name(h: &Host, node: &str, parts: &str, alias: &str) -> String {
    let names = &h.gpu_models;
    if !names.is_empty() {
        if !node.is_empty()
            && let Some(label) = names.get(&format!("{node}/{alias}"))
        {
            return label.clone();
        }
        for part in parts.split(',').filter(|p| !p.is_empty()) {
            if let Some(label) = names.get(&format!("@{part}/{alias}")) {
                return label.clone();
            }
        }
    }
    names.get(alias).map_or(alias, String::as_str).to_owned()
}

pub fn parse(data: &str, h: &Host, args: &Cli) -> Result<Rows> {
    let mut rows = vec![];
    match &h.kind {
        Kind::Slurm { exclude, .. } => {
            let (inventory, metadata) = data
                .split_once("@SPECS\n")
                .context("missing hardware inventory")?;
            let specs: IndexMap<_, _> = metadata
                .lines()
                .filter_map(|l| Some((field(l, "NodeName=")?, l)))
                .collect();
            let config = Cli {
                // GPU availability still depends on effective idle CPU counts.
                gpu_cpus: true,
                nodes: true,
                ..Default::default()
            };
            for r in query::slurm(inventory, exclude, &config)? {
                let Row::Slurm {
                    partition,
                    node: Some(node),
                    gpus,
                    cpu_allocated,
                    cpu_total,
                    flags,
                } = r
                else {
                    continue;
                };
                let line = specs
                    .get(node.as_str())
                    .context("node missing from scontrol")?;
                let total = field(line, "CPUEfctv=")
                    .map(str::parse)
                    .transpose()?
                    .unwrap_or(cpu_total);
                let ok = flags
                    .first()
                    .is_some_and(|s| matches!(s.trim_end_matches('-'), "idle" | "mixed"));
                let idle = total.saturating_sub(cpu_allocated);
                if want_cpu(args) && (gpus.is_empty() || args.include_gpu_cpus()) {
                    let sockets = field(line, "Sockets=").unwrap_or("?");
                    let cores = field(line, "CoresPerSocket=").unwrap_or("?");
                    let threads = field(line, "ThreadsPerCore=").unwrap_or("?");
                    let ram = field(line, "RealMemory=")
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(0);
                    let spec = format!("{sockets}×{cores}C/{threads}T {}GiB", ram / 1024);
                    let model = cpu_name(h, &node, &partition).unwrap_or_else(|| {
                        let feature = field(line, "AvailableFeatures=")
                            .filter(|s| *s != "(null)")
                            .unwrap_or("unknown");
                        format!("? {feature} {sockets}×{cores}C/{threads}T")
                    });
                    rows.push(Row::Hardware(Device {
                        resource: "CPU",
                        model,
                        node: node.clone(),
                        partition: partition.clone(),
                        spec,
                        total,
                        free: if ok { idle } else { 0 },
                        blocked: if ok { 0 } else { idle },
                        estimated: false,
                    }));
                }
                if want_gpu(args) {
                    for (alias, a) in gpus {
                        let model = gpu_name(h, &node, &partition, &alias);
                        if !args.matches_model(&alias) && !args.matches_model(&model) {
                            continue;
                        }
                        let free = if idle > 0 { a.free } else { 0 };
                        rows.push(Row::Hardware(Device {
                            resource: "GPU",
                            model,
                            node: node.clone(),
                            partition: partition.clone(),
                            spec: alias,
                            total: a.total,
                            free,
                            blocked: a.total - a.allocated - free,
                            estimated: false,
                        }));
                    }
                }
            }
        }
        Kind::Workstation {
            idle_memory_mib,
            idle_util_pct,
        } => {
            let (cpu, gpu) = data
                .split_once("@GPU\n")
                .context("missing workstation inventory")?;
            if want_cpu(args) && args.include_ws_cpus() {
                let [name, start, end, n] = query::fields(cpu.lines())?;
                let model = cpu_name(h, "local", "").unwrap_or_else(|| {
                    name.replace("(R)", "")
                        .replace("(TM)", "")
                        .replace(" Processor", "")
                });
                let total = n.parse()?;
                let free = idle_threads(start, end, total)?;
                rows.push(Row::Hardware(Device {
                    resource: "CPU",
                    model,
                    node: String::new(),
                    partition: String::new(),
                    spec: "sample".into(),
                    free,
                    total,
                    blocked: 0,
                    estimated: true,
                }));
            }
            if want_gpu(args) && !gpu.trim().is_empty() {
                for d in query::workstation(
                    gpu,
                    idle_memory_mib.unwrap_or(1024),
                    idle_util_pct.unwrap_or(10),
                    &Cli::default(),
                )? {
                    if let Some(device) = observed(d, h, args, String::new()) {
                        rows.push(Row::Hardware(device));
                    }
                }
            }
        }
    }
    Ok(rows)
}

fn observed(d: Row, h: &Host, args: &Cli, node: String) -> Option<Device> {
    let Row::Workstation {
        model,
        state,
        total_mib,
        ..
    } = d
    else {
        return None;
    };
    // Driver-visible memory can change with ECC. Keep it out of model identity.
    let label = gpu_name(h, &node, "", &model);
    if !args.matches_model(&label) && !args.matches_model(&model) {
        return None;
    }
    Some(Device {
        resource: "GPU",
        model: label,
        node,
        partition: String::new(),
        spec: format!("{total_mib} MiB"),
        free: u64::from(state == "idle?"),
        total: 1,
        blocked: 0,
        estimated: true,
    })
}

fn idle_threads(start: &str, end: &str, n: u64) -> Result<u64> {
    let sample = |line: &str| -> Result<(u64, u64)> {
        let v = line
            .split_whitespace()
            .skip(1)
            .take(8)
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()?;
        Ok((v.iter().sum(), *v.get(3).context("invalid CPU counters")?))
    };
    let (t0, i0) = sample(start)?;
    let (t1, i1) = sample(end)?;
    ensure!(t1 > t0 && i1 >= i0, "invalid CPU sample");
    Ok(((i1 - i0) * n / (t1 - t0)).min(n))
}

#[derive(Serialize, Default)]
struct Group {
    resource: &'static str,
    model: String,
    arch: Option<String>,
    free: u64,
    total: u64,
    blocked: u64,
    max_free: u64,
    estimated: bool,
    locations: IndexMap<String, Location>,
}
#[derive(Serialize, Default)]
struct Location {
    partition: String,
    spec: String,
    free: u64,
    total: u64,
    blocked: u64,
}
fn aggregate(args: &Cli, items: Vec<(String, Device)>) -> Vec<Group> {
    let mut groups = IndexMap::new();
    for (host, d) in items {
        if d.resource == "CPU"
            && args
                .cpu
                .as_ref()
                .is_some_and(|s| !d.model.to_lowercase().contains(&s.to_lowercase()))
        {
            continue;
        }
        let label = if d.model.starts_with('?') || d.model == "gpu" {
            format!("{} ({host})", d.model)
        } else {
            d.model
        };
        let group = groups
            .entry((d.resource, label.to_lowercase(), d.estimated))
            .or_insert_with_key(|key| Group {
                arch: args.ordering.architecture(d.resource, &key.1),
                resource: d.resource,
                model: label,
                estimated: d.estimated,
                ..Default::default()
            });
        let name = if d.node.is_empty() {
            host
        } else {
            format!("{host}/{}", d.node)
        };
        let loc = group
            .locations
            .entry(name)
            .and_modify(|loc| {
                if loc.spec != d.spec {
                    loc.spec = "varies".into();
                }
            })
            .or_insert_with(|| Location {
                partition: d.partition,
                spec: d.spec,
                ..Default::default()
            });
        loc.free += d.free;
        loc.total += d.total;
        loc.blocked += d.blocked;
    }
    let mut output = vec![];
    for mut g in groups.into_values() {
        if let Some(count) = args.count {
            g.locations.retain(|_, l| l.free >= count.get() as u64);
        }
        for l in g.locations.values() {
            g.free += l.free;
            g.total += l.total;
            g.blocked += l.blocked;
            g.max_free = g.max_free.max(l.free);
        }
        if g.total > 0 && (!args.free || g.free > 0) {
            output.push(g)
        }
    }
    output.sort_by_cached_key(|g| {
        (
            g.resource != "GPU",
            g.estimated,
            args.ordering.key(g.resource, &g.model, g.free),
        )
    });
    output
}
pub fn render(
    args: &Cli,
    selected: Vec<(&String, &Host)>,
    results: Vec<Result<Rows>>,
    out: &mut impl Write,
) -> Result<()> {
    let mut data = vec![];
    let mut errors = IndexMap::new();
    for ((name, host), result) in selected.into_iter().zip(results) {
        match result {
            Ok(rows) => {
                for row in rows {
                    match row {
                        Row::Hardware(d) => data.push((name.clone(), d)),
                        Row::Observation {
                            node,
                            devices,
                            error,
                            slurm_error,
                            ..
                        } => {
                            if let Some(e) = slurm_error {
                                errors.insert(name.clone(), e);
                            }
                            if let Some(e) = error {
                                errors.insert(format!("{name}/{node}"), e);
                            }
                            for d in devices {
                                if let Some(dev) = observed(d, host, args, node.clone()) {
                                    data.push((name.clone(), dev));
                                }
                            }
                        }
                        _ => unreachable!("unexpected model record"),
                    }
                }
            }
            Err(e) => {
                errors.insert(name.clone(), format!("{e:#}"));
            }
        }
    }
    let models = aggregate(args, data);
    if args.json {
        #[derive(Serialize)]
        struct Report {
            models: Vec<Group>,
            errors: IndexMap<String, String>,
        }
        serde_json::to_writer(&mut *out, &Report { models, errors })?;
        writeln!(out)?;
        return Ok(());
    }
    for (host, msg) in errors {
        eprintln!("{host}: {msg}")
    }
    if models.is_empty() {
        writeln!(out, "No matching models")?;
        return Ok(());
    }
    let mut screen = Screen::new(args);
    let visual = args.visual();
    let bar_width = if visual {
        screen.model_bar_width(args.nodes)
    } else {
        0
    };
    for resource in ["GPU", "CPU"] {
        for estimated in [false, true] {
            let subset: Vec<_> = models
                .iter()
                .filter(|m| m.resource == resource && m.estimated == estimated)
                .collect();
            if subset.is_empty() {
                continue;
            }
            let mut body = vec![];
            let mut headers = vec!["MODEL", "ARCH", "FREE", "TOTAL", "OFF", "MAX", "WHERE"];
            if args.nodes {
                headers = vec![
                    "MODEL",
                    "ARCH",
                    "HOST/NODE",
                    "PARTITION",
                    "FREE",
                    "TOTAL",
                    "OFF",
                    "SPEC",
                ];
            }
            let load_index = if args.nodes { 4 } else { 2 };
            if bar_width > 0 {
                headers.insert(load_index, "LOAD");
            }
            let mut free = 0;
            let mut total = 0;
            let mut blocked = 0;
            let mut push = |mut row: Vec<String>, free, total: u64, off| {
                if bar_width > 0 {
                    row.insert(load_index, meter(total - free - off, total, off, bar_width));
                }
                body.push(row);
            };
            for g in subset {
                free += g.free;
                total += g.total;
                blocked += g.blocked;
                if args.nodes {
                    for (name, l) in &g.locations {
                        if args.free && l.free == 0 {
                            continue;
                        }
                        push(
                            vec![
                                g.model.clone(),
                                g.arch.as_deref().unwrap_or("?").to_owned(),
                                name.clone(),
                                l.partition.clone(),
                                l.free.to_string(),
                                l.total.to_string(),
                                l.blocked.to_string(),
                                l.spec.clone(),
                            ],
                            l.free,
                            l.total,
                            l.blocked,
                        );
                    }
                } else {
                    let mut places = IndexMap::new();
                    for (name, l) in &g.locations {
                        let host = name.split('/').next().unwrap();
                        let label = if l.partition.is_empty() {
                            name.clone()
                        } else {
                            format!("{host}/{}", l.partition)
                        };
                        *places.entry(label).or_insert(0) += l.free;
                    }
                    let where_ = places
                        .iter()
                        .filter(|(_, n)| !(args.free || visual && g.free > 0) || **n > 0)
                        .map(|(s, n)| {
                            if visual && *n == 0 {
                                s.clone()
                            } else {
                                format!("{s}×{n}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    push(
                        vec![
                            g.model.clone(),
                            g.arch.as_deref().unwrap_or("?").to_owned(),
                            g.free.to_string(),
                            g.total.to_string(),
                            g.blocked.to_string(),
                            g.max_free.to_string(),
                            where_,
                        ],
                        g.free,
                        g.total,
                        g.blocked,
                    );
                }
            }
            let unit = if resource == "GPU" {
                "cards"
            } else {
                "logical CPUs"
            };
            let source = if estimated {
                "observed estimate"
            } else {
                "Slurm"
            };
            if visual {
                let mut summary = format!("{free}/{total} {unit} free");
                if blocked > 0 {
                    summary.push_str(&format!("   {blocked} off"));
                }
                if total > 0 {
                    let used = total - free - blocked;
                    summary.push_str(&format!(
                        "   {:.0}% used",
                        used as f64 * 100.0 / total as f64
                    ));
                }
                screen.title(&format!("{resource}  ·  {source}"), &summary);
                screen.grid(&headers, body);
            } else {
                writeln!(out, "{resource}  {source}  {free}/{total} {unit} free")?;
                crate::table(out, &headers, body)?;
            }
        }
    }
    out.write_all(screen.output.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Vec<(String, Device)> {
        let host: Host = toml::from_str(
            r#"
kind="slurm"
cpu_models={"@batch"="Processor A", n2="Processor B"}
gpu_models={a="Card A 24GB",b="Card B 48GB"}
"#,
        )
        .unwrap();
        let data = "n1 batch up mixed 2/6/0/8 gpu:a:4 gpu:a:2
n1 shared up mixed 2/6/0/8 gpu:a:4 gpu:a:2
n2 batch up draining 1/0/7/8 gpu:b:4 gpu:b:1
@SPECS
NodeName=n1 CPUEfctv=6 Sockets=1 CoresPerSocket=4 ThreadsPerCore=2 RealMemory=65536
NodeName=n2 Sockets=2 CoresPerSocket=4 ThreadsPerCore=1 RealMemory=65536
";
        let mut result = vec![];
        for name in ["east", "west"] {
            let defaults = parse(data, &host, &Cli::default()).unwrap();
            assert_eq!(defaults.len(), 2);
            assert!(
                defaults
                    .iter()
                    .all(|r| matches!(r, Row::Hardware(d) if d.resource == "GPU"))
            );
            for r in parse(
                data,
                &host,
                &Cli {
                    gpu_cpus: true,
                    ..Default::default()
                },
            )
            .unwrap()
            {
                let Row::Hardware(d) = r else { panic!() };
                result.push((name.into(), d))
            }
        }
        result
    }
    #[test]
    fn merge_hosts_exclude_reserved_cpus_and_deduplicate_shared_nodes() {
        let rows = aggregate(&Cli::default(), sample());
        assert_eq!(rows.len(), 4);
        let card = &rows[0];
        assert_eq!((card.total, card.free, card.max_free), (8, 4, 2));
        let cpu = rows.iter().find(|r| r.model == "Processor A").unwrap();
        assert_eq!((cpu.total, cpu.free, cpu.max_free), (12, 8, 4));
        let off = rows.iter().find(|r| r.model == "Processor B").unwrap();
        assert_eq!((off.total, off.free, off.blocked), (16, 0, 14));
    }
    #[test]
    fn threshold_is_per_machine_not_across_the_cluster() {
        let args = Cli {
            count: std::num::NonZeroUsize::new(3),
            ..Default::default()
        };
        let gpus = sample()
            .into_iter()
            .filter(|(_, d)| d.resource == "GPU")
            .collect();
        assert!(aggregate(&args, gpus).is_empty());
    }
    #[test]
    fn cpu_sample_ignores_guest_ticks() {
        assert_eq!(
            idle_threads("cpu 1 0 0 10 0 0 0 0 1", "cpu 3 0 0 16 0 0 0 0 3", 8).unwrap(),
            6
        );
        assert!(idle_threads("cpu 0", "cpu 1", 8).is_err());
    }
    #[test]
    fn gpu_variants_use_the_most_specific_mapping() {
        let host: Host = toml::from_str(
            r#"
kind="slurm"
gpu_models={card="Base", "@fast/card"="Variant A", "n1/card"="Variant B"}
"#,
        )
        .unwrap();
        assert_eq!(gpu_name(&host, "n1", "fast", "card"), "Variant B");
        assert_eq!(gpu_name(&host, "n2", "shared,fast", "card"), "Variant A");
        assert_eq!(gpu_name(&host, "n3", "shared", "card"), "Base");
        assert_eq!(gpu_name(&host, "n3", "shared", "other"), "other");
    }

    #[test]
    fn reported_memory_does_not_define_a_product() {
        let host: Host = toml::from_str("kind='workstation'").unwrap();
        let args = Cli::default();
        let data =
            "@GPU\n0, A, NVIDIA Card, 0, 23028, 0\n1, B, NVIDIA Card, 0, 24564, 0\n---apps---\n";
        let items = parse(data, &host, &args)
            .unwrap()
            .into_iter()
            .map(|r| {
                let Row::Hardware(d) = r else { panic!() };
                ("desktop".into(), d)
            })
            .collect();
        let groups = aggregate(&args, items);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].model, "Card");
        assert_eq!(groups[0].total, 2);
        assert_eq!(groups[0].locations["desktop"].spec, "varies");
    }

    #[test]
    fn workstation_cpu_and_gpu_counts() {
        let host: Host = toml::from_str("kind='workstation'").unwrap();
        let data = "My CPU\ncpu 1 0 0 10\ncpu 2 0 0 13\n8\n@GPU\n0, A, Test, 2, 8192, 0\n1, B, Test, 1, 8192, 0\n---apps---\nB, 10";
        assert!(!command(&host, &Cli::default()).contains("/proc/stat"));
        let defaults = parse(data, &host, &Cli::default()).unwrap();
        assert_eq!(defaults.len(), 2);
        assert!(
            defaults
                .iter()
                .all(|r| matches!(r, Row::Hardware(d) if d.resource == "GPU"))
        );
        let args = Cli {
            ws_cpus: true,
            ..Default::default()
        };
        let items = parse(data, &host, &args)
            .unwrap()
            .into_iter()
            .map(|r| {
                let Row::Hardware(d) = r else { panic!() };
                ("desktop".into(), d)
            })
            .collect();
        let result = aggregate(&args, items);
        assert_eq!(result.len(), 2);
        assert_eq!((result[0].free, result[0].total), (1, 2));
        assert_eq!((result[1].free, result[1].total), (6, 8));
        assert!(result.iter().all(|g| g.estimated));
    }
}
