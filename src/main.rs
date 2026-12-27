mod config;
mod display;
mod fallback;
mod health;
mod models;
mod nvml;
mod ordering;
mod policy;
mod query;
mod row;
mod storage;
mod transport;
use anyhow::{Context, Result, ensure};
use clap::Parser;
use config::Kind;
use futures_util::{StreamExt, stream};
use std::fmt::Write as _;
use std::time::Instant;
use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
    process::ExitCode,
};

#[derive(Parser, Default)]
#[command(version, about)]
struct Cli {
    #[arg(skip)]
    ordering: ordering::Ordering,
    /// Group CPU and GPU capacity by model across hosts
    #[arg(short='m',long,conflicts_with_all=["mode","mine","identity","stream","direct","last_known"])]
    models: bool,
    /// Show CPU models only
    #[arg(long,requires="models",conflicts_with_all=["gpus","gpu","count"])]
    cpus: bool,
    /// Include CPUs on Slurm GPU nodes in capacity totals
    #[arg(long, conflicts_with_all=["mode","mine","identity","direct","gpus"])]
    gpu_cpus: bool,
    /// Include estimated workstation CPU capacity
    #[arg(long, requires="models", conflicts_with_all=["gpus","gpu","count"])]
    ws_cpus: bool,
    /// Include both GPU-node and workstation CPUs
    #[arg(long, requires="models", conflicts_with_all=["gpus","gpu","count"])]
    all_cpus: bool,
    /// Show GPU models only
    #[arg(long, requires = "models")]
    gpus: bool,
    /// Filter CPU models by a case-insensitive substring
    #[arg(long,requires="models",conflicts_with_all=["gpus","gpu","count"])]
    cpu: Option<String>,
    /// Color policy (always also enables terminal layout)
    #[arg(long, value_enum, default_value="auto", conflicts_with_all=["json","plain","init","submit"])]
    color: display::Color,
    /// Match colors to the terminal background
    #[arg(long, value_enum, default_value="dark", conflicts_with_all=["json","plain","init","submit"])]
    theme: display::Theme,
    /// Use the terminal layout even when piping output
    #[arg(long,conflicts_with_all=["plain","json","init","submit"])]
    pretty: bool,
    /// Use plain tables without terminal styling
    #[arg(long,conflicts_with_all=["json","init","submit"])]
    plain: bool,
    /// Set terminal layout width (implies --pretty)
    #[arg(long, value_parser=clap::value_parser!(u16).range(32..=512),conflicts_with_all=["plain","json","init","submit"])]
    width: Option<u16>,
    /// Show GPU capacity and ownership per partition
    #[arg(short, long, group = "mode")]
    all: bool,
    /// Show running GPU allocations by partition and QoS
    #[arg(short, long, group = "mode")]
    qos: bool,
    /// Report association and QoS limits for configured identities
    #[arg(long, group = "mode")]
    limits: bool,
    /// Probe connectivity, scheduler or GPU, and configured storage
    #[arg(long, group = "mode")]
    health: bool,
    /// Filter user and QoS summaries to configured identities
    #[arg(long,conflicts_with_all=["init","health","submit","direct","last_known","free","nodes","gpu","count"])]
    mine: bool,
    /// Focus on one configured identity without switching SSH credentials
    #[arg(long,conflicts_with_all=["init","health","submit","direct","last_known","free","nodes","gpu","count"])]
    identity: Option<String>,
    /// Read the last Slurm resource snapshot offline
    #[arg(long,conflicts_with_all=["mode","direct","refresh"])]
    last_known: bool,
    /// Read GPU telemetry through configured fallback routes (no Slurm)
    #[arg(long, conflicts_with = "mode")]
    direct: bool,
    /// Print per-host and total wall time to stderr
    #[arg(long,conflicts_with_all=["init","submit"])]
    timing: bool,
    /// Print each host as soon as its query finishes
    #[arg(long,conflicts_with_all=["init","submit","json"])]
    stream: bool,
    /// Query deadline per host in seconds
    #[arg(long,conflicts_with_all=["init","submit"])]
    timeout: Option<std::num::NonZeroU32>,
    /// Disable vq-managed SSH connection sharing
    #[arg(long,conflicts_with_all=["init","submit"])]
    no_mux: bool,
    /// Reuse a snapshot for SECONDS (0 disables caching)
    #[arg(long,value_name="SECONDS",conflicts_with_all=["init","submit"])]
    cache_ttl: Option<u64>,
    /// Bypass cached reads, still updating enabled caches
    #[arg(long,conflicts_with_all=["init","submit"])]
    refresh: bool,
    /// Override VQ_CONFIG or the per-user config
    #[arg(long)]
    config: Option<PathBuf>,
    /// Create a sample config without overwriting
    #[arg(long, group = "mode", conflicts_with = "targets")]
    init: bool,
    /// Show individual Slurm nodes
    #[arg(short, long, conflicts_with = "mode")]
    nodes: bool,
    /// Show only rows with potentially free GPUs
    #[arg(short, long, conflicts_with = "mode")]
    free: bool,
    /// Match a GPU model substring, ignoring case
    #[arg(short, long, conflicts_with = "mode")]
    gpu: Option<String>,
    /// Require this many matching free GPUs on a single machine
    #[arg(short, long, conflicts_with = "mode")]
    count: Option<std::num::NonZeroUsize>,
    /// Summarize running Slurm jobs by user
    #[arg(short, long, group = "mode")]
    users: bool,
    /// Output structured data for each host
    #[arg(long,conflicts_with_all=["submit","init"])]
    json: bool,
    /// List my Slurm jobs
    #[arg(short, long, group = "mode")]
    jobs: bool,
    /// Run sbatch on CLUSTER with arguments after --
    #[arg(long,group="mode",requires_all=["cwd","targets"],value_name="CLUSTER")]
    submit: Option<String>,
    /// Working directory on the submission host
    #[arg(long, requires = "submit")]
    cwd: Option<String>,
    /// Host names (default all), or sbatch arguments when submitting
    targets: Vec<String>,
}

