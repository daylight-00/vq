mod config;
mod query;
mod row;
use anyhow::{Context, Result, ensure};
use clap::Parser;
use config::Kind;
use rayon::prelude::*;
use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
    process::ExitCode,
};

#[derive(Parser, Default)]
#[command(version, about)]
struct Cli {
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
    fn matches_model(&self, name: &str) -> bool {
        self.gpu.as_ref().is_none_or(|needle| {
            name.to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase())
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
    let color = io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    for (i, row) in std::iter::once(header).chain(rows).enumerate() {
        let line = row
            .iter()
            .zip(&widths)
            .map(|(s, &w)| format!("{s:w$}"))
            .collect::<Vec<_>>()
            .join("  ");
        if color && i == 0 {
            writeln!(out, "\x1b[1;36m{}\x1b[0m", line.trim_end())?
        } else {
            writeln!(out, "{}", line.trim_end())?;
        }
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

fn execute(mut args: Cli) -> Result<ExitCode> {
    let path = config::path(args.config.take())?;
    if args.init {
        config::init(&path).with_context(|| format!("cannot create {}", path.display()))?;
        println!("Created {}", path.display());
        return Ok(ExitCode::SUCCESS);
    }
    let hosts = config::read(&path).with_context(|| path.display().to_string())?;
    if let Some(name) = args.submit {
        let h = hosts.get(&name).context("unknown submission host")?;
        ensure!(
            matches!(h.kind, Kind::Slurm { .. }),
            "submission requires a Slurm host"
        );
        let command = submit_command(args.cwd.as_deref().context("missing --cwd")?, &args.targets);
        let response = query::run(h.host.as_deref().unwrap_or(&name), &command, 60)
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
        if !(args.jobs || args.users) || matches!(h.kind, Kind::Slurm { .. }) {
            selected.insert(name, h);
        }
    }
    ensure!(!selected.is_empty(), "no Slurm host selected");
    let selected = selected.into_iter().collect::<Vec<_>>();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(selected.len().min(10))
        .build()?;
    let results = pool.install(|| {
        selected
            .par_iter()
            .map(|(name, h)| query::query(name, h, &args))
            .collect::<Vec<_>>()
    });
    let mut out = io::stdout().lock();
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
        let success = errors.is_empty();
        serde_json::to_writer(&mut out, &serde_json::json!({"hosts":data,"errors":errors}))?;
        writeln!(out)?;
        return Ok(if success {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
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
                let dest = if matches!(h.kind, Kind::Slurm { .. }) {
                    &mut clusters
                } else {
                    &mut stations
                };
                for row in rows {
                    let mut cells = row.cells();
                    cells.insert(0, name.clone());
                    dest.push(cells)
                }
            }
        }
    }
    if clusters.is_empty() && stations.is_empty() && status == ExitCode::SUCCESS {
        if args.jobs || args.users {
            writeln!(out, "No active jobs")?
        } else if args.free || args.count.is_some() {
            writeln!(out, "No matching free GPUs detected")?
        } else if args.gpu.is_some() {
            writeln!(out, "No matching GPUs")?
        }
    }
    if args.users {
        table(
            &mut out,
            &["HOST", "USER", "JOBS", "CPUS", "GPUS"],
            clusters,
        )?;
    } else if args.jobs {
        table(
            &mut out,
            &[
                "HOST",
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
    Ok(status)
}

use indexmap::IndexMap;
fn main() -> Result<ExitCode> {
    match execute(Cli::parse()) {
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
