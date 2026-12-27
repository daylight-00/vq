use crate::{
    Cli,
    config::{Host, Kind},
    query::Rows,
    row::Row,
    storage, transport,
};
use anyhow::Result;

pub async fn check(name: &str, h: &Host, args: &Cli) -> Result<(Rows, &'static str)> {
    let host = h.host.as_deref().unwrap_or(name);
    let cluster = matches!(h.kind, Kind::Slurm { .. });
    let mut script = String::from("echo VQ_ACCESS\n");
    if cluster {
        script.push_str("if timeout 4 scontrol ping | grep -q 'is UP'; then echo VQ_SLURM; fi\n");
    } else {
        script.push_str("if timeout 4 nvidia-smi -L | grep -q '^GPU '; then echo VQ_GPU; fi\n");
    }
    if let Some(path) = &h.storage_path {
        script.push_str(&format!(
            "if timeout 4 test -d {}; then echo VQ_STORAGE; fi\n",
            shell_words::quote(path)
        ));
    }
    let timeout = args.timeout.or(h.timeout).map_or(15, |t| t.get());
    let result = transport::run(host, h, &script, timeout, !args.no_mux).await;
    let data = match result {
        Ok(data) => data,
        Err(e) => {
            eprintln!("{name}: {e:#}");
            String::new()
        }
    };
    let has = |tag: &str| data.lines().any(|l| l == tag);
    let connected = has("VQ_ACCESS");
    let status = |enabled: bool, key: &str| -> String {
        if !enabled {
            "-"
        } else if !connected {
            "UNKNOWN"
        } else if has(key) {
            "OK"
        } else {
            "FAILED"
        }
        .into()
    };
    let access = if !connected {
        "FAILED"
    } else if host == "local" {
        "LOCAL"
    } else {
        "SSH"
    }
    .into();
    let slurm = status(cluster, "VQ_SLURM");
    let gpu = status(!cluster, "VQ_GPU");
    let storage = status(h.storage_path.is_some(), "VQ_STORAGE");
    let healthy = connected
        && ![&slurm, &gpu, &storage]
            .iter()
            .any(|s| s.as_str() == "FAILED");
    let history = storage::cache(host, &format!("health:{cluster}:{:?}", h.storage_path)).ok();
    let last_ok_s = if healthy {
        if let Some(p) = history {
            let _ = storage::store(&p, "");
        }
        Some(0)
    } else {
        history.and_then(|p| {
            Some(
                p.metadata()
                    .ok()?
                    .modified()
                    .ok()?
                    .elapsed()
                    .ok()?
                    .as_secs(),
            )
        })
    };
    Ok((
        vec![Row::Health {
            access,
            slurm,
            gpu,
            storage,
            last_ok_s,
            healthy,
        }],
        "health",
    ))
}