impl Cli {
    fn include_gpu_cpus(&self) -> bool {
        self.gpu_cpus || self.all_cpus
    }
    fn include_ws_cpus(&self) -> bool {
        self.ws_cpus || self.all_cpus
    }
    fn visual(&self) -> bool {
        self.pretty
            || self.color == display::Color::Always
            || self.width.is_some()
            || (!self.plain
                && !self.json
                && io::stdout().is_terminal()
                && std::env::var("TERM").as_deref() != Ok("dumb"))
    }
    fn matches_model(&self, name: &str) -> bool {
        self.gpu.as_ref().is_none_or(|needle| {
            needle.is_empty()
                || name
                    .as_bytes()
                    .windows(needle.len())
                    .any(|s| s.eq_ignore_ascii_case(needle.as_bytes()))
        })
    }
}

fn table(out: &mut impl Write, headers: &[&str], rows: Vec<Vec<String>>) -> io::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut widths: Vec<_> = headers.iter().map(|s| s.len()).collect();
    for row in &rows {
        for (w, value) in widths.iter_mut().zip(row) {
            *w = (*w).max(value.chars().count())
        }
    }
    let header = headers.iter().map(|&s| s.to_string()).collect();

    let mut line = String::new();
    for row in std::iter::once(header).chain(rows) {
        line.clear();
        for (s, &w) in row.iter().zip(&widths) {
            write!(line, "{s:w$}  ").expect("formatting into a string");
        }
        writeln!(out, "{}", line.trim_end())?;
    }
    Ok(())
}

fn submit_command(dir: &str, args: &[String]) -> String {
    let dir = dir
        .strip_prefix("~/")
        .map(|d| format!("./{d}"))
        .unwrap_or_else(|| dir.to_owned());
    format!(
        "cd -- {} && sbatch {}",
        shell_words::quote(&dir),
        shell_words::join(args)
    )
}

