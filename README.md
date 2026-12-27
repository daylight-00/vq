# vq

See which GPUs might be available across Slurm clusters and NVIDIA workstations
from one terminal. Query multiple hosts in parallel, check your Slurm jobs, or
submit an existing batch script over SSH.

```text
$ vq --gpu-cpus
▎cluster                                  GPU 5/8  ████████░░░░  3 free
PARTITION  MODEL  LOAD    USED  FREE     CPU  FREE ON / FLAGS
────────────────────────────────────────────────────────────────────────
batch      a100   ████░░   5/8     3  40/128  node01×1 node02×2

▎desktop                                               1/1 possibly idle
ID  MODEL     STATE   VRAM MiB  UTIL  GPU USE
────────────────────────────────────────────────────────────────────────
 0  RTX 4090  idle?  240/24564    1%  █░░░░░░░░░
```

## Terminal views

Interactive terminals use a width-aware layout. For Slurm GPU and model bars,
█ means allocated, ░ means available and × means blocked. Load colors range
from green through yellow and orange to red. Rows with no free capacity
use a gray model name and a muted load bar. Positive FREE counts have a contrasting background.
Each nonempty state gets at least one cell in a rounded bar. The numbers next
to them give exact counts. CPU counts show allocated / total logical CPUs.
By default CPU capacity includes only Slurm nodes with no configured GPU
GRES, even in mixed partitions. Use `--gpu-cpus` to include GPU nodes.
In the standard JSON view, excluded CPUs contribute zero to both counts.
GPU availability still checks idle CPUs on each node. Job and user views
always include all allocated CPUs.

Workstation bars show measured memory use and utilization. Filtered headers
summarize only the rows shown.

- `vq -n` expands partitions into a node tree.
- `vq -j` groups jobs by state. Terminals at least 100 columns wide also
  show CPU count, GRES and priority. Account appears at 108 columns.
- `vq -u` marks monitored users with ★ and shows GPUs per node. Jobs
  spanning multiple nodes appear once under multi. Wide matrices split
  into pages with the same user totals. Only nodes with visible running
  GPU jobs appear. Each page's Total row covers all displayed users.

```text
$ vq -u cluster
▎cluster  5 GPUs   3 mine   1 pending   ★ yours  ───────────────
USER     RUN  PD  CPU  GPU  node01  node02
★ alice    1   0   24    3       3       ·
bob        1   1   16    2       ·       2
Total      2   1   40    5       3       2
```

Pipes and redirected files default to plain tables. Use `--plain` for
those tables in a terminal, `--pretty` to force the terminal layout in a
pipe, or `--width 100` to choose a width (32–512 columns). For example,
`watch -n 30 'vq --pretty -f'` refreshes the filtered overview.
The default dark palette supports true color (`COLORTERM=truecolor` or
`24bit`), 256 colors and basic ANSI. Use `vq -m --theme light` on a light
background. `NO_COLOR=1` or `--color never` disables styling.
`--color always` overrides `NO_COLOR` and enables the terminal layout even
in a pipe. JSON stays independent of terminal width and styling.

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
Slurm hosts need sinfo with GresUsed, tr and squeue. User summaries need
scontrol and awk. Submissions require sbatch.
Remote workstations need nvidia-smi. Remote commands run in a POSIX-compatible shell.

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


The user summary uses visible running and pending job records from
`scontrol show job -o`. CPU and GPU usage count running records only.
Array tasks can be grouped by Slurm. GPU counts use aggregate gres/gpu
allocations to avoid double counting typed resources.

With `--json`, stdout contains a single object with `hosts` and `errors`
keyed by configured host name. Successful hosts map to arrays of records
with a kind field identifying the record type. Failed hosts map to messages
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

## Availability by hardware model

```sh
vq -m                      # group CPU and GPU models across hosts
vq -mf                     # models with free capacity
vq -mn                     # individual nodes, CPU topology and configured RAM
vq -m --cpu epyc           # match a CPU model substring
vq -m --cpus               # CPUs on dedicated CPU nodes
vq -m --cpus --gpu-cpus    # also include CPUs on Slurm GPU nodes
vq -m --cpus --ws-cpus     # also include workstation CPU estimates
vq -m --all-cpus           # all CPU sources plus GPU inventory
vq -m --gpus               # GPU inventory only
vq -m -g a100 -c 4         # four free cards of the same model on one machine
vq -m --json               # models and errors, with per-node locations
```

```text
GPU  Slurm  4/16 cards free
MODEL                  ARCH    FREE  TOTAL  OFF  MAX  WHERE
NVIDIA A100 PCIe 80GB  Ampere     4     16    0    2  east/train×2 west/batch×2
```

Here no single node can supply four cards. MAX is the largest free count
on one node. OFF counts unallocated units excluded by node state or lack
of CPU capacity. WHERE shows free counts by host and partition. In terminal
views, a model with free capacity lists only locations with availability.
Otherwise the listed locations have no free units. Shared
nodes count once. Filters change the scope of totals. With -f, totals cover
the displayed models, including their busy nodes. The count filter selects
qualifying nodes before summing.

