use crate::{
    Cli,
    config::Host,
    query::{self, Rows},
    row::Row,
    transport,
};
use anyhow::Result;
use futures_util::{StreamExt, stream};
use indexmap::IndexMap;

// Only this fixed read-only probe crosses the second SSH hop.
// Never forward a submission, user command or agent to a compute node.
pub async fn observe(
    via: &str,
    nodes: &IndexMap<String, String>,
    host: &Host,
    args: &Cli,
    timeout: u32,
    age: Option<u64>,
    reason: Option<String>,
) -> Result<(Rows, &'static str)> {
    let reason = reason.as_deref();
    let rows = stream::iter(nodes.iter().map(|(node, target)| async move {
        let cmd = shell_words::join([
            "ssh",
            "-T",
            "-a",
            "-oBatchMode=yes",
            "-oStrictHostKeyChecking=yes",
            "-oConnectTimeout=10",
            "--",
            target,
            query::GPU,
        ]);
        let result = transport::run(via, host, &cmd, timeout, !args.no_mux)
            .await
            .and_then(|data| query::workstation(&data, 1024, 10, args));
        let (devices, error) = match result {
            Ok(devices) => (devices, None),
            Err(e) => (vec![], Some(format!("{e:#}"))),
        };
        Row::Observation {
            node: node.clone(),
            devices,
            error,
            slurm_error: reason.map(String::from),
            last_slurm_age_s: age,
        }
    }))
    .buffered(8)
    .collect()
    .await;
    Ok((rows, "direct"))
}
