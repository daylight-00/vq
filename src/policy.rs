use crate::{
    Cli,
    query::{Rows, SLURM, fields, slurm},
    row::Row,
};
use anyhow::{Context, Result, ensure};
use indexmap::IndexMap;

const JOBS: &str = r#"squeue -h -u "$owners" -o '%u|%a|%q|%i|%P|%t|%M|%R|%j'"#;
const USAGE: &str = r#"out=$(scontrol show job -o) || exit $?
printf '%s\n' "$out" | awk '/ JobState=(RUNNING|PENDING) / {
  for(i=1;i<=NF;i++) if($i~/^(UserId|JobState|NumCPUs|AllocTRES|TRES|Partition|Account|QOS)=/) printf "%s ",$i
  print ""
}'"#;
const LIMITS: &str = r#"echo @ASSOC
sacctmgr -nP show assoc where user="$owners" format=User,Account,Partition,QOS,DefaultQOS,MaxTRES,MaxJobs,MaxSubmit,GrpTRES
echo @QOS
sacctmgr -nP show qos format=Name,MaxTRESPU,MaxJobsPU,MaxSubmitJobsPU,MaxTRES,GrpTRES
echo @PART
out=$(scontrol show partition -o) || exit $?
printf '%s\n' "$out" | awk '{for(i=1;i<=NF;i++) if($i~/^(PartitionName|QoS)=/) printf "%s ",$i;print ""}'"#;

pub fn command(users: &[String], args: &Cli) -> String {
    let owners = if let Some(user) = &args.identity {
        shell_words::quote(user).into_owned()
    } else if users.is_empty() {
        "$(id -un)".into()
    } else {
        shell_words::quote(&users.join(",")).into_owned()
    };
    let mut cmd = format!("set -e\nowners={owners}\necho \"$owners\"\n");
    if args.jobs {
        if args.visual() {
            cmd.push_str(&JOBS.replace("%u|", "%C|%b|%Q|%u|"))
        } else {
            cmd.push_str(JOBS)
        }
        return cmd;
    }
    if args.users && args.visual() {
        cmd.push_str(&USAGE.replace("UserId|", "NodeList|UserId|"));
    } else {
        cmd.push_str(USAGE);
    }
    if args.limits {
        cmd.push('\n');
        cmd.push_str(LIMITS);
    }
    if args.all || args.qos {
        cmd.push_str("\necho @NODES\n");
        cmd.push_str(SLURM);
    }
    cmd
}

struct Job<'a> {
    user: &'a str,
    account: &'a str,
    part: &'a str,
    qos: &'a str,
    running: bool,
    cpu: u64,
    gpu: u64,
    tres: &'a str,
    node: &'a str,
}
fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split_whitespace().find_map(|s| s.strip_prefix(key))
}
fn usage(input: &str) -> Result<Vec<Job<'_>>> {
    let mut jobs = vec![];
    for line in input.lines().filter(|l| !l.trim().is_empty()) {
        let running = match field(line, "JobState=") {
            Some("RUNNING") => true,
            Some("PENDING") => false,
            _ => continue,
        };
        let user = field(line, "UserId=")
            .context("missing user")?
            .split('(')
            .next()
            .unwrap();
        let (cpu, gpu, tres) = if running {
            let tres = field(line, "AllocTRES=")
                .or_else(|| field(line, "TRES="))
                .context("missing allocation")?;
            let gpu = tres
                .split(',')
                .find_map(|s| s.strip_prefix("gres/gpu="))
                .unwrap_or("0")
                .parse()?;
            (
                field(line, "NumCPUs=")
                    .context("missing CPU count")?
                    .parse()?,
                gpu,
                tres,
            )
        } else {
            (0, 0, "")
        };
        jobs.push(Job {
            user,
            running,
            cpu,
            gpu,
            tres,
            node: field(line, "NodeList=").unwrap_or("?"),
            account: field(line, "Account=").unwrap_or("-"),
            part: field(line, "Partition=").unwrap_or("-"),
            qos: field(line, "QOS=").unwrap_or("-"),
        });
    }
    Ok(jobs)
}