Slurm reports GPU resource labels and may omit CPU model names. Supply
verified mappings per host in your private configuration. For CPUs the
lookup order is node, @partition, then *. For GPUs, vq checks
`node/type`, then `@partition/type` in displayed partition order, then `type`.
Use the Slurm GRES type for scheduler data. For workstation and fallback
telemetry, use the driver model without the leading `NVIDIA `. Fallback
nodes also support `node/model`.

Use the same label for the same product across hosts. Include nominal VRAM
and variants such as SXM or PCIe when known. Leave uncertain details out.
These labels describe hardware and do not guarantee identical numerical
results. Model lookup uses local configuration without probing compute nodes
or submitting jobs.

```toml
[east]
kind = "slurm"
cpu_models = { n01 = "AMD EPYC 7542", "@train" = "AMD EPYC 9354" }
[east.gpu_models]
a100 = "NVIDIA A100 80GB"
"@train/a100" = "NVIDIA A100 SXM4 80GB"
"n01/a100" = "NVIDIA A100 PCIe 80GB"

[desktop]
kind = "workstation"
host = "local"
cpu_models = { local = "AMD Ryzen 5 2600" }
gpu_models = { "RTX A5000" = "NVIDIA RTX A5000 24GB" }
```

In a legacy INI section, use `cpu_models = n01:AMD EPYC 7542 | @train:AMD EPYC 9354`.
Missing CPU names are marked ? with host-specific topology and feature labels.
A topology such as 2×32C/2T means two sockets, 32 cores per socket and two
threads per core. RAM is Slurm RealMemory, rounded down to GiB. CPU totals
use CPUEfctv where available and CPUTot otherwise. Free capacity does not
guarantee immediate scheduling or permission to submit CPU-only work.

Linux workstations use /proc/cpuinfo, a 200 ms /proc/stat sample and
nvidia-smi. The CPU estimate is the idle fraction times online logical CPUs,
rounded down. Unmapped GPUs keep their reported name or GRES type.
Driver-reported MiB appear in `-mn` and JSON for observed cards. Differences
such as ECC overhead do not split a model group. The per-node spec reads
`varies` when devices in that group report different specs.
Estimates stay separate from scheduler allocations. A configured fallback
can provide estimated GPU counts during outages. CPU counts require the
controller. Cross-host grouping cannot be combined with --stream.

### Fixed model order

By default, `vq -m` sorts each section by free capacity. To keep rows in
a stable order, put `config.order.toml` beside `config.toml` or
`hosts.order.toml` beside `hosts.ini`. Use full model labels, ignoring case.

```toml
gpu_arch = ["Hopper", "Ampere"]
cpu_arch = [["Genoa", "Sapphire Rapids"], ["Rome"]]

[gpu]
"NVIDIA A100 PCIe 80GB" = { arch="Ampere", sm=108, vram_gb=80 }

[cpu]
"AMD EPYC 7542" = { arch="Rome", cores=32, base_mhz=2900 }
```

Both `-m` and `-mn` display the configured GPU architecture or CPU
microarchitecture in `ARCH`. Unlisted models show `?` and JSON reports
`"arch": null`. No remote lookup is needed.

Earlier architecture tiers come first. Within a tier GPUs sort by descending
SM count then nominal VRAM. CPUs sort by descending physical cores per
socket then base clock. Model names break ties. Unlisted labels follow
in alphabetical order, with unknown models last. Leave a resource section
empty to keep sorting that resource by free capacity. Filtering preserves
the configured order, including in JSON.

## Identities, ownership and policy

A cluster can have multiple monitored Slurm usernames. All queries use the
configured SSH login and the data visible to that login. The users option
does not switch credentials, change job submission or grant access.
If omitted, the list defaults to the remote login. With legacy INI files,
supply a space-separated list instead of a TOML array.

```toml
[lab]
kind = "slurm"
host = "lab-login"
users = ["alice", "researcher"]
storage_path = "/shared"
```

```sh
vq --mine                   # running and pending counts per identity
vq -j lab                   # jobs for both users, including account and QoS
vq -j lab --identity alice  # one configured identity
vq -a                       # GPU ownership summary across Slurm hosts
vq -q lab                   # add running GPU counts by QoS
vq -q lab --mine            # restrict the QoS breakdown to monitored users
vq --limits lab             # accounting limits and current usage
vq --health                 # live health checks, including workstations
```

**Ownership.** MINE counts GPUs in visible running jobs of the selected
users. OTHER shows remaining running allocations when the counts agree
with sinfo. A question mark or JSON null means that snapshots disagree
or some allocations are invisible. BLOCKED counts unallocated GPUs on
nodes ineligible under vq's state and CPU checks. Each physical node is
counted once. Overlapping partitions are grouped to avoid assigning an
entire job to multiple pools. Mixed GPU types share one ownership count.
The QoS breakdown reports allocations only and does not predict preemption.