async fn execute(mut args: Cli) -> Result<ExitCode> {
    let start = Instant::now();
    if args.identity.is_some() {
        args.mine = true;
    }
    if args.mine && !(args.jobs || args.all || args.qos || args.limits) {
        args.users = true;
    }
    let path = config::path(args.config.take())?;
    if args.init {
        config::init(&path).with_context(|| format!("cannot create {}", path.display()))?;
        println!("Created {}", path.display());
        return Ok(ExitCode::SUCCESS);
    }
    if args.models {
        args.ordering = ordering::Ordering::load(&path)?;
    }
    let hosts = config::read(&path).with_context(|| path.display().to_string())?;
    if let Some(name) = args.submit {
        let h = hosts.get(&name).context("unknown submission host")?;
        ensure!(
            matches!(h.kind, Kind::Slurm { .. }),
            "submission requires a Slurm host"
        );
        let command = submit_command(args.cwd.as_deref().context("missing --cwd")?, &args.targets);
        let response = transport::run(h.host.as_deref().unwrap_or(&name), h, &command, 60, false)
            .await
            .context("check vq -j before retrying submission")?;
        print!("{response}");
        return Ok(ExitCode::SUCCESS);
    }
    let mut selected = IndexMap::new();
    for name in if args.targets.is_empty() {
        hosts.keys().collect::<Vec<_>>()
    } else {
        args.targets.iter().collect()
    } {
        let h = hosts
            .get(name)
            .with_context(|| format!("unknown host {name}"))?;
        if args.models
            && !models::want_gpu(&args)
            && !args.include_ws_cpus()
            && matches!(h.kind, Kind::Workstation { .. })
        {
            continue;
        }
        if (args.direct || args.last_known)
            && args.targets.is_empty()
            && !matches!(&h.kind,Kind::Slurm{fallback_nodes,..} if !fallback_nodes.is_empty())
        {
            continue;
        }
        if let Some(user) = &args.identity
            && !matches!(&h.kind,Kind::Slurm{users,..} if users.contains(user))
        {
            ensure!(
                args.targets.is_empty(),
                "identity {user} is not configured on {name}"
            );
            continue;
        }
        if !(args.jobs || args.users || args.all || args.qos || args.limits)
            || matches!(h.kind, Kind::Slurm { .. })
        {
            selected.insert(name, h);
        }
    }
    ensure!(
        args.models || !selected.is_empty(),
        "no Slurm host selected"
    );
    let selected = selected.into_iter().collect::<Vec<_>>();
    let args = &args;
    let mut pending = stream::iter(
        selected
            .iter()
            .enumerate()
            .map(|(i, &(name, h))| async move {
                let start = Instant::now();
                let result = query::query(name, h, args).await;
                (i, name, h, result, start.elapsed())
            }),
    )
    .buffer_unordered(10);
    let mut done = Vec::with_capacity(selected.len());
    let mut failed = false;
    while let Some((i, name, h, result, elapsed)) = pending.next().await {
        if args.timing {
            let source = result.as_ref().map_or("error", |(_, s)| *s);
            eprintln!(
                "{name:<16} {:>8.1} ms  {source}",
                elapsed.as_secs_f64() * 1000.0
            );
        }
        failed |= result.as_ref().map_or(true, |(rows, _)| {
            rows.iter().any(|row| {
                matches!(
                    row,
                    row::Row::Health { healthy: false, .. }
                        | row::Row::Observation { error: Some(_), .. }
                        | row::Row::Observation {
                            slurm_error: Some(_),
                            ..
                        }
                )
            })
        });
        let rows = result.map(|(rows, _)| rows);
        if args.stream {
            if rows.as_ref().is_ok_and(Vec::is_empty) {
                writeln!(io::stdout(), "{name}  (no matches)")?;
            } else {
                render(args, vec![(name, h)], vec![rows])?;
            }
            io::stdout().flush()?;
        } else {
            done.push((i, rows));
        }
    }
    drop(pending);
    if !args.stream {
        done.sort_unstable_by_key(|v| v.0);
        render(args, selected, done.into_iter().map(|v| v.1).collect())?;
    }
    if args.timing {
        eprintln!(
            "{:<16} {:>8.1} ms",
            "total",
            start.elapsed().as_secs_f64() * 1000.0
        )
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn render(
    args: &Cli,
    selected: Vec<(&String, &config::Host)>,
    results: Vec<Result<query::Rows>>,
) -> Result<()> {
    let mut out = io::stdout().lock();
    if args.models {
        return models::render(args, selected, results, &mut out);
    }
    if args.json {
        let mut data = IndexMap::new();
        let mut errors = IndexMap::new();
        for ((name, _), result) in selected.into_iter().zip(results) {
            match result {
                Ok(rows) => {
                    data.insert(name, rows);
                }
                Err(e) => {
                    errors.insert(name, format!("{e:#}"));
                }
            }
        }
        #[derive(serde::Serialize)]
        struct Report<'a> {
            hosts: IndexMap<&'a String, query::Rows>,
            errors: IndexMap<&'a String, String>,
        }
        serde_json::to_writer(
            &mut out,
            &Report {
                hosts: data,
                errors,
            },
        )?;
        writeln!(out)?;
        return Ok(());
    }
    if args.visual() {
        let mut screen = display::Screen::new(args);
        for ((name, _), result) in selected.into_iter().zip(results) {
            match result {
                Ok(rows) => screen.host(name, &rows, args),
                Err(e) => eprintln!("{name}: {e:#}"),
            }
        }
        out.write_all(screen.output.as_bytes())?;
        return Ok(());
    }
    if args.last_known {
        writeln!(out, "LAST KNOWN SLURM SNAPSHOT  (offline, not current)")?;
    }
    let mut observed = vec![];
    let mut clusters = vec![];
    let mut stations = vec![];
    let mut status = ExitCode::SUCCESS;
    for ((name, h), result) in selected.into_iter().zip(results) {
        match result {
            Err(e) => {
                eprintln!("{name}: {e:#}");
                status = ExitCode::FAILURE
            }
            Ok(rows) => {
                let dest = if args.health || matches!(h.kind, Kind::Slurm { .. }) {
                    &mut clusters
                } else {
                    &mut stations
                };
                let mut first = true;
                for row in rows {
                    if let row::Row::Observation {
                        node,
                        devices,
                        error,
                        last_slurm_age_s,
                        ..
                    } = row
                    {
                        let label = format!("{name}/{node}");
                        if first && let Some(age) = last_slurm_age_s {
                            eprintln!("{name}: last successful Slurm observation {age}s ago");
                        }
                        first = false;
                        if devices.is_empty() {
                            let state = if let Some(e) = error {
                                eprintln!("{label}: {e}");
                                "UNKNOWN"
                            } else {
                                "no matches"
                            };
                            observed.push(vec![
                                label,
                                "-".into(),
                                "-".into(),
                                state.into(),
                                "-".into(),
                                "-".into(),
                            ]);
                        } else {
                            for d in devices {
                                let mut fields = d.cells();
                                fields.insert(0, label.clone());
                                observed.push(fields);
                            }
                        }
                        continue;
                    }
                    let mut cells = row.cells();
                    cells.insert(0, name.clone());
                    dest.push(cells)
                }
            }
        }
    }
    if observed.is_empty()
        && clusters.is_empty()
        && stations.is_empty()
        && status == ExitCode::SUCCESS
    {
        if args.jobs || args.users {
            writeln!(out, "No active jobs")?
        } else if args.free || args.count.is_some() {
            writeln!(out, "No matching free GPUs detected")?
        } else if args.gpu.is_some() {
            writeln!(out, "No matching GPUs")?
        }
    }
    if args.health {
        table(
            &mut out,
            &[
                "HOST", "ACCESS", "SLURM", "GPU", "STORAGE", "LAST OK", "STATUS",
            ],
            clusters,
        )?;
    } else if args.all || args.qos {
        let headers = [
            "HOST",
            "PARTITION",
            "GPU MODELS",
            "FREE",
            "MINE",
            "OTHER",
            "BLOCKED",
            "TOTAL",
            "QOS (GPU)",
        ];
        if !args.qos {
            for row in &mut clusters {
                row.pop();
            }
        }
        table(
            &mut out,
            if args.qos {
                &headers[..]
            } else {
                &headers[..headers.len() - 1]
            },
            clusters,
        )?;
    } else if args.limits {
        table(
            &mut out,
            &[
                "HOST",
                "USER",
                "SCOPE",
                "NAME",
                "PARTITION",
                "GPU",
                "RUN/MAX",
                "SUBMIT MAX",
                "LICENSES USED",
                "TRES/USER OR GROUP",
                "TRES/JOB",
                "ALLOWED QOS",
            ],
            clusters,
        )?;
    } else if args.users {
        table(
            &mut out,
            &["HOST", "USER", "RUN", "PEND", "CPUS", "GPUS"],
            clusters,
        )?;
    } else if args.jobs {
        table(
            &mut out,
            &[
                "HOST",
                "USER",
                "ACCOUNT",
                "QOS",
                "JOBID",
                "PARTITION",
                "ST",
                "TIME",
                "NODE/REASON",
                "NAME",
            ],
            clusters,
        )?;
    } else {
        let separate = !clusters.is_empty() && !stations.is_empty();
        table(
            &mut out,
            &[
                "HOST",
                "PARTITION",
                "GPU FREE/TOTAL",
                "CPU ALLOC/TOT",
                if args.nodes {
                    "NODE STATE"
                } else {
                    "FREE BY NODE / FLAGS"
                },
            ],
            clusters,
        )?;
        if separate {
            writeln!(out)?
        }
        table(
            &mut out,
            &["HOST", "ID", "GPU", "STATE", "VRAM MiB USED/TOT", "UTIL"],
            stations,
        )?;
    }
    if !observed.is_empty() {
        writeln!(out, "LIVE GPU TELEMETRY  (Slurm allocation unknown)")?;
        table(
            &mut out,
            &[
                "HOST/NODE",
                "ID",
                "GPU",
                "STATE",
                "VRAM MiB USED/TOT",
                "UTIL",
            ],
            observed,
        )?;
    }
    Ok(())
}

use indexmap::IndexMap;
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<ExitCode> {
    if std::env::args_os().len() == 2
        && std::env::args_os()
            .nth(1)
            .is_some_and(|s| s == "--nvml-probe")
    {
        use std::os::unix::process::CommandExt;
        match nvml::snapshot() {
            Ok(data) => {
                print!("NVML\n{data}");
                return Ok(ExitCode::SUCCESS);
            }
            Err(_) => {
                return Err(std::process::Command::new("sh")
                    .args(["-c", query::GPU])
                    .exec()
                    .into());
            }
        }
    }
    match execute(Cli::parse()).await {
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            Ok(ExitCode::SUCCESS)
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn submission_requires_directory_and_args() {
        assert!(Cli::try_parse_from(["vq", "--submit", "test", "job.sh"]).is_err());
        assert!(Cli::try_parse_from(["vq", "--submit", "test", "--cwd", "."]).is_err());
        let args = Cli::try_parse_from([
            "vq", "--submit", "test", "--cwd", ".", "--", "-p", "batch", "job.sh",
        ])
        .unwrap();
        assert_eq!(args.targets, ["-p", "batch", "job.sh"]);
    }
    #[test]
    fn submit_quotes_arguments() {
        let cmd = submit_command("~/my dir", &["job; echo.sh".into(), "$(false)".into()]);
        assert_eq!(cmd, "cd -- './my dir' && sbatch 'job; echo.sh' '$(false)'");
    }
    #[test]
    fn modes_conflict() {
        assert!(Cli::try_parse_from(["vq", "-fj"]).is_err());
    }
}