pub fn parse(data: &str, exclude: &[String], args: &Cli) -> Result<Rows> {
    let (owners, data) = data.split_once('\n').context("missing user list")?;
    let owners: Vec<_> = owners.split(',').collect();
    if args.jobs {
        return data
            .lines()
            .map(|line| {
                let (details, line) = if args.visual() {
                    let [cpu, gres, priority, rest] = fields(line.splitn(4, '|'))?;
                    (
                        [
                            cpu.to_owned(),
                            gres.trim_start_matches("gres/").to_owned(),
                            priority.to_owned(),
                        ],
                        rest,
                    )
                } else {
                    (Default::default(), line)
                };
                let [
                    user,
                    account,
                    qos,
                    id,
                    partition,
                    state,
                    elapsed,
                    node_or_reason,
                    name,
                ] = fields(line.splitn(9, '|'))?;
                ensure!(owners.contains(&user), "unexpected job owner");
                Ok(Row::Job {
                    details,
                    user: user.into(),
                    account: account.into(),
                    qos: qos.into(),
                    id: id.into(),
                    partition: partition.into(),
                    state: state.into(),
                    elapsed: elapsed.into(),
                    node_or_reason: node_or_reason.into(),
                    name: name.into(),
                })
            })
            .collect();
    }
    if args.limits {
        let (jobs, details) = data
            .split_once("@ASSOC\n")
            .context("missing associations")?;
        return limits(&owners, &usage(jobs)?, details);
    }
    if args.all || args.qos {
        let (jobs, nodes) = data.split_once("@NODES\n").context("missing inventory")?;
        return ownership(&owners, &usage(jobs)?, slurm(nodes, exclude, args)?, args);
    }
    let mut matrix: IndexMap<&str, IndexMap<String, u64>> = IndexMap::new();
    let mut totals = IndexMap::new();
    if args.mine {
        for &u in &owners {
            totals.insert(u, (0, 0, 0, 0));
        }
    }
    for job in usage(data)? {
        if args.mine && !owners.contains(&job.user) {
            continue;
        }
        let (run, pending, cpu, gpu) = totals.entry(job.user).or_insert((0, 0, 0, 0));
        if job.running {
            *run += 1;
        } else {
            *pending += 1;
        }
        *cpu += job.cpu;
        *gpu += job.gpu;
        if args.visual() && job.gpu > 0 {
            let node = if job.node.contains(['[', ',']) {
                "multi"
            } else {
                job.node
            };
            *matrix
                .entry(job.user)
                .or_default()
                .entry(node.into())
                .or_default() += job.gpu;
        }
    }
    totals.sort_by(|a, x, b, y| y.3.cmp(&x.3).then(y.2.cmp(&x.2)).then(a.cmp(b)));
    Ok(totals
        .into_iter()
        .map(|(u, (jobs, pending, cpus, gpus))| Row::User {
            user: u.into(),
            by_node: matrix.swap_remove(u).unwrap_or_default(),
            mine: owners.contains(&u),
            jobs,
            pending,
            cpus,
            gpus,
        })
        .collect())
}

