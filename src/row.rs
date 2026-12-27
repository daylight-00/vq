use indexmap::IndexMap;
use serde::Serialize;

#[derive(Serialize, Default)]
pub struct Allocation {
    pub free: u64,
    pub total: u64,
    pub by_node: IndexMap<String, u64>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Row {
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
        id: String,
        partition: String,
        state: String,
        elapsed: String,
        node_or_reason: String,
        name: String,
    },
    User {
        user: String,
        jobs: u64,
        cpus: u64,
        gpus: u64,
    },
}

impl Row {
    pub fn cells(&self) -> Vec<String> {
        match self {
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
                    format!("{cpu_allocated}/{cpu_total}"),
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
                id,
                partition,
                state,
                elapsed,
                node_or_reason,
                name,
            } => vec![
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
                cpus,
                gpus,
            } => vec![
                user.clone(),
                jobs.to_string(),
                cpus.to_string(),
                gpus.to_string(),
            ],
        }
    }
}