**Limits.** This view requires read access to sacctmgr and scontrol. It
shows user associations (assoc), job QoS (qos) and partition QoS (part-qos)
separately. A star marks the default association QoS. RUN/MAX counts running
job records against the configured maximum. SUBMIT MAX includes pending jobs.
GPU and LICENSES USED reflect the user's running jobs in that scope.
Association group limits, QoS per-user limits, group limits and per-job
limits use Slurm's own resource names. Group limits may include other users.
A dash means no value was reported for that field. These overlapping rows
must not be added together. Inherited policy, reservations, partition
access and scheduler priority can further restrict submissions.

**Health.** Checks use the configured login, GNU timeout and grep on the
target. Slurm hosts run scontrol ping. Workstations run nvidia-smi -L.
Optional storage_path checks whether an absolute directory is visible
without writing to it. LAST OK gives the age of the most recent successful
health check saved on the client. Health checks bypass result caching and
direct fallback. A failed check produces a DEGRADED row and exit status 1.
These checks run only when requested.

## Performance and freshness

Queries run concurrently on a single-thread Tokio runtime with at most ten
hosts in flight. By default vq waits for all results and groups the tables.
Slurm probes trim padding and select allocation fields on the remote host.

```sh
vq --timing                 # per-host and total elapsed time on stderr
vq -f --stream              # print a table for each host as it finishes
vq --timeout 5              # override all host query deadlines for one run
vq --no-mux                 # leave connection sharing to your SSH settings
vq --cache-ttl 10           # reuse successful snapshots for ten seconds
vq --cache-ttl 10 --refresh # fetch live data and update snapshots
vq --cache-ttl 0            # bypass cache reads and writes
```

Use `--timing` with `--json` to keep stdout machine-readable. Timing labels
identify the data source (ssh, nvml, local or cache) or an error. Streaming
is for table output only. The default JSON result is one complete document.

Options in `[defaults]` apply to every host. Host settings take precedence
over defaults, and command-line overrides take precedence over both.
All durations are in seconds.

```toml
[defaults]
timeout = 15
ssh_multiplex = true
ssh_persist = 60
cache_ttl = 0
nvml = true

[cluster]
kind = "slurm"
timeout = 8
ssh_multiplex = false
```

- OpenSSH can reuse vq connections for 60 idle seconds. Sockets live in
  `$XDG_RUNTIME_DIR/vq` with a fallback to the private vq cache directory.
  Set `ssh_multiplex = false` or `ssh_persist = 0` to use ordinary SSH settings.
  The SSH connection timeout is six seconds. The host deadline bounds the
  query, with a two-second grace period before a forced kill.
- Snapshots are **off by default**. Enabling them writes successful raw probe
  results, including job or user metadata when requested, to
  `$XDG_CACHE_HOME/vq` (default `~/.cache/vq`). Files have mode 0600 and
  are keyed by destination and probe. Filters run again on each read.
  Expired files are ignored and replaced on the next cached query.
  Refresh before acting on availability or after changing SSH aliases.
- Local workstations use the dynamically loaded NVIDIA Management Library
  in a time-bounded helper. If the library or a required query is unavailable,
  vq falls back to nvidia-smi. Set `nvml = false` to use nvidia-smi directly.
- Job submission bypasses snapshots and vq-managed SSH sharing. It keeps
  a separate 60-second deadline. Refresh any cached job view after submission.

## Monitor GPUs during controller outages

For a Slurm host with an independently authorized monitoring route, configure
a gateway and explicit SSH destinations reachable from that gateway.

```toml
[cluster]
kind = "slurm"
host = "login"
fallback_via = "monitor-gateway"
fallback_timeout = 45
fallback_nodes = { node01 = "observer@worker01", node02 = "observer@worker02" }
```

The gateway must already have noninteractive access and verified host keys
for each destination. Only a fixed nvidia-smi probe runs on the workers.
Use this option only for accounts with standing permission to monitor.

```sh
vq cluster                # try Slurm first, then query devices on failure
vq cluster --direct       # bypass Slurm and query live GPU telemetry
vq cluster --direct -f    # show potentially idle cards
vq cluster --last-known   # read the last successful Slurm snapshot offline
```

Direct observations show physical device usage. An idle card may still be
allocated. The gateway queries up to eight nodes concurrently with a separate
deadline per node. A CLI timeout overrides both the primary and fallback
deadlines. Unreachable nodes appear as UNKNOWN. Automatic fallback and
partial failures exit with status 1 while preserving available observations.
JSON observation rows contain node, devices, error, slurm_error and
last_slurm_age_s. Job lists, user summaries and submissions never fall back.

Enabling this route saves the most recent successful live sinfo result in
the private cache directory even with TTL reuse disabled. Only --last-known
reads it as offline data, marked STALE with age in seconds. There is no
background polling.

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
