use crate::{config::Host, storage};
use anyhow::{Context, Result, bail, ensure};
use std::process::Stdio;
use tokio::process::Command;

pub async fn run(
    host: &str,
    config: &Host,
    command: &str,
    timeout: u32,
    reuse: bool,
) -> Result<String> {
    let mut cmd = Command::new("timeout");
    cmd.args(["-k", "2", &timeout.to_string()]);
    if host == "local" {
        cmd.args(["sh", "-c", command]);
    } else {
        cmd.args(["ssh", "-T", "-oBatchMode=yes", "-oConnectTimeout=6"]);
        if reuse && config.ssh_multiplex.unwrap_or(true) && config.ssh_persist != Some(0) {
            match storage::socket(host) {
                Ok(path) => {
                    cmd.arg("-oControlMaster=auto")
                        .arg(format!(
                            "-oControlPersist={}",
                            config.ssh_persist.unwrap_or(60)
                        ))
                        .arg("-S")
                        .arg(path);
                }
                Err(e) => eprintln!("{host}: connection reuse unavailable: {e}"),
            }
        }
        cmd.args(["--", host, command]);
    }
    let out = cmd
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .output()
        .await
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