fn ownership(owners: &[&str], jobs: &[Job], inventory: Rows, args: &Cli) -> Result<Rows> {
    let mut rows = vec![];
    // A partition can appear in several overlapping node sets. Merge these
    // before attributing job-level counts, so no job is counted twice.
    let mut pools: Vec<(
        indexmap::IndexSet<String>,
        IndexMap<String, crate::row::Allocation>,
    )> = vec![];
    for item in inventory {
        let Row::Slurm {
            partition, gpus, ..
        } = item
        else {
            continue;
        };
        if gpus.is_empty() {
            continue;
        }
        let mut parts: indexmap::IndexSet<String> =
            partition.split(',').map(String::from).collect();
        let mut gpus = gpus;
        let mut i = 0;
        while i < pools.len() {
            if pools[i].0.iter().any(|p| parts.contains(p)) {
                let (prior, devices) = pools.remove(i);
                parts.extend(prior);
                for (model, a) in devices {
                    let entry = gpus.entry(model).or_default();
                    entry.allocated += a.allocated;
                    entry.free += a.free;
                    entry.total += a.total;
                }
            } else {
                i += 1;
            }
        }
        pools.push((parts, gpus));
    }
    for (parts, gpus) in pools {
        let partition = parts.iter().cloned().collect::<Vec<_>>().join(",");
        let mut mine = 0;
        let mut allocated = 0;
        let mut qos = IndexMap::new();
        for job in jobs
            .iter()
            .filter(|j| j.running && j.gpu > 0 && parts.contains(j.part))
        {
            let own = owners.contains(&job.user);
            if own {
                mine += job.gpu
            }
            allocated += job.gpu;
            if args.qos && (!args.mine || own) {
                *qos.entry(job.qos.to_owned()).or_default() += job.gpu;
            }
        }
        let free = gpus.values().map(|g| g.free).sum::<u64>();
        let total = gpus.values().map(|g| g.total).sum::<u64>();
        let busy = gpus.values().map(|g| g.allocated).sum::<u64>();
        let blocked = total - free - busy;
        let other = (allocated == busy).then_some(allocated - mine);
        let models = gpus.keys().cloned().collect::<Vec<_>>().join(",");
        rows.push(Row::Ownership {
            partition,
            models,
            free,
            mine,
            blocked,
            other,
            total,
            qos,
        });
    }
    Ok(rows)
}

fn licenses<'a>(jobs: impl Iterator<Item = &'a Job<'a>>) -> Result<IndexMap<String, u64>> {
    let mut used = IndexMap::new();
    for j in jobs {
        for t in j.tres.split(',').filter(|s| s.starts_with("license/")) {
            let (name, value) = t.split_once('=').context("invalid license allocation")?;
            *used.entry(name.to_owned()).or_default() += value.parse::<u64>()?;
        }
    }
    Ok(used)
}

