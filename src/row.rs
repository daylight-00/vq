use indexmap::IndexMap;
use serde::Serialize;

#[derive(Serialize, Default)]
pub struct Allocation {
    #[serde(skip)]
    pub allocated: u64,
    pub free: u64,
    pub total: u64,
    pub by_node: IndexMap<String, u64>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Row {
    Hardware(crate::models::Device),
    Health {
        access: String,
        slurm: String,
        gpu: String,
        storage: String,
        last_ok_s: Option<u64>,
        healthy: bool,
    },
    Ownership {
        partition: String,
        models: String,
        free: u64,
        mine: u64,
        blocked: u64,
        other: Option<u64>,
        total: u64,
        qos: IndexMap<String, u64>,
    },
    Limit {
        user: String,
        scope: String,
        name: String,
        partition: String,
        gpus: u64,
        running: u64,
        max_jobs: String,
        max_submit: String,
        licenses: IndexMap<String, u64>,
        resources: String,
        per_job: String,
        allowed: String,
    },

    Observation {
        node: String,
        devices: Vec<Row>,
        error: Option<String>,
        slurm_error: Option<String>,
        last_slurm_age_s: Option<u64>,
    },
    Slurm {
        partition: String,
        node: Option<String>,
        gpus: IndexMap<String, Allocation>,
        cpu_allocated: u64,
        cpu_total: u64,
        flags: Vec<String>,
    },
    Workstation {
        id: String,
        model: String,
        state: String,
        used_mib: u64,
        total_mib: u64,
        util_pct: u64,
    },
    Job {
        #[serde(skip)]
        details: [String; 3],
        user: String,
        account: String,
        qos: String,
        id: String,
        partition: String,
        state: String,
        elapsed: String,
        node_or_reason: String,
        name: String,
    },
    User {
        #[serde(skip)]
        by_node: IndexMap<String, u64>,
        #[serde(skip)]
        mine: bool,
        user: String,
        jobs: u64,
        pending: u64,
        cpus: u64,
        gpus: u64,
    },
}

impl Row {
    pub fn cells(&self) -> Vec<String> {
        match self {
            Self::Hardware(_) => unreachable!("grouped by model"),
            Self::Health {
                access,
                slurm,
                gpu,
                storage,
                last_ok_s,
                healthy,
            } => vec![
                access.clone(),
                slurm.clone(),
                gpu.clone(),
                storage.clone(),
                last_ok_s.map_or("-".into(), |s| format!("{s}s")),
                if *healthy {
                    "OK".into()
                } else {
                    "DEGRADED".into()
                },
            ],
            Self::Ownership {
                partition,
                models,
                free,
                mine,
                blocked,
                other,
                total,
                qos,
            } => vec![
                partition.clone(),
                models.clone(),
                free.to_string(),
                mine.to_string(),
                other.map_or("?".into(), |n| n.to_string()),
                blocked.to_string(),
                total.to_string(),
                qos.iter()
                    .map(|(q, n)| format!("{q}={n}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            ],
            Self::Limit {
                user,
                scope,
                name,
                partition,
                gpus,
                running,
                max_jobs,
                max_submit,
                licenses,
                resources,
                per_job,
                allowed,
            } => {
                let show = |s: &str| {
                    if s.is_empty() {
                        "-".to_string()
                    } else {
                        s.to_string()
                    }
                };
                vec![
                    user.clone(),
                    scope.clone(),
                    name.clone(),
                    show(partition),
                    gpus.to_string(),
                    format!("{running}/{}", show(max_jobs)),
                    show(max_submit),
                    show(
                        &licenses
                            .iter()
                            .map(|(k, v)| format!("{k}={v}"))
                            .collect::<Vec<_>>()
                            .join(","),
                    ),
                    show(resources),
                    show(per_job),
                    show(allowed),
                ]
            }
            Self::Observation { .. } => unreachable!("observations are rendered per device"),
            Self::Slurm {
                partition,
                node,
                gpus,
                cpu_allocated,
                cpu_total,
                flags,
            } => {
                let mut notes = Vec::new();
                let mut models = Vec::new();
                if let Some(n) = node {
                    notes.push(n.clone())
                }
                for (model, a) in gpus {
                    models.push(format!("{model} {}/{}", a.free, a.total));
                    if node.is_none() {
                        for (n, count) in &a.by_node {
                            notes.push(if gpus.len() > 1 {
                                format!("{n}/{model}={count}")
                            } else {
                                format!("{n}={count}")
                            });
                        }
                    }
                }
                notes.extend(flags.iter().cloned());
                vec![
                    partition.clone(),
                    if models.is_empty() {
                        "-".into()
                    } else {
                        models.join(", ")
                    },
                    if *cpu_total == 0 {
                        "-".into()
                    } else {
                        format!("{cpu_allocated}/{cpu_total}")
                    },
                    if notes.is_empty() {
                        "-".into()
                    } else {
                        notes.join(" ")
                    },
                ]
            }
            Self::Workstation {
                id,
                model,
                state,
                used_mib,
                total_mib,
                util_pct,
            } => vec![
                id.clone(),
                model.clone(),
                state.clone(),
                format!("{used_mib}/{total_mib}"),
                format!("{util_pct}%"),
            ],
            Self::Job {
                user,
                account,
                qos,
                id,
                partition,
                state,
                elapsed,
                node_or_reason,
                name,
                ..
            } => vec![
                user.clone(),
                account.clone(),
                qos.clone(),
                id.clone(),
                partition.clone(),
                state.clone(),
                elapsed.clone(),
                node_or_reason.clone(),
                name.clone(),
            ],
            Self::User {
                user,
                jobs,
                pending,
                cpus,
                gpus,
                ..
            } => vec![
                user.clone(),
                jobs.to_string(),
                pending.to_string(),
                cpus.to_string(),
                gpus.to_string(),
            ],
        }
    }
}
