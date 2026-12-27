# vq

See which GPUs might be available across Slurm clusters and NVIDIA workstations
from one terminal. Query multiple hosts in parallel, check your Slurm jobs, or
submit an existing batch script over SSH.

```text
$ vq -f
HOST     PARTITION  GPU FREE/TOTAL  CPU ALLOC/TOT  FREE BY NODE / FLAGS
cluster  batch      a100 3/8        40/128         node01=1 node02=2

HOST     ID  GPU       STATE  VRAM MiB USED/TOT  UTIL
desktop  0   RTX 4090  idle?  240/24564          1%
```

## Quick start

Install on Linux with a current stable Rust toolchain.

```sh
cargo install --git https://github.com/daylight-00/vq --locked
vq --init
```

Make sure Cargo's bin directory is on your PATH. The compiled CLI uses
GNU timeout on the client and OpenSSH for remote hosts. No Rust installation
is needed on queried machines.

Edit `~/.config/vq/config.toml` before querying. The [starter file](example.toml)
enables only a local NVIDIA workstation. Remove that section if you only
use remote hosts. For a cluster and a remote desktop, try

```toml
[cluster]
kind = "slurm"
host = "my-login"
exclude = ["maintenance", "debug"]

[desktop]
kind = "workstation"
host = "my-gpu-box"
idle_memory_mib = 1024
idle_util_pct = 10
```

Section names are CLI targets. Each host defaults to its section name.
Use an OpenSSH alias or `user@hostname` for remote access, or `host = local`
to execute on this machine. Configure authentication in OpenSSH. Test
`ssh -o BatchMode=yes my-login sinfo` to verify noninteractive access.
Slurm hosts need sinfo with GresUsed, squeue and optionally sbatch.
Workstations need nvidia-smi. Remote commands run in a POSIX-compatible shell.

Config lookup follows this order, starting with the highest priority.

1. `vq --config PATH`
2. `VQ_CONFIG`
3. `$XDG_CONFIG_HOME/vq/config.toml` or `~/.config/vq/config.toml`

If the default TOML file is absent, vq also looks for a legacy `hosts.ini`
in the same directory. Use `vq --config ~/other.toml --init` to create a separate profile.
Initialization never overwrites a file. Keep personal settings outside the checkout.

## Query

```sh
vq                         # all configured hosts
vq -f                      # partitions and cards with possible free GPUs
vq -n cluster              # one row per Slurm node
vq cluster desktop         # selected hosts
vq -j                      # your jobs on all configured Slurm clusters
vq -j cluster              # your jobs on one cluster
vq -u                      # running jobs, CPUs and GPUs by Slurm user
vq -fn -g a100 -c 2        # nodes with at least two free A100 GPUs
vq -f --json               # machine-readable results
```

The model filter (`-g`) matches a case-insensitive substring. The count
filter (`-c`) checks free cards on each machine before grouping. It can
combine models unless you specify a model filter. Use `-n` for node names.
Set `NO_COLOR=1` to disable colored headings in interactive terminals.

The user summary uses `scontrol show job -o` and includes only running jobs
visible to your account. GPU counts use the aggregate gres/gpu allocation.

With `--json`, stdout contains a single object with `hosts` and `errors`
keyed by configured host name. Successful hosts map to arrays of records
with kind slurm, workstation, job or user. Failed hosts map to messages
in errors and the command exits with status 1. For example,

```sh
vq -fn --json | jq '.hosts.cluster[] | {node, gpus}'
```

Slurm counts come from configured GPU resources minus allocated resources.
Candidates require an up partition, an idle or mixed node and idle CPUs.
Shared nodes count once under their combined partition names. The optional
exclude array filters partitions from resource queries only.
CPU totals can include reserved cores. Account limits, memory, reservations,
priority and queue policy can still prevent a job from starting.

On workstations, compute means a compute process was detected. The idle?
estimate requires no detected compute process and both memory use and GPU
utilization strictly below the configured limits. Defaults are 1024 MiB and
10 percent. This snapshot does not reserve a device.

If one host fails, the others still report results. In text mode errors go to stderr and
the command exits with status 1.

## Submit an existing script

```sh
vq --submit cluster --cwd . -- --version
vq --submit cluster --cwd projects/example -- -p batch job.sh
```

The first command checks sbatch. The second submits a real job. Paths are
absolute or relative to the remote home directory (current directory for
local execution). Arguments after -- pass to sbatch. Prepare the script,
data and environment on the target first. If the connection drops, check
vq -j and Slurm accounting before retrying.

## Development

Tests use synthetic data and require no cluster access.

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```