fn limits(owners: &[&str], jobs: &[Job], data: &str) -> Result<Rows> {
    let (assoc, rest) = data.split_once("@QOS\n").context("missing QoS data")?;
    let (policies, partitions) = rest.split_once("@PART\n").context("missing partitions")?;
    let mut rules = IndexMap::new();
    for line in policies.lines() {
        let [name, user, max, submit, per_job, group] = fields(line.split('|'))?;
        rules.insert(name, (user, max, submit, per_job, group));
    }
    let mut parts: IndexMap<&str, Vec<&str>> = IndexMap::new();
    for line in partitions.lines() {
        if let (Some(p), Some(q)) = (field(line, "PartitionName="), field(line, "QoS="))
            && q != "N/A"
        {
            parts.entry(q).or_default().push(p);
        }
    }
    let mut rows = vec![];
    for &user in owners {
        let mut allowed = IndexMap::new();
        let start = rows.len();
        for line in assoc.lines() {
            let [u, account, part, list, default, per_job, max, submit, group] =
                fields(line.split('|'))?;
            if u != user {
                continue;
            }
            for q in list.split(',').filter(|s| !s.is_empty()) {
                allowed.insert(q, ());
            }
            let active = jobs.iter().filter(|j| {
                j.running
                    && j.user == u
                    && j.account == account
                    && (part.is_empty() || j.part == part)
            });
            let labels = list
                .split(',')
                .map(|q| {
                    if q == default {
                        format!("{q}*")
                    } else {
                        q.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(",");
            rows.push(Row::Limit {
                user: user.into(),
                scope: "assoc".into(),
                name: account.into(),
                partition: part.into(),
                gpus: active.clone().map(|j| j.gpu).sum(),
                licenses: licenses(active.clone())?,
                running: active.count() as u64,
                max_jobs: max.into(),
                max_submit: submit.into(),
                resources: group.into(),
                per_job: per_job.into(),
                allowed: labels,
            });
        }
        ensure!(rows.len() > start, "no visible association for {user}");
        for (q, ps) in allowed
            .keys()
            .map(|&q| (q, None))
            .chain(parts.iter().map(|(&q, p)| (q, Some(p))))
        {
            let Some(&(per_user, max, submit, per_job, group)) = rules.get(q) else {
                continue;
            };
            let active = jobs.iter().filter(|j| {
                j.running && j.user == user && ps.map_or(j.qos == q, |p| p.contains(&j.part))
            });
            let mut resources = per_user.to_owned();
            if !group.is_empty() {
                resources.push_str(&format!(" group({group})"));
            }
            rows.push(Row::Limit {
                user: user.into(),
                scope: if ps.is_some() { "part-qos" } else { "qos" }.into(),
                name: q.into(),
                partition: ps.map(|p| p.join(",")).unwrap_or_default(),
                gpus: active.clone().map(|j| j.gpu).sum(),
                licenses: licenses(active.clone())?,
                running: active.count() as u64,
                max_jobs: max.into(),
                max_submit: submit.into(),
                resources,
                per_job: per_job.into(),
                allowed: String::new(),
            });
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    const RUN: &str = "UserId=alice(1) Account=research QOS=high Partition=batch JobState=RUNNING NumCPUs=4 AllocTRES=cpu=4,gres/gpu=2,gres/gpu:a=2,license/fast=1";
    #[test]
    fn identities_and_pending() {
        let args = Cli {
            users: true,
            mine: true,
            ..Default::default()
        };
        let data = format!(
            "alice,bob\n{RUN}\nJobState=PENDING UserId=bob(2)\nJobState=PENDING UserId=other(3)"
        );
        let rows = parse(&data, &[], &args).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].cells(), ["alice", "1", "0", "4", "2"]);
        assert_eq!(rows[1].cells(), ["bob", "0", "1", "0", "0"]);
    }
    #[test]
    fn job_names_preserve_separators() {
        let args = Cli {
            jobs: true,
            plain: true,
            ..Default::default()
        };
        let rows = parse(
            "alice,bob\nbob|compute|low|12|batch|PD|0:00|(Resources)|a|b",
            &[],
            &args,
        )
        .unwrap();
        assert_eq!(rows[0].cells()[8], "a|b");
        assert!(
            parse(
                "alice\nbob|compute|low|12|batch|PD|0:00|(Resources)|x",
                &[],
                &args
            )
            .is_err()
        );
    }
    #[test]
    fn shared_pools_and_draining() {
        let args = Cli {
            qos: true,
            ..Default::default()
        };
        let data = format!(
            "alice\n{RUN}\n@NODES\nn1 batch up mixed 1/3/0/4 gpu:a:2 gpu:a:2\nn2 batch up draining 0/0/4/4 gpu:a:4 gpu:a:0\nn2 shared up draining 0/0/4/4 gpu:a:4 gpu:a:0"
        );
        let rows = parse(&data, &[], &args).unwrap();
        assert_eq!(rows.len(), 1);
        let json = serde_json::to_value(&rows[0]).unwrap();
        assert_eq!(json["mine"], 2);
        assert_eq!(json["qos"]["high"], 2);
        assert_eq!(json["blocked"], 4);
        assert_eq!(json["total"], 6);
        assert_eq!(json["other"], 0);
    }
    #[test]
    fn association_job_and_partition_limits_have_distinct_scopes() {
        let data = format!(
            "alice\n{RUN}\n@ASSOC\nalice|research||high|high|cpu=8|12|24|gres/gpu=8\n@QOS\nhigh|cpu=20|3|4||\npool|license/fast=1||||\n@PART\nPartitionName=batch QoS=pool"
        );
        let rows = parse(
            &data,
            &[],
            &Cli {
                limits: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].cells()[5], "1/12");
        assert_eq!(rows[1].cells()[5], "1/3");
        let json = serde_json::to_value(&rows[2]).unwrap();
        assert_eq!(json["scope"], "part-qos");
        assert_eq!(json["licenses"]["license/fast"], 1);
        assert_eq!(json["resources"], "license/fast=1");
    }
}
